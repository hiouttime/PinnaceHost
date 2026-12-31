//! The phone's side of reaching a host: the ways to it, the relay carried over one, the status check that asks the host
//! what it would do, and the look from afar that finds it through mailboxes. The apps drive these through `HostPaths`,
//! `RelayClient`, `check_host`, `HostChecks` and `Tailnet`. This module holds what they share, and the rules that need
//! no sockets.

pub mod afar;
pub mod agents;
pub mod check;
pub mod conversations;
pub mod devices;
pub mod diagnose;
pub mod display;
pub mod keys;
pub mod live;
pub mod mailbox;
pub mod paths;
pub mod pattern;
pub mod relay;
pub mod schedule;
pub mod session;
pub mod stream;
pub mod traits;

use std::net::{IpAddr, Ipv4Addr};

use pinnace_core::transport::PORT;

use crate::codec::{AuthenticationFailure, Failure, Integer};
use crate::{PathKind, PinnaceError, SavedAddress, TailnetProblem};

/// Which ways a connection may use. `Automatic` takes any the host answers over; the others keep sessions to one kind,
/// for the debug setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum PathChoice {
    Automatic,
    Punched,
    Relayed,
    Tailnet,
}

impl PathChoice {
    pub fn includes(self, kind: PathChoice) -> bool {
        self == PathChoice::Automatic || self == kind
    }

    /// Whether an ICE candidate, in SDP form, is one this choice may use.
    pub fn allows(self, candidate: &str) -> bool {
        match self {
            PathChoice::Automatic => true,
            PathChoice::Punched => candidate.contains(" typ srflx") || candidate.contains(" tcptype so"),
            PathChoice::Relayed => candidate.contains(" typ relay"),
            PathChoice::Tailnet => false,
        }
    }
}

/// How far a look from afar has got, in the order it goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, uniffi::Enum)]
pub enum AfarStage {
    Gathering,
    AwaitingAnswer,
    CheckingPaths,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NetworkStatus {
    Satisfied,
    Unsatisfied,
    RequiresConnection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum InterfaceKind {
    Wifi,
    WiredEthernet,
    Cellular,
    Loopback,
    Other,
}

/// The phone's network as the platform reports it, for the path to the host and for telling when it changed.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NetworkSnapshot {
    pub status: NetworkStatus,
    /// The kinds of interface the path goes over. A tunnel such as a VPN counts as `Other`.
    pub used: Vec<InterfaceKind>,
    pub interfaces: Vec<String>,
    pub gateways: Vec<String>,
    pub supports_ipv4: bool,
    pub supports_ipv6: bool,
    pub expensive: bool,
    pub constrained: bool,
}

/// How a connection reaches the host, which decides how much video is worth sending over it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NetworkLink {
    /// Over Wi-Fi or Ethernet to a host on the same network: the data costs nothing.
    Local,
    /// Through a router to another network, or over an overlay network such as Tailscale.
    Internet,
    /// Over cellular or a hotspot, or with Low Data Mode on: the data may cost.
    Metered,
    /// Through Surge Ponte, between a person's own devices, over a network that costs nothing.
    SurgePonte,
}

/// `peer_ip` is the address the connection reached the host at, which says whether the host is near. `label` is the
/// name the way was added under.
pub fn network_link(path: Option<&NetworkSnapshot>, peer_ip: &str, label: &str) -> NetworkLink {
    let Some(path) = path else { return NetworkLink::Internet };
    if path.expensive || path.constrained {
        return NetworkLink::Metered;
    }
    // Surge answers a name under .sgponte with an address it makes up, which says nothing of where the host is.
    let label = label.to_lowercase();
    if label.ends_with(".sgponte") {
        return NetworkLink::SurgePonte;
    }
    // Overlay networks run in a tunnel, whose addresses don't say whether the host is near.
    let direct = !path.used.contains(&InterfaceKind::Other)
        && (path.used.contains(&InterfaceKind::Wifi) || path.used.contains(&InterfaceKind::WiredEthernet));
    if !direct {
        return NetworkLink::Internet;
    }
    // Multicast DNS, which answers names under .local, never leaves the network.
    if label.ends_with(".local") {
        return NetworkLink::Local;
    }
    if is_nearby(peer_ip) { NetworkLink::Local } else { NetworkLink::Internet }
}

