//! This device's own physical links, and keeping a socket on one, whichever way the system's route leads.

use std::collections::HashSet;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::sync::LazyLock;
use std::time::{Duration, SystemTime};

/// A socket `bind_interface` can scope: a file descriptor on Unix, a `SOCKET` on Windows.
#[cfg(unix)]
pub(crate) use std::os::fd::AsFd as AsSocket;
#[cfg(windows)]
pub(crate) use std::os::windows::io::AsSocket;

use tokio::sync::watch;

use crate::interfaces::{self, Interface, Medium};

/// AliDNS per family: where the kernel routes an unbound socket toward it shows which link holds the default route.
/// Nothing is sent.
const ROUTE_PROBE_V4: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(223, 5, 5, 5), 53));
const ROUTE_PROBE_V6: SocketAddr =
    SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::new(0x2400, 0x3200, 0, 0, 0, 0, 0, 1), 53, 0, 0));

/// Poked when the network changed: as the platform says, or else as `exits` reads it, or after a sleep.
static CHANGED: LazyLock<watch::Sender<()>> = LazyLock::new(|| watch::Sender::new(()));

/// Has everything that watches the network start anew on the one there is now.
pub fn network_changed() {
    CHANGED.send_replace(());
}

/// Tells each time the network changed.
pub(crate) fn changes() -> watch::Receiver<()> {
    CHANGED.subscribe()
}

/// Says that the network changed after the device slept or the app was suspended, which no platform tells. The network may
/// look the same then, but the servers have hung up and the routers have forgotten our sockets.
pub(crate) async fn watch_sleep() {
    const BEAT: Duration = Duration::from_secs(1);
    /// A shorter sleep leaves the connections be, as they mostly outlive it.
    const SLEPT: Duration = Duration::from_secs(60);
    loop {
        // By the wall clock, which goes on through a sleep.
        let seen = SystemTime::now();
        tokio::time::sleep(BEAT).await;
        let away = seen.elapsed().unwrap_or_default();
        if away >= SLEPT {
            log::info!("the core was suspended for {} s; connecting afresh", away.as_secs());
            network_changed();
        }
    }
}

/// What tells the network in use from another: the address the system sends from, `routed`, and that of the link under
/// it, as a tunnel's own is the same on any network. Behind a tunnel that link is taken to be a cable before Wi-Fi. The
/// other `links` come and go without a change, such as Wi-Fi beside a cable. Only IPv4 counts, as IPv6 addresses are
/// replaced every day on a network that stays.
pub(super) fn network_of(links: Vec<Interface>, routed: Option<IpAddr>) -> [Option<IpAddr>; 2] {
    let link = links.into_iter().min_by_key(|link| (Some(link.ip) != routed, link.medium, link.name.clone()));
    [routed, link.map(|link| link.ip)]
}

/// Every address a peer can reach on the physical links in use (plus loopback when `include_loopback`), each once.
pub(crate) fn physical_addresses(include_loopback: bool) -> Vec<(String, IpAddr)> {
    let all = interfaces::all();
    let loopback = all.iter().filter(|interface| include_loopback && interface.running && interface.ip.is_loopback());
    let loopback: Vec<_> = loopback.cloned().collect();
    let mut seen = HashSet::new();
    in_use(all, routed_addresses())
        .into_iter()
        .chain(loopback)
        .filter(|interface| seen.insert(interface.ip))
        .map(|interface| (interface.name, interface.ip))
        .collect()
}

/// The physical links of `all` in use that lead to the internet in a family, the fastest first, each once. None where a
/// socket can't be put on a link by its interface.
pub(crate) fn links(all: &[Interface], routed: [Option<IpAddr>; 2], v6: bool) -> Vec<Interface> {
    if !cfg!(any(target_os = "macos", target_os = "ios", windows)) {
        return Vec::new();
    }
    let mut links = links_of(in_use(all.to_vec(), routed), v6);
    links.retain(leads_out);
    links
}

