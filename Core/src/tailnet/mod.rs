//! Embedded pure-Rust userspace Tailscale subset (`ts2021` + `DERP` v2 + `Disco` + `WireGuard` + thin IP/UDP).
//!
//! Runs completely inside the app process without `NEPacketTunnelProvider`, TUN devices, root privileges, or Go FFI,
//! while remaining wire-compatible with both embedded Pinnace peers and official `tailscaled` installations.

mod control;
mod derp;
mod dial;
mod disco;
mod ip_udp;
mod keys;
mod login;
mod netcheck;
mod netmap;
mod noise;
mod overlay;
mod peer;
mod probe;
#[cfg(test)]
mod tests;
pub(crate) mod tls_http;
mod wireguard;

use std::collections::{HashMap, HashSet};
use std::fmt::Debug;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError, RwLock, Weak};
use std::time::Duration;

use serde::{Deserialize, Deserializer};
use tokio::net::UdpSocket;
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinHandle;

use crate::transport::link::{changes, watch_sleep};
use crate::transport::{self, Answerer, Port, Reply, Sink};

use control::{ControlSession, EndpointType, PeerInfo};
use derp::{DerpHandle, DerpMap, DerpPacket};
pub use keys::generate_machine_key;
use keys::{PrivateKey, TailnetState};
pub use login::{LoginSession, login_with_auth_key};
use peer::PeerSlot;

/// The least time between two probe rounds to one peer. While a peer is reached only through DERP, the gap doubles
/// after each round up to `PROBE_BACKOFF_MAX`, and falls back to this once its path changes or a dial asks for it: a
/// whole stream over DERP used to ping every endpoint and send a CallMeMaybe every 1.2 s on both ends.
const PROBE_COOLDOWN: Duration = Duration::from_millis(1200);
const PROBE_BACKOFF_MAX: Duration = Duration::from_secs(15);
/// At most this many public mappings of ours are kept, newest first, so those from earlier networks fall away. Each
/// IPv4 socket has its own, and behind a router with several lines, one on each line. Half of `MAX_PEER_ENDPOINTS`, as
/// they are advertised ahead of the LAN endpoints, which a peer must still get to ping.
const MAX_MAPPINGS: usize = 8;
/// At most this many of a peer's endpoints are pinged, each from every socket of its family.
const MAX_PEER_ENDPOINTS: usize = 16;
/// The sockets a node sends from by its first way out (`transport::exits`), IPv4's and IPv6's. A router with several
/// lines (multi-WAN) puts each flow on one of them by its addresses and ports, so flows from several sockets land on
/// several lines; a peer times each flow and keeps the fastest (`peer::Flow`). IPv6 has one: it goes through no NAT,
/// and an address keeps to the line of its prefix.
const UDP_LANES: [usize; 2] = [4, 1];
/// The sockets of each family after those, for the other ways out, which they take in turn. They stay empty while there
/// is none.
const EXIT_LANES: usize = 2;
/// The first overlay port a client's way to a host sends from; each way open takes the next one free.
const CLIENT_PORT: u16 = 41_588;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("TLS error: {0}")]
    Tls(String),
    #[error("Tailscale protocol error: {0}")]
    Protocol(String),
    #[error("Tailscale crypto error: {0}")]
    Crypto(String),
    #[error("Tailscale won't have this node: {0:?}")]
    Auth(Problem),
    #[error("Tailscale state error: {0}")]
    State(String),
    #[error(transparent)]
    Transport(#[from] transport::Error),
    #[error("closed")]
    Closed,
}

/// Reads a list or map of the control server, whose Go writes an empty one as `null` as readily as it leaves it out;
/// `serde(default)` alone takes only the latter. Not for the lists where `null` means unchanged: those are `Option`s.
fn null_as_empty<'de, D: Deserializer<'de>, T: Default + Deserialize<'de>>(deserializer: D) -> Result<T, D::Error> {
    Ok(Option::deserialize(deserializer)?.unwrap_or_default())
}