/// Whether `ip` is in a range that stays on the local network: 10/8, 172.16/12, 192.168/16, link-local 169.254/16 and
/// fe80::/10, plus unique local fc00::/7.
fn is_nearby(ip: &str) -> bool {
    match ip.parse::<IpAddr>() {
        Ok(IpAddr::V4(address)) => {
            let [first, second, ..] = address.octets();
            first == 10
                || (first == 172 && (second & 0xF0) == 16)
                || (first == 192 && second == 168)
                || (first == 169 && second == 254)
        }
        Ok(IpAddr::V6(address)) => {
            let first = address.segments()[0];
            (first & 0xFFC0) == 0xFE80 || (first & 0xFE00) == 0xFC00
        }
        Err(_) => false,
    }
}

/// Where a relay's connection goes: the saved address it was reached at, or the channel that found the way.
#[derive(Debug, Clone, uniffi::Enum)]
pub enum Route {
    Address { address: SavedAddress },
    Channel { label: String },
}

/// Reads an address as typed in two fields: a name or IP address, such as `mac.local` or `fe80::1`, and a port, the usual
/// one when empty. `None` without a host, or with a port that isn't one.
#[uniffi::export]
pub fn parse_saved_address(host: String, port: String) -> Option<SavedAddress> {
    // An IPv6 address may come in brackets, as in a URL.
    let host = host.trim().trim_matches(['[', ']']);
    // A single colon is a port typed into the host's field; an IPv6 address has several.
    if host.is_empty() || host.contains(char::is_whitespace) || host.matches(':').count() == 1 {
        return None;
    }
    let port = match port.trim() {
        "" => PORT,
        typed => typed.parse().ok().filter(|&number| number > 0)?,
    };
    Some(SavedAddress { host: host.to_owned(), port })
}

#[uniffi::export]
impl SavedAddress {
    /// As it would be typed, with the port only when it isn't the usual one.
    pub fn label(&self) -> String {
        let SavedAddress { host, port } = self;
        match *port {
            PORT => host.clone(),
            port if host.contains(':') => format!("[{host}]:{port}"),
            port => format!("{host}:{port}"),
        }
    }
}

impl SavedAddress {
    /// Whether it is in 100.64.0.0/10, which Tailscale gives its devices' addresses from.
    fn is_on_tailnet(&self) -> bool {
        self.host.parse::<Ipv4Addr>().is_ok_and(|ip| ip.octets()[0] == 100 && ip.octets()[1] & 0xC0 == 64)
    }
}

/// One second of what a relay carried, which the app shows and the host's bitrate follows.
#[derive(Debug, Clone, uniffi::Record)]
pub struct StreamSample {
    pub bytes: Integer,
    pub milliseconds: Integer,
    pub frames: Integer,
    pub queue_delay: Integer,
    pub round_trip: Option<Integer>,
    pub path_kind: PathKind,
    pub route: Option<Route>,
}

/// How good a kind of way is, lower is better. No way at all is worst.
pub fn rank(kind: Option<PathKind>) -> u8 {
    match kind {
        Some(PathKind::Direct) => 0,
        Some(PathKind::Lan) => 1,
        Some(PathKind::Punched) => 2,
        Some(PathKind::Tcp) => 3,
        Some(PathKind::PeerRelay) => 4,
        Some(PathKind::Relayed) => 5,
        Some(PathKind::Unknown) => 6,
        None => u8::MAX,
    }
}

/// Why reaching or using a host failed, by the kind the apps word for the person.
#[derive(Debug, Clone, thiserror::Error, uniffi::Error)]
pub enum ClientError {
    #[error("no address of the host is saved")]
    NoAddresses,
    #[error("the host can't be found from afar")]
    NoRemoteAccess,
    #[error("the host can't be reached")]
    Unreachable,
    #[error("this device is offline")]
    Offline,
    #[error("the host isn't responding")]
    NotResponding,
    #[error("the host presented another key")]
    HostKeyChanged,
    #[error("this device has no key")]
    NoDeviceKey,
    #[error("the connection closed")]
    ConnectionClosed,
    #[error("the host speaks protocol version {host}, this end speaks {client}")]
    VersionMismatch { host: u8, client: u8 },
    #[error("{detail}")]
    ProtocolViolation { detail: String },
    #[error("{problem:?}")]
    Tailnet { problem: TailnetProblem },
    #[error("the host turned this device away: {reason:?}")]
    AuthenticationFailed { reason: AuthenticationFailure },
    /// The person stopped pairing, or didn't give the password.
    #[error("pairing cancelled; the password wasn't sent")]
    PairingDeclined,
    /// The host couldn't prove it shows the code typed here, which the host that shows it always can, or it said hello
    /// by a key this device doesn't know.
    #[error("the host couldn't prove it shows the code typed here; the password wasn't sent")]
    PairingUnverified,
    /// The person chose neither to watch nor to take over from the device operating the host.
    #[error("cancelled choosing to watch or take over")]
    RoleDeclined,
    /// The host couldn't make the session, by its own account.
    #[error("the host failed: {failure:?}")]
    HostFailed { failure: Failure },
    #[error("{detail}")]
    Other { detail: String },
}