/// Whether `link` has a route to the internet, which a fast cable to a NAS hasn't. Nothing is sent. Only Windows goes
/// by the address the socket is bound to: macOS lets a socket bound to one connect with no route at all.
fn leads_out(link: &Interface) -> bool {
    let Some(index) = link.index else { return false };
    let v6 = link.ip.is_ipv6();
    let probe = if v6 { ROUTE_PROBE_V6 } else { ROUTE_PROBE_V4 };
    let ip = match link.ip {
        ip if cfg!(windows) => ip,
        IpAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
        IpAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
    };
    std::net::UdpSocket::bind((ip, 0))
        .is_ok_and(|socket| bind_interface(&socket, index, v6).is_ok() && socket.connect(probe).is_ok())
}

/// The addresses of `all` on the physical links in use. Between Wi-Fi and cellular data the system decides, and what
/// it doesn't use is not used here either, however fast: a phone on Wi-Fi must not spend its data. A cable and Wi-Fi
/// are both in use. The system's choice is what its route, from one of `routed`, runs over, and behind a tunnel that
/// doesn't show it, what costs least.
fn in_use(all: Vec<Interface>, routed: [Option<IpAddr>; 2]) -> Vec<Interface> {
    let kind = |interface: &Interface| interface.medium.max(Medium::Wifi);
    let chosen = routed.into_iter().flatten().find_map(|ip| all.iter().find(|interface| interface.ip == ip)).map(kind);
    let mut links: Vec<_> =
        all.into_iter().filter(|link| link.running && is_physical(&link.name, link.ip)).collect();
    let chosen = chosen
        .filter(|chosen| *chosen != Medium::Unknown && links.iter().any(|link| kind(link) == *chosen))
        .or_else(|| links.iter().map(kind).min());
    links.retain(|link| Some(kind(link)) == chosen);
    links
}

/// A phone's cellular data is one link, however many interfaces it has up.
fn links_of(mut links: Vec<Interface>, v6: bool) -> Vec<Interface> {
    links.retain(|link| link.ip.is_ipv6() == v6);
    links.sort_by_key(|link| (std::cmp::Reverse(link.speed()), link.medium, link.name.clone()));
    links.dedup_by(|next, first| next.name == first.name || next.medium == Medium::Cellular);
    links
}

/// The physical link of `all` the system's own route to the internet leaves by, which sends from `routed`: none while a
/// tunnel has that route. A VPN that carries IPv4 alone may hold the one for IPv6 too, where it gets nowhere: all there
/// is to send from is a link-local address, which counts as no link's here either.
pub(crate) fn routed_link(all: &[Interface], routed: IpAddr) -> Option<String> {
    let link = all.iter().find(|link| link.ip == routed && is_physical(&link.name, link.ip))?;
    // Android's IPv4 over an IPv6-only network runs over an interface beside the network's own.
    Some(link.name.strip_prefix("v4-").unwrap_or(&link.name).to_owned())
}

/// The addresses the system sends from to the internet, IPv4 then IPv6: a tunnel's own while it has the route.
pub(crate) fn routed_addresses() -> [Option<IpAddr>; 2] {
    [ROUTE_PROBE_V4, ROUTE_PROBE_V6].map(routed_from)
}

/// Scopes `socket` to one link with `IP_BOUND_IF` / `IPV6_BOUND_IF`, so it ignores system-wide `0.0.0.0/1` or `::/1`
/// utun routes. Windows needs none of this: it sends from an address only out of the interface that has it (its strong
/// host model), so a socket bound to the link's own address leaves the default route of a TUN adapter aside too.
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub(crate) fn bind_interface(socket: &impl AsSocket, index: u32, ipv6: bool) -> io::Result<()> {
    let socket = socket2::SockRef::from(socket);
    let index = std::num::NonZeroU32::new(index);
    if ipv6 { socket.bind_device_by_index_v6(index) } else { socket.bind_device_by_index_v4(index) }
}

