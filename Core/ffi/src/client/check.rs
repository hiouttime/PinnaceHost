//! What a host would do if this device connected now, and what a Tailnet peer is. Both dial the way a session does, and end
//! the connection after.

use std::collections::HashSet;
use std::future::Future;
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use pinnace_core::transport::PORT;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use super::devices::{AccountHost, NearbyHost};
use super::paths::{HostPaths, PathSources, TailscaleSource};
use super::relay::{RelayClient, RelayListener};
use super::{ClientError, NetworkLink, PathChoice, Route};
use crate::codec::{
    AdmissionRequest, AdmissionResponse, Blob, ControlRequest, ControlResponse, DeviceKind, HostInfo,
    HostUser, TunnelMessage,
};
use crate::{Identity, PathGroup, SavedAddress, Tailnet, TailnetPeer, on_runtime};

/// Peers asked at a time, each over a connection of its own.
const MAX_PROBES: usize = 6;
/// Time for one of the person's own peers to answer. Over a VPN that loses packets, a lost WireGuard handshake alone is
/// sent again only after 5 seconds, and QUIC's still follows it.
const ACCOUNT_PROBE_MS: u32 = 12_000;
/// How long a verified Tailnet Pinnace host stands before `account_hosts` checks `:5988` again, so a host app that quit
/// while the machine's OS `tailscaled` stayed online leaves the online count.
const HOST_REVERIFY_AFTER: Duration = Duration::from_secs(40);
const REVERIFY_PROBE_MS: u32 = 4_000;
/// Time for a host the tailnet reaches on our own network to answer there without it.
const LAN_PROBE_MS: u32 = 1_000;
/// Time for a peer to say its pairing window is open: the sheet asks again while it shows.
const PAIRING_PROBE_MS: u32 = 3_000;