/// What the person can do about a `ClientError`. Connecting to a key already refused, or to an older protocol, can't help
/// without acting on it first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Remedy {
    Retry,
    PairAgain,
    /// Having the host update itself: its protocol is older, or it said something unexpected.
    Update,
}

#[uniffi::export]
impl ClientError {
    /// Whether the network, or the lack of a way to the host, kept it out of reach, so looking for it again may help. A
    /// session the host ended stays ended.
    pub fn is_network(&self) -> bool {
        match self {
            ClientError::NoAddresses
            | ClientError::NoRemoteAccess
            | ClientError::Unreachable
            | ClientError::Offline
            | ClientError::NotResponding
            | ClientError::NoDeviceKey
            | ClientError::Tailnet { .. }
            | ClientError::Other { .. } => true,
            ClientError::HostKeyChanged
            | ClientError::ConnectionClosed
            | ClientError::VersionMismatch { .. }
            | ClientError::ProtocolViolation { .. }
            | ClientError::AuthenticationFailed { .. }
            | ClientError::PairingDeclined
            | ClientError::PairingUnverified
            | ClientError::RoleDeclined
            | ClientError::HostFailed { .. } => false,
        }
    }

    pub fn remedy(&self) -> Remedy {
        match self {
            ClientError::HostKeyChanged => Remedy::PairAgain,
            ClientError::VersionMismatch { host, client } if host < client => Remedy::Update,
            ClientError::ProtocolViolation { .. } => Remedy::Update,
            _ => Remedy::Retry,
        }
    }
}

impl From<PinnaceError> for ClientError {
    fn from(error: PinnaceError) -> Self {
        match error {
            PinnaceError::Closed => ClientError::ConnectionClosed,
            PinnaceError::Dead { .. } => ClientError::NotResponding,
            PinnaceError::VersionMismatch { peer, own } => ClientError::VersionMismatch { host: peer, client: own },
            PinnaceError::Protocol { detail } => ClientError::ProtocolViolation { detail },
            PinnaceError::Tailnet { problem } => ClientError::Tailnet { problem },
            PinnaceError::Network { detail } | PinnaceError::Identity { detail } => ClientError::Other { detail },
        }
    }
}