#[cfg(not(any(target_os = "macos", target_os = "ios")))]
pub(crate) fn bind_interface(_: &impl AsSocket, _: u32, _: bool) -> io::Result<()> {
    Ok(())
}

/// Tells Apple's systems that `socket` carries a shared screen, which Wi-Fi then sends in its queue for video, ahead of
/// downloads. It goes no further than this device's own sending: the packets show it only on a network that asks for
/// it. What a listener accepts has the listener's.
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub(crate) fn mark_screen_sharing(socket: &impl AsSocket) {
    use nix::sys::socket::{setsockopt, sockopt::NetServiceType};
    use std::os::fd::AsRawFd;
    /// `NET_SERVICE_TYPE_RV`: "Responsive Multimedia Audio/Video", with screen sharing as Apple's example.
    const RESPONSIVE_VIDEO: i32 = 5;
    let _ = setsockopt(socket.as_fd().as_raw_fd(), NetServiceType, &RESPONSIVE_VIDEO);
}

#[cfg(not(any(target_os = "macos", target_os = "ios")))]
pub(crate) fn mark_screen_sharing(_: &impl AsSocket) {}

/// The same for Android, as a TOS byte: DSCP CS4, which an access point may go by too. AF41, the other one for video,
/// won't do: Linux also reads the byte the old way, and there it means bulk, sent after everything else. It is only for
/// neighbours, as some networks on the internet drop what is marked.
#[cfg(target_os = "android")]
pub(super) const SCREEN_SHARING: u32 = 0x80;

/// Marks `socket`, which reaches `remote` alone, `SCREEN_SHARING` when `remote` is on a physical link's own subnet, and
/// puts it on that link when the system would send to it another way: on Android a VPN's rules come before the routes of
/// the links, their own subnets' included. Elsewhere a link's subnet has the more specific route, and the system does
/// so by itself.
#[cfg(target_os = "android")]
pub(crate) fn reach_neighbour(socket: &impl AsSocket, remote: IpAddr) {
    let Some(link) = beside(interfaces::all(), remote) else { return };
    let socket = socket2::SockRef::from(socket);
    let _ = socket.set_tos_v4(SCREEN_SHARING);
    if routed_from(SocketAddr::new(remote.to_canonical(), 9)) != Some(link.ip) {
        let _ = socket.bind_device(Some(link.name.as_bytes()));
    }
}

#[cfg(not(target_os = "android"))]
pub(crate) fn reach_neighbour(_: &impl AsSocket, _: IpAddr) {}

/// Keeps `socket`, bound to `ip` on the link called `name`, to that link's own subnet when the system doesn't send to
/// the internet from there, as while a VPN is on: its neighbours are answered over the link instead of into the tunnel.
/// With no gateway to go through it reaches nobody else; the internet past the VPN is for the sockets of `exits`.
#[cfg(target_os = "android")]
pub(crate) fn keep_to_subnet(socket: &impl AsSocket, name: &str, ip: IpAddr) {
    use nix::sys::socket::{setsockopt, sockopt::DontRoute};
    use std::os::fd::AsRawFd;
    // The gateway goes first: a socket on the link that still had one would go around the VPN.
    if ip.is_ipv4()
        && routed_from(ROUTE_PROBE_V4) != Some(ip)
        && setsockopt(socket.as_fd().as_raw_fd(), DontRoute, &true).is_ok()
    {
        let _ = socket2::SockRef::from(socket).bind_device(Some(name.as_bytes()));
    }
}

/// The address the kernel sends from toward `remote`, None when it has no route there. Nothing is sent.
fn routed_from(remote: SocketAddr) -> Option<IpAddr> {
    let unspecified =
        if remote.is_ipv6() { IpAddr::V6(Ipv6Addr::UNSPECIFIED) } else { IpAddr::V4(Ipv4Addr::UNSPECIFIED) };
    let socket = std::net::UdpSocket::bind((unspecified, 0)).ok()?;
    socket.connect(remote).ok()?;
    Some(socket.local_addr().ok()?.ip())
}