/// What a host would do if this device connected now.
#[derive(Debug, Clone, uniffi::Enum)]
pub enum HostStatus {
    /// It lets this device in. `preview` is its screen as JPEG, if it sent one.
    Online { host_key: String, host: HostInfo, preview: Option<Vec<u8>> },
    /// It asks for the login password of `user` first, as it does once for a device on its iCloud account.
    NeedsPassword { user: HostUser, host_key: String },
    /// This device has to pair with it, and its pairing window is open.
    PairingOpen,
    /// This device has to pair with it, but its pairing window is closed: someone has to open it at the host.
    PairingClosed,
    /// It presented another key than the one it was known by.
    KeyChanged,
    /// It didn't answer in time, or couldn't be reached.
    Unreachable,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct CheckResult {
    pub status: HostStatus,
    /// The saved address the connection went by, if it went by one.
    pub address: Option<SavedAddress>,
    pub link: Option<NetworkLink>,
}

#[uniffi::export(with_foreign)]
pub trait CheckListener: Send + Sync {
    /// Called once a known host has answered `hello`, before its preview is fetched, so it can be marked online at once.
    fn online(&self, status: HostStatus, address: Option<SavedAddress>, link: Option<NetworkLink>);
}

/// Asks a host what it would do if this device connected now. `known_keys` are the hosts this device already trusts.
/// Unless `finds_afar`, it doesn't look for the host from afar, which needs a longer `timeout_ms`, as punching a hole takes
/// seconds.
#[uniffi::export]
pub async fn check_host(
    paths: Arc<HostPaths>,
    known_keys: Vec<String>,
    fetches_preview: bool,
    finds_afar: bool,
    timeout_ms: u32,
    listener: Option<Arc<dyn CheckListener>>,
) -> CheckResult {
    on_runtime(async move {
        let relay = RelayClient::new(paths, finds_afar, Arc::new(Silent));
        let status = within_deadline(
            &relay,
            timeout_ms,
            status_of(&relay, &known_keys, fetches_preview, listener.as_deref()),
        )
        .await;
        CheckResult { status, address: address_of(&relay), link: relay.link() }
    })
    .await
}

/// The key of a Pinnace host listening on this device itself (`127.0.0.1:5988` / `[::1]:5988`), if one answers a
/// short loopback TLS handshake; `None` otherwise. Clients on dual-role platforms use this to keep the device's own
/// host out of its remote device list.
#[uniffi::export]
pub async fn local_host_key(identity: Arc<Identity>) -> Option<String> {
    local_host_key_on(identity, PORT).await
}

async fn local_host_key_on(identity: Arc<Identity>, port: u16) -> Option<String> {
    on_runtime(async move {
        let group = PathGroup::new(identity, None).ok()?;
        let _ = group.add_address("127.0.0.1".into(), port).await;
        let _ = group.add_address("::1".into(), port).await;
        if !group.confirmed(300).await {
            return None;
        }
        let connection = tokio::time::timeout(Duration::from_millis(300), group.connect()).await.ok()?.ok()?;
        let key = connection.peer_key();
        connection.close();
        Some(key)
    })
    .await
}

#[uniffi::export]
impl Tailnet {
    /// The Pinnace hosts currently reachable on `:5988` among the tailnet's candidate peers, each with its address on our
    /// own network where it answers there. Its address on the tailnet isn't one of them: the node finds it
    /// by its key. Verified peers stand for `HOST_REVERIFY_AFTER` while the tailnet still lists them, and are re-checked
    /// after so a host app that quit leaves the online list.
    pub async fn account_hosts(self: Arc<Self>, identity: Arc<Identity>) -> Vec<AccountHost> {
        let (to_probe, stale_ips): (Vec<(TailnetPeer, u32)>, HashSet<String>) = {
            let peers = self.node.peers();
            let mut hosts = self.hosts.lock().unwrap_or_else(PoisonError::into_inner);
            hosts.retain(|ip, _| peers.iter().any(|peer| peer.ip == *ip));
            let mut stale_ips = HashSet::new();
            let to_probe = peers
                .into_iter()
                .filter_map(|peer| match hosts.get(&peer.ip) {
                    None => Some((peer, ACCOUNT_PROBE_MS)),
                    Some((at, _)) if at.elapsed() >= HOST_REVERIFY_AFTER => {
                        stale_ips.insert(peer.ip.clone());
                        Some((peer, REVERIFY_PROBE_MS))
                    }
                    Some(_) => None,
                })
                .collect();
            (to_probe, stale_ips)
        };
        let node = &self;
        let found = on_runtime(probe_all(to_probe, |(peer, timeout_ms)| {
            let (node, identity) = (node.clone(), identity.clone());
            async move {
                let relay = tailnet_relay(node.clone(), &peer.ip, identity.clone())?;
                let mut host = within_deadline(&relay, timeout_ms, account_host(&relay, &peer)).await?;
                if let Some(lan) = node.node.lan_ip(&peer.ip)
                    && answers_at(identity, lan.to_string(), PORT, &host.key).await
                {
                    host.addresses = vec![lan.to_string()];
                }
                Some((peer.ip, host))
            }
        }))
        .await;
        let now = Instant::now();
        let answered_ips: HashSet<String> = found.iter().map(|(ip, _)| ip.clone()).collect();
        let mut hosts = self.hosts.lock().unwrap_or_else(PoisonError::into_inner);
        let live_peers: HashSet<String> = self.node.peers().into_iter().map(|peer| peer.ip).collect();
        hosts.retain(|ip, _| live_peers.contains(ip) && (!stale_ips.contains(ip) || answered_ips.contains(ip)));
        hosts.extend(found.into_iter().map(|(ip, host)| (ip, (now, host))));
        hosts.values().map(|(_, host)| host.clone()).collect()
    }