/// What a control or DERP server answers, or an error when it takes too long, as one that went away never does.
async fn answered<T>(answer: impl Future<Output = Result<T, Error>>) -> Result<T, Error> {
    tokio::time::timeout(Duration::from_secs(30), answer)
        .await
        .unwrap_or_else(|_| Err(Error::Protocol("the server didn't answer in time".into())))
}

impl From<rustls::Error> for Error {
    fn from(err: rustls::Error) -> Self {
        Self::Tls(err.to_string())
    }
}

/// Why a node isn't on the tailnet, for the apps to word in their own language. Tailscale's own words, and those of
/// an error the apps can't do anything about, come as they are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// The node was removed in the admin console; signing in again makes a new one.
    NodeRemoved,
    /// The node's key expired, or the control server no longer takes it; signing in again renews it.
    KeyExpired,
    /// The control server gave no link to sign in at.
    NoLoginLink,
    /// Nobody signed in at the link in time.
    LoginTimedOut,
    /// The sign-in was already finished or cancelled.
    LoginEnded,
    /// The saved node can't be read: it is signed out.
    BadState { detail: String },
    /// The control server refused, in its own words.
    Refused { message: String },
    /// Anything else, as the error says it.
    Other { detail: String },
}

impl From<&Error> for Problem {
    fn from(error: &Error) -> Self {
        match error {
            Error::Auth(problem) => problem.clone(),
            Error::State(detail) => Problem::BadState { detail: detail.clone() },
            other => Problem::Other { detail: other.to_string() },
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TailnetStatus {
    pub connected: bool,
    pub account: String,
    pub ipv4: String,
    /// The other devices with Pinnace online, hosts and clients alike.
    pub devices_online: u32,
    /// Why the node isn't connected, after it was.
    pub problem: Option<Problem>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TailnetPeer {
    pub ip: String,
    pub name: String,
    pub os: String,
    pub same_user: bool,
    pub online: bool,
    pub is_pinnace: bool,
    /// The key of the host last found there.
    pub host_key: Option<String>,
}

struct OverlayState {
    persisted: TailnetState,
    self_user_id: i64,
    /// Our home region, which its DERP connection follows; 0 while there is none.
    preferred_derp: watch::Sender<u16>,
    /// Whether `netcheck` chose the home by its round trip, rather than the map's pick standing in.
    home_measured: bool,
    derp_map: DerpMap,
    /// Our addresses on the physical networks, at the ports of our sockets.
    lan: Vec<SocketAddr>,
    /// The public addresses others saw us at, newest first.
    mapped: Vec<SocketAddr>,
    relay_candidates: Vec<[u8; 32]>,
    peers: HashMap<[u8; 32], PeerSlot>,
    by_disco: HashMap<[u8; 32], [u8; 32]>,
    by_ip: HashMap<IpAddr, [u8; 32]>,
    /// One for every region of `derp_map`.
    derp_clients: HashMap<u16, DerpHandle>,
    /// The clients' ways open, by the overlay port each sends from: the peer it goes to, and where the peer's
    /// datagrams go.
    ways: HashMap<u16, (IpAddr, Sink)>,
    /// A host's port, and this node as the way back to the clients whose datagrams it hands to it.
    host: Option<(Weak<Port>, Arc<dyn Reply>)>,
}

impl OverlayState {
    /// Records that the peer `node_key` speaks disco as `disco`, and gives its slot if it has one.
    fn learn_disco(&mut self, disco: [u8; 32], node_key: [u8; 32]) -> Option<&mut PeerSlot> {
        self.by_disco.insert(disco, node_key);
        let slot = self.peers.get_mut(&node_key)?;
        slot.info.disco_key = disco;
        Some(slot)
    }

    /// Takes `fresh` as our LAN endpoints; whether they changed. The mappings seen from the network we left go too.
    fn set_lan(&mut self, fresh: Vec<SocketAddr>) -> bool {
        if self.lan == fresh {
            return false;
        }
        for slot in self.peers.values_mut() {
            slot.lan.clone_from(&fresh);
        }
        self.lan = fresh;
        self.mapped.clear();
        true
    }

    /// Our endpoints as they are advertised: the mappings that aren't LAN ones, then the LAN ones. Mappings lead
    /// because a peer pings only the first `MAX_PEER_ENDPOINTS`, and a Mac's IPv6 addresses alone can fill that.
    fn advertised(&self) -> Vec<(SocketAddr, EndpointType)> {
        let mapped = self.mapped.iter().filter(|ep| !self.lan.contains(ep)).map(|ep| (*ep, EndpointType::Stun));
        let lan = self.lan.iter().map(|ep| (*ep, EndpointType::Local));
        mapped.chain(lan).collect()
    }
}

/// Live embedded Tailnet node: a way into a host's listener, and from a client's paths to its hosts.
pub struct TailnetNode {
    node_key: PrivateKey,
    disco_key: PrivateKey,
    /// The UDP sockets, IPv4's then IPv6's, by lane. Lane 0 is the one our LAN endpoints are at and peer relays bind.
    udp: [Vec<RwLock<Option<Arc<UdpSocket>>>>; 2],
    overlay: Mutex<OverlayState>,
    derp_tx: mpsc::Sender<DerpPacket>,
    map_update_notify: Notify,
    netmap_ready: Notify,
    /// A dial waits for the netmap: the control loop tries again at once, rather than after its pause.
    netmap_wanted: Notify,
    /// Asks for the DERP regions to be measured again, as the netmap or the network changed.
    netcheck_notify: Notify,
    /// STUN answers the data plane received, for the measuring round that sent the requests.
    stun_tx: mpsc::Sender<netcheck::StunAnswer>,
    status_tx: watch::Sender<TailnetStatus>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    closed: watch::Sender<bool>,
}

impl TailnetNode {
    pub async fn resume(state_json: &str) -> Result<Arc<Self>, Error> {
        let persisted = TailnetState::from_json(state_json)?;
        persisted.node_key()?;
        persisted.machine_key()?;
        persisted.nl_public()?;
        let mut udp = [Vec::new(), Vec::new()];
        for v6 in [false, true] {
            for lane in 0..UDP_LANES[usize::from(v6)] + EXIT_LANES {
                udp[usize::from(v6)].push(overlay::bind_lane(v6, lane).await);
            }
        }
        let node = Self::new(persisted, udp)?;
        node.refresh_lan();
        let control = Arc::clone(&node);
        node.lock_tasks().extend([
            tokio::spawn(async move { control.run_control_loop(changes()).await }),
            tokio::spawn(watch_sleep()),
        ]);
        Ok(node)
    }

    /// A node of `persisted` on the given sockets, IPv4's then IPv6's by lane, with its data plane running. Its control
    /// loop is the caller's to start.
    fn new(persisted: TailnetState, udp: [Vec<Option<Arc<UdpSocket>>>; 2]) -> Result<Arc<Self>, Error> {
        let status = TailnetStatus {
            connected: false,
            account: persisted.account_display(),
            ipv4: persisted.ipv4.map_or_else(String::new, |ip| ip.to_string()),
            devices_online: 0,
            problem: None,
        };
        let (derp_tx, derp_rx) = mpsc::channel(256);
        let (stun_tx, stun_rx) = mpsc::channel(256);
        let node = Arc::new(Self {
            node_key: persisted.node_key()?,
            disco_key: PrivateKey::generate(),
            udp: udp.map(|lanes| lanes.into_iter().map(RwLock::new).collect()),
            overlay: Mutex::new(OverlayState {
                persisted,
                self_user_id: 0,
                preferred_derp: watch::Sender::new(0),
                home_measured: false,
                derp_map: DerpMap::default(),
                lan: Vec::new(),
                mapped: Vec::new(),
                relay_candidates: Vec::new(),
                peers: HashMap::new(),
                by_disco: HashMap::new(),
                by_ip: HashMap::new(),
                derp_clients: HashMap::new(),
                ways: HashMap::new(),
                host: None,
            }),
            derp_tx,
            map_update_notify: Notify::new(),
            netmap_ready: Notify::new(),
            netmap_wanted: Notify::new(),
            netcheck_notify: Notify::new(),
            stun_tx,
            status_tx: watch::Sender::new(status),
            tasks: Mutex::new(Vec::new()),
            closed: watch::Sender::new(false),
        });
        let dataplane = Arc::clone(&node);
        let netcheck = Arc::clone(&node);
        node.lock_tasks().extend([
            tokio::spawn(async move { dataplane.run_dataplane_loop(derp_rx).await }),
            tokio::spawn(async move { netcheck.run_netcheck_loop(stun_rx).await }),
        ]);
        for v6 in [false, true] {
            for lane in 0..node.udp[usize::from(v6)].len() {
                let receiver = Arc::clone(&node);
                node.lock_tasks().push(tokio::spawn(async move { receiver.run_udp_lane(v6, lane).await }));
            }
        }
        Ok(node)
    }

    pub fn status(&self) -> TailnetStatus {
        self.status_tx.borrow().clone()
    }

    pub fn subscribe_status(&self) -> watch::Receiver<TailnetStatus> {
        self.status_tx.subscribe()
    }

    pub fn subscribe_closed(&self) -> watch::Receiver<bool> {
        self.closed.subscribe()
    }

    pub fn state_json(&self) -> String {
        self.lock_overlay().persisted.to_json().unwrap_or_default()
    }

    /// Peers in the Tailnet that could be hosts: those not known to be offline, without the iOS ones.
    pub fn peers(&self) -> Vec<TailnetPeer> {
        let st = self.lock_overlay();
        peers_from_overlay(&st)
    }

    /// Where the peer at `ip` answers on our own network, while it does.
    pub fn lan_ip(&self, ip: &str) -> Option<Ipv4Addr> {
        let st = self.lock_overlay();
        st.peers.get(st.by_ip.get(&ip.parse().ok()?)?)?.lan_ip()
    }

    /// Whether `ip` belongs to a known peer in the current Tailnet NetMap.
    pub fn has_peer_ip(&self, ip: &str) -> bool {
        ip.trim()
            .parse::<IpAddr>()
            .is_ok_and(|addr| self.lock_overlay().by_ip.contains_key(&addr))
    }

    /// Opens this node as a way into a host's listener: what a Tailnet peer sends to `<this-mac-tailscale-ip>:5988`
    /// is decrypted in userspace and reaches the listener's port like any other datagram, so the peer's connections
    /// come out of `Listener::accept()`, and move to and from the Tailnet as the client finds better ways.
    pub fn attach_listener(self: &Arc<Self>, answerer: &Answerer) {
        let way: Arc<dyn Reply> = Arc::new(dial::HostWay(Arc::downgrade(self)));
        self.lock_overlay().host = Some((Arc::downgrade(answerer.port()), way));
    }

    pub async fn logout(&self) {
        let (persisted, node_pub) = {
            let st = self.lock_overlay();
            (st.persisted.clone(), self.node_key.public_bytes())
        };
        self.close();
        if let Ok(machine_key) = persisted.machine_key()
            && let Ok(Ok(ctrl)) =
                tokio::time::timeout(Duration::from_secs(5), ControlSession::connect(&persisted.control_url, &machine_key))
                    .await
        {
            let _ = tokio::time::timeout(
                Duration::from_secs(5),
                ctrl.register(&persisted, &node_pub, None, "", true),
            )
            .await;
        }
    }

    pub fn close(&self) {
        self.closed.send_replace(true);
        for slot in self.udp.iter().flatten() {
            *slot.write().unwrap_or_else(PoisonError::into_inner) = None;
        }
        for handle in self.lock_tasks().drain(..) {
            handle.abort();
        }
        let mut st = self.lock_overlay();
        st.derp_clients.clear();
        st.ways.clear();
        st.host = None;
    }

    /// How many lanes of the family there are to send from: up to the last that has a socket now.
    pub(super) fn lanes(&self, v6: bool) -> usize {
        let used = (0..self.udp[usize::from(v6)].len()).rev().find(|lane| self.udp_socket(v6, *lane).is_some());
        used.map_or(0, |last| last + 1)
    }

    pub(super) fn udp_socket(&self, v6: bool, lane: usize) -> Option<Arc<UdpSocket>> {
        self.udp[usize::from(v6)][lane].read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub(super) fn set_udp_socket(&self, v6: bool, lane: usize, sock: Option<Arc<UdpSocket>>) {
        *self.udp[usize::from(v6)][lane].write().unwrap_or_else(PoisonError::into_inner) = sock;
    }

    fn lock_overlay(&self) -> std::sync::MutexGuard<'_, OverlayState> {
        self.overlay.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lock_tasks(&self) -> std::sync::MutexGuard<'_, Vec<JoinHandle<()>>> {
        self.tasks.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for TailnetNode {
    fn drop(&mut self) {
        self.close();
    }
}

fn peers_from_overlay(st: &OverlayState) -> Vec<TailnetPeer> {
    let mut list: Vec<TailnetPeer> = st
        .peers
        .values()
        .filter(|slot| may_host(&slot.info))
        .filter_map(|slot| {
            let ip = slot.info.primary_ip()?.to_string();
            let raw = if !slot.info.hostname.is_empty() {
                slot.info.hostname.as_str()
            } else {
                slot.info.name.as_str()
            };
            let name = raw.strip_suffix("-pinnace").unwrap_or(raw).to_owned();
            let same_user = st.self_user_id != 0 && slot.info.user_id == st.self_user_id;
            let online = slot.info.online == Some(true);
            let is_pinnace = is_pinnace_peer(&slot.info);
            let hosts = &st.persisted.host_peers;
            let host_key = hosts.iter().find(|(_, at)| Some(**at) == slot.info.primary_ip()).map(|(key, _)| key.clone());
            Some(TailnetPeer { ip, name, os: slot.info.os.clone(), same_user, online, is_pinnace, host_key })
        })
        .collect();
    list.sort_by_cached_key(|peer| {
        (!peer.is_pinnace, !peer.online, !peer.same_user, !peer.os.eq_ignore_ascii_case("macos"), peer.ip.clone())
    });
    list
}

/// Counts the other devices with Pinnace online. A computer's host and client are a node each: they share its addresses
/// on its own networks, and so count once, or not at all on that computer. A public IPv4 address says nothing, as every
/// device behind one router has it.
fn devices_online(st: &OverlayState) -> u32 {
    let mut seen: HashSet<IpAddr> = st.lan.iter().map(SocketAddr::ip).collect();
    let others = st.peers.values().filter(|slot| {
        let own = slot.info.endpoints.iter().map(SocketAddr::ip).filter(|ip| match ip {
            IpAddr::V4(ip) => ip.is_private(),
            IpAddr::V6(_) => true,
        });
        slot.info.online == Some(true)
            && is_pinnace_peer(&slot.info)
            && own.fold(true, |is_new, ip| seen.insert(ip) && is_new)
    });
    others.count() as u32
}

/// Whether a peer could be a host: not known to be offline, and not on iOS, which has no host. An Android device may be
/// a host, a client or both, and its netmap entry doesn't say which.
fn may_host(info: &PeerInfo) -> bool {
    info.online != Some(false) && !info.os.eq_ignore_ascii_case("ios")
}

fn is_pinnace_peer(info: &PeerInfo) -> bool {
    let name = info.name.trim_end_matches('.');
    info.hostname.ends_with("-pinnace")
        || name.ends_with("-pinnace")
        || name.split('.').next().is_some_and(|first| first.ends_with("-pinnace"))
}