/// The physical link whose own IPv4 subnet `remote`, another device, is on.
#[cfg(any(target_os = "android", all(test, unix)))]
fn beside(interfaces: Vec<Interface>, remote: IpAddr) -> Option<Interface> {
    let IpAddr::V4(remote) = remote.to_canonical() else { return None };
    interfaces.into_iter().filter(|link| link.running && is_physical(&link.name, link.ip)).find(|link| {
        matches!((link.ip, link.netmask), (IpAddr::V4(ip), Some(mask)) if ip != remote && same_subnet(ip, remote, mask))
    })
}

#[cfg(any(target_os = "android", all(test, unix)))]
pub(crate) fn same_subnet(a: Ipv4Addr, b: Ipv4Addr, netmask: Ipv4Addr) -> bool {
    a & netmask == b & netmask
}

/// Unicast addresses a peer or STUN server can live at: leaves out link-local, loopback, broadcast, multicast, and
/// `198.18.0.0/15` (RFC 2544 benchmarking space, repurposed by TUN proxies such as Mihomo for Fake-IP).
pub(crate) fn is_usable_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            !v4.is_unspecified()
                && !v4.is_loopback()
                && !v4.is_link_local()
                && !v4.is_broadcast()
                && !v4.is_multicast()
                && !is_fake_ip(v4)
        }
        IpAddr::V6(v6) => !v6.is_unspecified() && !v6.is_loopback() && !v6.is_multicast() && !v6.is_unicast_link_local(),
    }
}

/// Whether `ip` is one of the internet's, and none of a private network's or of the shared range carriers and Tailnets
/// use.
pub(crate) fn is_public(ip: IpAddr) -> bool {
    is_usable_ip(ip)
        && match ip {
            IpAddr::V4(v4) => !v4.is_private() && !matches!(v4.octets(), [100, 64..=127, ..]),
            IpAddr::V6(v6) => v6.octets()[0] & 0xe0 == 0x20,
        }
}

pub(crate) fn is_fake_ip(v4: Ipv4Addr) -> bool {
    matches!(v4.octets(), [198, 18 | 19, ..])
}

/// Whether the interface called `name` is a physical link and `ip`, its address, one a peer can reach it at.
pub(crate) fn is_physical(name: &str, ip: IpAddr) -> bool {
    is_physical_interface(name) && is_usable_ip(ip)
}