    /// The peers whose pairing window is open now, for the add-host sheet.
    pub async fn open_pairings(self: Arc<Self>, identity: Arc<Identity>) -> Vec<NearbyHost> {
        let node = &self;
        on_runtime(probe_all(self.node.peers(), |peer| {
            let (node, identity) = (node.clone(), identity.clone());
            async move {
                let relay = tailnet_relay(node, &peer.ip, identity)?;
                within_deadline(&relay, PAIRING_PROBE_MS, pairing_host(&relay, &peer)).await
            }
        }))
        .await
    }
}

/// Whether the host with `key` answers at `ip` itself. The Tailnet reaches a virtual machine at the address of the computer
/// it runs on, where another host may answer.
async fn answers_at(identity: Arc<Identity>, ip: String, port: u16, key: &str) -> bool {
    let Ok(group) = PathGroup::new(identity, Some(vec![key.to_owned()])) else { return false };
    group.add_address(ip, port).await.is_ok() && group.confirmed(LAN_PROBE_MS).await
}

/// Runs `probe` on every item, a few at a time, and gathers what it found in the order the peers answered.
async fn probe_all<I, T, F>(items: Vec<I>, probe: impl Fn(I) -> F) -> Vec<T>
where
    T: Send + 'static,
    F: Future<Output = Option<T>> + Send + 'static,
{
    let gate = Arc::new(Semaphore::new(MAX_PROBES));
    let mut probes = JoinSet::new();
    for item in items {
        let (gate, probe) = (gate.clone(), probe(item));
        probes.spawn(async move {
            let _permit = gate.acquire().await.ok()?;
            probe.await
        });
    }
    let mut found = Vec::new();
    while let Some(answer) = probes.join_next().await {
        found.extend(answer.ok().flatten());
    }
    found
}

async fn status_of(
    relay: &RelayClient,
    known_keys: &[String],
    fetches_preview: bool,
    listener: Option<&dyn CheckListener>,
) -> HostStatus {
    let first = match relay.receive_control().await {
        Ok(first) => first,
        Err(ClientError::HostKeyChanged) => return HostStatus::KeyChanged,
        Err(_) => return HostStatus::Unreachable,
    };
    let Some(host_key) = relay.host_key() else { return HostStatus::Unreachable };
    let known = known_keys.contains(&host_key);
    match first {
        ControlResponse::Hello { host } if known => {
            if let Some(listener) = listener {
                let online = HostStatus::Online { host_key: host_key.clone(), host: host.clone(), preview: None };
                listener.online(online, address_of(relay), relay.link());
            }
            let preview = if fetches_preview { preview(relay).await } else { None };
            HostStatus::Online { host_key, host, preview }
        }
        ControlResponse::Admission(AdmissionResponse::PasswordRequired { user }) if known => {
            HostStatus::NeedsPassword { user, host_key }
        }
        ControlResponse::Hello { .. } | ControlResponse::Admission(AdmissionResponse::PasswordRequired { .. }) => {
            if pairing_open(relay).await { HostStatus::PairingOpen } else { HostStatus::PairingClosed }
        }
        ControlResponse::Admission(AdmissionResponse::PairingRequired {}) => HostStatus::PairingOpen,
        ControlResponse::Admission(AdmissionResponse::Failed { .. }) => HostStatus::PairingClosed,
        _ => HostStatus::Unreachable,
    }
}

async fn account_host(relay: &RelayClient, peer: &TailnetPeer) -> Option<AccountHost> {
    let first = relay.receive_control().await.ok()?;
    let key = relay.host_key()?;
    let fallback = match peer.os.to_ascii_lowercase().as_str() {
        "macos" => DeviceKind::Mac,
        "android" => DeviceKind::Android,
        _ => DeviceKind::Pc,
    };
    let (name, kind) = match first {
        ControlResponse::Hello { host } => {
            (host.computer_name, host.platform.device_kind())
        }
        ControlResponse::Admission(AdmissionResponse::PasswordRequired { user }) => (user.computer_name, fallback),
        ControlResponse::Admission(AdmissionResponse::PairingRequired {} | AdmissionResponse::Failed { .. })
            if peer.same_user || peer.is_pinnace =>
        {
            (peer.name.clone(), fallback)
        }
        _ => return None,
    };
    Some(AccountHost { key, name, addresses: Vec::new(), kind: Some(kind), machine: None, online: true })
}

async fn pairing_host(relay: &RelayClient, peer: &TailnetPeer) -> Option<NearbyHost> {
    let first = relay.receive_control().await.ok()?;
    let key = relay.host_key()?;
    let name = match first {
        ControlResponse::Admission(AdmissionResponse::PairingRequired {}) => peer.name.clone(),
        ControlResponse::Hello { host } => pairing_open(relay).await.then_some(host.computer_name)?,
        ControlResponse::Admission(AdmissionResponse::PasswordRequired { user }) => {
            pairing_open(relay).await.then_some(user.computer_name)?
        }
        _ => return None,
    };
    Some(NearbyHost { name, addresses: vec![SavedAddress { host: peer.ip.clone(), port: PORT }], key })
}

/// Asks to pair, and says whether the host's pairing window is open.
async fn pairing_open(relay: &RelayClient) -> bool {
    relay.send_request(ControlRequest::Admission(AdmissionRequest::RequestPairing {}));
    matches!(relay.receive_control().await, Ok(ControlResponse::Admission(AdmissionResponse::PairingRequired {})))
}

/// The host's screen as JPEG, if it sends one before the relay ends.
async fn preview(relay: &RelayClient) -> Option<Vec<u8>> {
    relay.send_request(ControlRequest::FetchPreview {});
    loop {
        let Blob::Preview { jpeg } = relay.next_blob().await? else { continue };
        return (!jpeg.is_empty()).then_some(jpeg);
    }
}

/// A relay to a Tailnet peer. Automatic tries every way, so whichever host is at the peer can answer.
fn tailnet_relay(node: Arc<Tailnet>, ip: &str, identity: Arc<Identity>) -> Option<Arc<RelayClient>> {
    let sources = PathSources {
        addresses: Vec::new(),
        tailscale: Some(TailscaleSource { node, ip: Some(ip.to_owned()) }),
        mailboxes: Vec::new(),
        choice: PathChoice::Automatic,
    };
    let paths = HostPaths::new(identity, None, sources).ok()?;
    Some(RelayClient::new(paths, false, Arc::new(Silent)))
}

/// Closes the relay after `timeout_ms`, or once `body` is done, whichever comes first. A relay closed by the deadline ends
/// whatever `body` is waiting on, as the Swift relay did.
async fn within_deadline<T>(relay: &Arc<RelayClient>, timeout_ms: u32, body: impl Future<Output = T>) -> T {
    let closer = relay.clone();
    let deadline = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(u64::from(timeout_ms))).await;
        closer.close();
    });
    let result = body.await;
    deadline.abort();
    relay.close();
    result
}