/// A foreign mailbox failing on its side, as when Swift threw something other than a `ClientError`.
impl From<uniffi::UnexpectedUniFFICallbackError> for ClientError {
    fn from(error: uniffi::UnexpectedUniFFICallbackError) -> Self {
        ClientError::Other { detail: error.reason }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(host: &str, port: &str) -> Option<(String, u16)> {
        parse_saved_address(host.into(), port.into()).map(|address| (address.host, address.port))
    }

    #[test]
    fn a_typed_address_loses_its_brackets_and_takes_the_usual_port() {
        assert_eq!(typed(" mac.local\n", " "), Some(("mac.local".into(), 5988)));
        assert_eq!(typed("[fe80::1]", " 6000 "), Some(("fe80::1".into(), 6000)));
    }

    #[test]
    fn what_is_no_address_is_turned_down() {
        for (host, port) in [("", ""), ("[]", ""), ("my mac", ""), ("mac.local:22", ""), ("mac", "0"), ("mac", "65536"), ("mac", "x")] {
            assert_eq!(typed(host, port), None, "{host:?} {port:?}");
        }
    }

    #[test]
    fn a_label_shows_only_an_unusual_port() {
        let label = |host: &str, port| SavedAddress { host: host.into(), port }.label();
        assert_eq!(label("fe80::1", 5988), "fe80::1");
        assert_eq!(label("mac.local", 6000), "mac.local:6000");
        assert_eq!(label("fe80::1", 6000), "[fe80::1]:6000");
    }

    fn snapshot(used: Vec<InterfaceKind>, expensive: bool) -> NetworkSnapshot {
        NetworkSnapshot {
            status: NetworkStatus::Satisfied,
            used,
            interfaces: vec!["en0".into()],
            gateways: vec!["192.168.1.1".into()],
            supports_ipv4: true,
            supports_ipv6: true,
            expensive,
            constrained: false,
        }
    }

    #[test]
    fn no_path_is_internet() {
        assert_eq!(network_link(None, "192.168.1.20", "mac.local"), NetworkLink::Internet);
    }

    #[test]
    fn expensive_is_metered_before_the_ponte_name() {
        let path = snapshot(vec![InterfaceKind::Cellular], true);
        assert_eq!(network_link(Some(&path), "10.0.0.2", "mac.sgponte"), NetworkLink::Metered);
    }

    #[test]
    fn ponte_name_wins_over_a_local_wifi_path() {
        let path = snapshot(vec![InterfaceKind::Wifi], false);
        assert_eq!(network_link(Some(&path), "10.0.0.2", "MAC.SGPonte"), NetworkLink::SurgePonte);
    }

    #[test]
    fn a_tunnel_is_internet_even_when_the_host_is_near() {
        let path = snapshot(vec![InterfaceKind::Wifi, InterfaceKind::Other], false);
        assert_eq!(network_link(Some(&path), "10.0.0.2", "mac.local"), NetworkLink::Internet);
    }

    #[test]
    fn a_local_name_on_wifi_is_local_whatever_the_address() {
        let path = snapshot(vec![InterfaceKind::Wifi], false);
        assert_eq!(network_link(Some(&path), "100.64.0.9", "Mac.local"), NetworkLink::Local);
    }

    #[test]
    fn a_near_address_on_ethernet_is_local() {
        let path = snapshot(vec![InterfaceKind::WiredEthernet], false);
        assert_eq!(network_link(Some(&path), "192.168.1.20", "192.168.1.20"), NetworkLink::Local);
        assert_eq!(network_link(Some(&path), "8.8.8.8", "8.8.8.8"), NetworkLink::Internet);
    }

    #[test]
    fn cellular_without_a_cost_flag_is_internet() {
        let path = snapshot(vec![InterfaceKind::Cellular], false);
        assert_eq!(network_link(Some(&path), "10.0.0.2", "10.0.0.2"), NetworkLink::Internet);
    }

    #[test]
    fn near_ranges_are_the_local_ones() {
        let near = ["10.1.2.3", "172.16.0.1", "172.31.255.255", "192.168.1.1", "169.254.1.1", "fe80::1", "fd00::1"];
        let far = ["172.32.0.1", "172.15.0.1", "8.8.8.8", "2001:db8::1", "not an address"];
        assert!(near.iter().all(|ip| is_nearby(ip)));
        assert!(far.iter().all(|ip| !is_nearby(ip)));
    }

    #[test]
    fn choice_includes_and_allows() {
        let punched = "candidate:1 1 UDP 100 203.0.113.5 5000 typ srflx raddr 10.0.0.2 rport 5988";
        let relayed = "candidate:2 1 UDP 100 198.51.100.7 3478 typ relay raddr 0.0.0.0 rport 0";
        let host = "candidate:3 1 UDP 100 10.0.0.2 5988 typ host";
        assert!(PathChoice::Automatic.allows(host) && PathChoice::Automatic.allows(relayed));
        assert!(PathChoice::Punched.allows(punched) && !PathChoice::Punched.allows(relayed));
        assert!(PathChoice::Relayed.allows(relayed) && !PathChoice::Relayed.allows(host));
        assert!(!PathChoice::Tailnet.allows(punched));
        assert!(PathChoice::Automatic.includes(PathChoice::Punched));
        assert!(PathChoice::Relayed.includes(PathChoice::Relayed));
        assert!(!PathChoice::Relayed.includes(PathChoice::Punched));
    }

    #[test]
    fn rank_prefers_direct_and_no_way_is_worst() {
        let kinds = [PathKind::Direct, PathKind::Lan, PathKind::Punched, PathKind::Tcp, PathKind::PeerRelay, PathKind::Relayed, PathKind::Unknown];
        let ranks: Vec<u8> = kinds.into_iter().map(|kind| rank(Some(kind))).collect();
        assert_eq!(ranks, vec![0, 1, 2, 3, 4, 5, 6]);
        assert_eq!(rank(None), u8::MAX);
    }

    #[test]
    fn afar_stages_run_in_order() {
        assert!(AfarStage::Gathering < AfarStage::AwaitingAnswer && AfarStage::AwaitingAnswer < AfarStage::CheckingPaths);
    }
}