fn is_physical_interface(name: &str) -> bool {
    !name.starts_with("lo") && !interfaces::is_virtual(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The interfaces of a Mac on a home router, with a VPN, a Parallels network and a link-local address per family.
    fn interfaces_of_a_mac() -> Vec<Interface> {
        vec![
            interface("en0", "192.168.31.254", Medium::Wired, 1000),
            interface("en0", "2408:8352:611:3fd1::ce2", Medium::Wired, 1000),
            interface("en0", "fe80::871:5fd5:e235:ceef", Medium::Wired, 1000),
            interface("en0", "169.254.7.1", Medium::Wired, 1000),
            interface("en1", "192.168.31.103", Medium::Wifi, 1200),
            interface("utun8", "198.18.0.1", Medium::Wired, 0),
            interface("utun8", "2001:2:0:6152::1", Medium::Wired, 0),
            interface("utun8", "fe80::d211:e5ff:fe1b:2f2e", Medium::Wired, 0),
            interface("tailscale0", "100.100.1.2", Medium::Unknown, 0),
            interface("bridge101", "10.211.55.2", Medium::Wired, 0),
            interface("bridge101", "fdb2:2c26:f4e4::1", Medium::Wired, 0),
            interface("vmenet0", "192.168.64.1", Medium::Wired, 100),
            interface("lo0", "127.0.0.1", Medium::Unknown, 0),
            interface("lo0", "::1", Medium::Unknown, 0),
            interface("en2", "0.0.0.0", Medium::Wired, 0),
        ]
    }

    fn interface(name: &str, ip: &str, medium: Medium, rate: u64) -> Interface {
        Interface {
            name: name.to_owned(),
            index: Some(1),
            ip: ip.parse().unwrap(),
            #[cfg(unix)]
            netmask: None,
            running: true,
            medium,
            rate,
        }
    }

    fn ips(interfaces: &[Interface]) -> Vec<String> {
        interfaces.iter().map(|interface| interface.ip.to_string()).collect()
    }

    fn names(interfaces: &[Interface]) -> Vec<&str> {
        interfaces.iter().map(|interface| interface.name.as_str()).collect()
    }

    #[test]
    fn keeps_the_physical_addresses_of_a_mac() {
        let in_use = in_use(interfaces_of_a_mac(), [Some("198.18.0.1".parse().unwrap()), None]);
        assert_eq!(ips(&in_use), ["192.168.31.254", "2408:8352:611:3fd1::ce2", "192.168.31.103"]);
    }

    /// Wi-Fi sends one way at a time, so a cable is faster than one that says a fifth more, and slower than one that
    /// says four times as much.
    #[test]
    fn links_come_each_once_the_fastest_first() {
        let mut mac = in_use(interfaces_of_a_mac(), [None, None]);
        assert_eq!(names(&links_of(mac.clone(), false)), ["en0", "en1"]);
        assert_eq!(names(&links_of(mac.clone(), true)), ["en0"]);
        mac.iter_mut().filter(|link| link.name == "en1").for_each(|link| link.rate = 4000);
        assert_eq!(names(&links_of(mac, false)), ["en1", "en0"]);
    }

    #[test]
    fn only_the_network_in_use_makes_a_change() {
        let network = |gone: &str, routed: &str| {
            let routed = [routed.parse().ok(), None];
            let mut all = interfaces_of_a_mac();
            all.retain(|link| link.name != gone);
            network_of(links_of(in_use(all, routed), false), routed[0])
        };
        let (cable, wifi, tunnel) = ("192.168.31.254", "192.168.31.103", "198.18.0.1");
        assert_eq!(network("en1", cable), network("", cable), "Wi-Fi goes beside a cable");
        assert_eq!(network("en1", tunnel), network("", tunnel), "and behind a tunnel");
        assert_ne!(network("en0", wifi), network("", cable), "the cable goes");
        assert_ne!(network("en0", tunnel), network("", tunnel), "and behind a tunnel");
        assert_ne!(network("", tunnel), network("", cable), "a tunnel comes");
    }

    #[test]
    fn wifi_or_cellular_is_as_the_system_has_it() {
        let phone = |wifi: bool, routed: Option<&str>| {
            let mut all = vec![
                interface("pdp_ip1", "240e:928::7", Medium::Cellular, 0),
                interface("pdp_ip0", "10.20.30.40", Medium::Cellular, 0),
                interface("pdp_ip0", "240e:928::8", Medium::Cellular, 0),
                interface("utun3", "10.8.0.2", Medium::Unknown, 0),
                interface("utun4", "10.8.0.3", Medium::Cellular, 0),
            ];
            all.extend(wifi.then(|| interface("en0", "192.168.1.5", Medium::Wifi, 1)));
            in_use(all, [routed.map(|ip| ip.parse().unwrap()), None])
        };
        let cellular = ["240e:928::7", "10.20.30.40", "240e:928::8"];
        assert_eq!(ips(&phone(true, Some("192.168.1.5"))), ["192.168.1.5"]);
        assert_eq!(ips(&phone(true, Some("10.20.30.40"))), cellular, "Wi-Fi with no internet");
        assert_eq!(ips(&phone(false, Some("10.20.30.40"))), cellular);
        // Behind a tunnel: one that shows what it runs over, one that doesn't, and one that holds a dead route.
        assert_eq!(ips(&phone(true, Some("10.8.0.3"))), cellular);
        assert_eq!(ips(&phone(true, Some("10.8.0.2"))), ["192.168.1.5"]);
        assert_eq!(ips(&phone(true, None)), ["192.168.1.5"]);
        assert_eq!(ips(&phone(false, Some("10.8.0.2"))), cellular);
        // All of a phone's cellular interfaces are one link.
        assert_eq!(names(&links_of(phone(false, None), false)), ["pdp_ip0"]);
        assert_eq!(names(&links_of(phone(false, None), true)), ["pdp_ip0"]);
    }

    #[test]
    fn filters_virtual_interfaces_and_unusable_addresses() {
        for physical in ["en0", "en1", "pdp_ip0", "eth0", "wlan0"] {
            assert!(is_physical_interface(physical), "{physical} should be kept");
        }
        for virtual_if in ["lo0", "utun4", "tun0", "tailscale0", "wg0", "awdl0", "llw0", "bridge0", "vmenet0", "anpi0"] {
            assert!(!is_physical_interface(virtual_if), "{virtual_if} should be filtered");
        }
        for usable in ["192.168.1.5", "10.0.0.8", "100.64.1.2", "1.1.1.1", "240e:928:1400::1", "fd00::1"] {
            assert!(is_usable_ip(usable.parse().unwrap()), "{usable} should be usable");
        }
        for rejected in ["0.0.0.0", "127.0.0.1", "169.254.10.20", "198.18.0.1", "198.19.255.254", "::", "::1", "fe80::1"] {
            assert!(!is_usable_ip(rejected.parse().unwrap()), "{rejected} should be rejected");
        }
    }

    /// The addresses of an Android phone on Wi-Fi with a VPN on.
    #[test]
    #[cfg(unix)]
    fn a_neighbour_is_on_a_physical_links_own_subnet() {
        let link = |remote: &str| {
            let interfaces = [
                ("lo", "127.0.0.1", "255.0.0.0"),
                ("tun0", "10.8.0.2", "255.255.255.0"),
                ("wlan0", "192.168.31.131", "255.255.255.0"),
            ]
            .into_iter()
            .map(|(name, ip, netmask)| Interface {
                netmask: Some(netmask.parse().unwrap()),
                ..interface(name, ip, Medium::Unknown, 0)
            })
            .collect();
            beside(interfaces, remote.parse().unwrap()).map(|link| link.name)
        };
        for neighbour in ["192.168.31.254", "::ffff:192.168.31.254"] {
            assert_eq!(link(neighbour).as_deref(), Some("wlan0"), "{neighbour}");
        }
        // This phone itself, the VPN's own subnet, another subnet of the network, the internet, loopback, IPv6.
        for other in ["192.168.31.131", "10.8.0.1", "192.168.32.4", "223.5.5.5", "127.0.0.1", "fd00::1"] {
            assert_eq!(link(other), None, "{other}");
        }
    }

    #[test]
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    fn the_system_takes_the_mark_for_screen_sharing() {
        use nix::sys::socket::{getsockopt, sockopt::NetServiceType};
        use std::os::fd::AsRawFd;
        let socket = std::net::UdpSocket::bind("[::]:0").unwrap();
        mark_screen_sharing(&socket);
        assert_eq!(getsockopt(socket.as_raw_fd(), NetServiceType), Ok(5));
    }

    #[test]
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    fn a_link_with_no_route_to_the_internet_does_not_lead_out() {
        let index = interfaces::index_of("lo0");
        for ip in ["127.0.0.1", "::1"] {
            assert!(!leads_out(&Interface { index, ..interface("lo0", ip, Medium::Unknown, 0) }));
        }
    }
}