fn address_of(relay: &RelayClient) -> Option<SavedAddress> {
    match relay.route()? {
        Route::Address { address } => Some(address),
        Route::Channel { .. } => None,
    }
}

/// Ignores what a check doesn't use: pictures, sound and the tunnel. The check reads only the control replies.
pub(super) struct Silent;

impl RelayListener for Silent {
    fn codecs(&self, _video: crate::codec::VideoCodec, _audio: crate::codec::AudioCodec) {}
    fn hdr(&self, _hdr: bool) {}
    fn video(&self, _payload: Vec<u8>) {}
    fn audio(&self, _payload: Vec<u8>, _lost: u32) {}
    fn tunnel(&self, _message: TunnelMessage) {}
    fn ended(&self, _error: ClientError) {}
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[tokio::test]
    async fn peers_are_asked_a_few_at_a_time_and_those_that_answer_kept() {
        let peers = (0..20).map(|number| TailnetPeer {
            ip: format!("100.64.0.{number}"),
            name: String::new(),
            os: String::new(),
            same_user: true,
            online: true,
            is_pinnace: false,
            host_key: None,
        });
        let (running, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let mut found = probe_all(peers.collect(), |peer| {
            let (running, most) = (running.clone(), most.clone());
            async move {
                most.fetch_max(running.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(5)).await;
                running.fetch_sub(1, Ordering::SeqCst);
                (!peer.ip.ends_with('5')).then_some(peer.ip)
            }
        })
        .await;
        found.sort();
        found.dedup();
        assert_eq!(found.len(), 18);
        assert_eq!(most.load(Ordering::SeqCst), MAX_PROBES);
    }

    #[tokio::test]
    async fn only_the_host_asked_for_answers_at_an_address() {
        let [host, other, client] = [(); 3].map(|()| Identity::generate().unwrap());
        let listener = crate::Listener::bind(host.clone(), 0).await.unwrap();
        let answers = |key: String| {
            let (client, port) = (client.clone(), listener.port());
            async move { answers_at(client, "127.0.0.1".into(), port, &key).await }
        };
        assert!(answers(host.key()).await);
        assert!(!answers(other.key()).await);
    }

    #[tokio::test]
    async fn local_host_key_reads_a_loopback_listeners_certificate_key() {
        let host = Identity::generate().unwrap();
        let client = Identity::generate().unwrap();
        let listener = crate::Listener::bind(host.clone(), 0).await.unwrap();
        assert_eq!(local_host_key_on(client.clone(), listener.port()).await, Some(host.key()));
        listener.close();
        assert_eq!(local_host_key_on(client, listener.port()).await, None);
    }
}
