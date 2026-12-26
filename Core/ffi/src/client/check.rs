//! What a host would do if this device connected now, and what a Tailnet peer is. Both dial the way a session does, and end
//! the connection after.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use super::paths::{HostPaths, PathSources, TailscaleSource};
use super::relay::{RelayClient, RelayListener};
use super::{AfarStage, ClientError, NetworkLink, PathChoice, Route, StreamSample};
use crate::codec::{
    AdmissionRequest, AdmissionResponse, Blob, ControlRequest, ControlResponse, DeviceKind, FileMessage, HostInfo,
    HostPlatform, HostUser, TunnelMessage,
};
use crate::{Identity, SavedAddress, Tailnet, TailnetPeer, on_runtime};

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

/// A host's name and kind, as a Tailnet peer reports them.
#[derive(Debug, Clone, uniffi::Record)]
pub struct TailnetHost {
    pub key: String,
    pub name: String,
    pub address: String,
    pub kind: DeviceKind,
}

/// A Tailnet peer whose pairing window is open.
#[derive(Debug, Clone, uniffi::Record)]
pub struct TailnetPairing {
    pub host_key: String,
    pub name: String,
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

/// Probes a same-user Tailnet peer over the Pinnace port, to verify it runs Pinnace Host and read its key, name, and kind.
#[uniffi::export]
pub async fn probe_tailnet_account_host(
    node: Arc<Tailnet>,
    peer: TailnetPeer,
    identity: Arc<Identity>,
    timeout_ms: u32,
) -> Option<TailnetHost> {
    let relay = tailnet_relay(node, &peer.ip, identity)?;
    on_runtime(within_deadline(&relay, timeout_ms, account_host(&relay, &peer))).await
}

/// Probes a Tailnet peer while the add-host sheet is open, to see whether its pairing window is open.
#[uniffi::export]
pub async fn probe_tailnet_pairing(
    node: Arc<Tailnet>,
    peer: TailnetPeer,
    identity: Arc<Identity>,
    timeout_ms: u32,
) -> Option<TailnetPairing> {
    let relay = tailnet_relay(node, &peer.ip, identity)?;
    on_runtime(within_deadline(&relay, timeout_ms, pairing_host(&relay, &peer))).await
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

async fn account_host(relay: &RelayClient, peer: &TailnetPeer) -> Option<TailnetHost> {
    let first = relay.receive_control().await.ok()?;
    let key = relay.host_key()?;
    let fallback = match peer.os.to_ascii_lowercase().as_str() {
        "macos" => DeviceKind::Mac,
        "android" => DeviceKind::Android,
        _ => DeviceKind::Pc,
    };
    let (name, kind) = match first {
        ControlResponse::Hello { host } => {
            let kind = match host.platform {
                HostPlatform::Macos => DeviceKind::Mac,
                HostPlatform::Android => DeviceKind::Android,
                HostPlatform::Windows | HostPlatform::Linux => DeviceKind::Pc,
            };
            (host.computer_name, kind)
        }
        ControlResponse::Admission(AdmissionResponse::PasswordRequired { user }) => (user.computer_name, fallback),
        ControlResponse::Admission(AdmissionResponse::PairingRequired {} | AdmissionResponse::Failed { .. }) => {
            (peer.name.clone(), fallback)
        }
        _ => return None,
    };
    Some(TailnetHost { key, name, address: peer.ip.clone(), kind })
}

async fn pairing_host(relay: &RelayClient, peer: &TailnetPeer) -> Option<TailnetPairing> {
    let first = relay.receive_control().await.ok()?;
    let host_key = relay.host_key()?;
    let name = match first {
        ControlResponse::Admission(AdmissionResponse::PairingRequired {}) => peer.name.clone(),
        ControlResponse::Hello { host } => pairing_open(relay).await.then_some(host.computer_name)?,
        ControlResponse::Admission(AdmissionResponse::PasswordRequired { user }) => {
            pairing_open(relay).await.then_some(user.computer_name)?
        }
        _ => return None,
    };
    Some(TailnetPairing { host_key, name })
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

/// Ignores what a check doesn't use: pictures, sound, samples, the tunnel and files. The check reads only the control replies.
struct Silent;

impl RelayListener for Silent {
    fn video(&self, _payload: Vec<u8>) {}
    fn audio(&self, _payload: Vec<u8>, _lost: u32) {}
    fn ready(&self) {}
    fn sample(&self, _sample: StreamSample) {}
    fn link(&self, _link: NetworkLink) {}
    fn afar_stage(&self, _stage: AfarStage, _channels: Vec<String>) {}
    fn tunnel(&self, _message: TunnelMessage) {}
    fn file(&self, _message: FileMessage) {}
    fn ended(&self, _error: ClientError) {}
}
