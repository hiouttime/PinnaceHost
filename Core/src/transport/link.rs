//! This device's own physical links, and keeping a socket on one while a tunnel (a Clash or Surge `utun`) holds the
//! default route: through the tunnel, its userspace NAT sends each flow from a port of its own, so a STUN mapping
//! learned or a hole punched from there leads nowhere a peer can reach.

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};

/// A socket `bind_interface` can scope: a file descriptor on Unix, a `SOCKET` on Windows.
#[cfg(unix)]
pub(crate) use std::os::fd::AsFd as AsSocket;
#[cfg(windows)]
pub(crate) use std::os::windows::io::AsSocket;

use crate::interfaces;

/// AliDNS per family: where the kernel routes an unbound socket toward it shows which link holds the default route.
/// Nothing is sent.
const ROUTE_PROBE_V4: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(223, 5, 5, 5), 53));
const ROUTE_PROBE_V6: SocketAddr =
    SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::new(0x2400, 0x3200, 0, 0, 0, 0, 0, 1), 53, 0, 0));

/// Every up and running physical interface with a usable unicast IP (plus loopback when `include_loopback`), each IP
/// once.
pub(crate) fn physical_addresses(include_loopback: bool) -> Vec<(String, IpAddr)> {
    physical(
        interfaces::all()
            .into_iter()
            .filter(|interface| interface.running)
            .map(|interface| (interface.name, interface.ip)),
        include_loopback,
    )
}

/// The physical link sockets of one family must be scoped to while a tunnel holds that family's default route: the
/// kernel routes an unbound socket from an address no physical link has, yet a physical link of the family is up
/// (`en*` preferred). `None` leaves routing to the OS: no tunnel, no route at all, or a system whose sockets
/// `bind_interface` can't scope. Naming a link there would have the tailnet replace its sockets at every check, as
/// `bound_interface` never matches it.
pub(crate) fn bypass_interface(v6: bool) -> Option<u32> {
    if !cfg!(any(target_os = "macos", target_os = "ios", windows)) {
        return None;
    }
    let routed = routed_from(if v6 { ROUTE_PROBE_V6 } else { ROUTE_PROBE_V4 })?;
    let interfaces = physical_addresses(false);
    if interfaces.iter().any(|(_, ip)| *ip == routed) {
        return None;
    }
    let (name, _) = interfaces
        .iter()
        .filter(|(_, ip)| ip.is_ipv6() == v6)
        .min_by_key(|(name, _)| (!name.starts_with("en"), name.as_str()))?;
    interfaces::index_of(name)
}

/// Where a socket of the family binds to stay on `link`, the physical link `bypass_interface` named, or on no link in
/// particular when `None`. A Mac binds the unspecified address and scopes the socket after with `bind_interface`.
/// Windows sends from an address only out of the interface that has it (its strong host model), so there the socket
/// binds the link's own address: a Clash or Mihomo TUN adapter's default route is then left aside, as `IP_BOUND_IF`
/// leaves a `utun`'s on a Mac.
pub(crate) fn bind_address(v6: bool, link: Option<u32>) -> IpAddr {
    #[cfg(windows)]
    if let Some(index) = link
        && let Some(ip) = link_address(index, v6)
    {
        return ip;
    }
    #[cfg(not(windows))]
    let _ = link;
    if v6 { IpAddr::V6(Ipv6Addr::UNSPECIFIED) } else { IpAddr::V4(Ipv4Addr::UNSPECIFIED) }
}

/// Scopes `socket` to one link with `IP_BOUND_IF` / `IPV6_BOUND_IF`, so it ignores system-wide `0.0.0.0/1` or `::/1`
/// utun routes.
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub(crate) fn bind_interface(socket: &impl AsSocket, index: u32, ipv6: bool) -> std::io::Result<()> {
    let socket = socket2::SockRef::from(socket);
    let index = std::num::NonZeroU32::new(index);
    if ipv6 { socket.bind_device_by_index_v6(index) } else { socket.bind_device_by_index_v4(index) }
}

/// On Windows the socket was put on the link when it was bound, to the address `bind_address` gave: this checks that it
/// was, as a socket bound anywhere else would leave through the tunnel.
#[cfg(windows)]
pub(crate) fn bind_interface(socket: &impl AsSocket, index: u32, ipv6: bool) -> std::io::Result<()> {
    if bound_interface(socket, ipv6) == Some(index) {
        return Ok(());
    }
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, format!("not bound to an address of interface #{index}")))
}

#[cfg(not(any(target_os = "macos", target_os = "ios", windows)))]
pub(crate) fn bind_interface(_: &impl AsSocket, _: u32, _: bool) -> std::io::Result<()> {
    Ok(())
}

/// The link `bind_interface` scoped `socket` to, if any.
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub(crate) fn bound_interface(socket: &impl AsSocket, ipv6: bool) -> Option<u32> {
    let socket = socket2::SockRef::from(socket);
    let index = if ipv6 { socket.device_index_v6() } else { socket.device_index_v4() };
    index.ok().flatten().map(std::num::NonZeroU32::get)
}

/// The link whose address `socket` is bound to, if any: none for the unspecified address.
#[cfg(windows)]
pub(crate) fn bound_interface(socket: &impl AsSocket, ipv6: bool) -> Option<u32> {
    let ip = socket2::SockRef::from(socket).local_addr().ok()?.as_socket()?.ip();
    if ip.is_unspecified() || ip.is_ipv6() != ipv6 {
        return None;
    }
    interfaces::all().into_iter().find(|interface| interface.ip == ip)?.index
}

#[cfg(not(any(target_os = "macos", target_os = "ios", windows)))]
pub(crate) fn bound_interface(_: &impl AsSocket, _: bool) -> Option<u32> {
    None
}

/// The first usable address of the family that the link numbered `index` has.
#[cfg(windows)]
fn link_address(index: u32, v6: bool) -> Option<IpAddr> {
    interfaces::all()
        .into_iter()
        .find(|interface| interface.index == Some(index) && interface.ip.is_ipv6() == v6 && is_usable_ip(interface.ip))
        .map(|interface| interface.ip)
}

/// Puts `socket`, which reaches `remote` alone, on the physical link whose own subnet `remote` is on, when the system
/// would send to it another way: on Android a VPN's rules come before the routes of the links, their own subnets'
/// included. Elsewhere a link's subnet has the more specific route, and the system does so by itself.
#[cfg(target_os = "android")]
pub(crate) fn reach_neighbour(socket: &impl AsSocket, remote: IpAddr) {
    let Some(link) = beside(interfaces::all(), remote) else { return };
    if routed_from(SocketAddr::new(remote.to_canonical(), 9)) != Some(link.ip) {
        let _ = socket2::SockRef::from(socket).bind_device(Some(link.name.as_bytes()));
    }
}

#[cfg(not(target_os = "android"))]
pub(crate) fn reach_neighbour(_: &impl AsSocket, _: IpAddr) {}

/// Keeps `socket`, bound to `ip` on the link called `name`, to that link's own subnet when the system doesn't send to
/// the internet from there, as while a VPN is on: its neighbours are answered over the link instead of into the tunnel,
/// and with no gateway to go through, nothing gets past the VPN to the internet.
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
fn beside(interfaces: Vec<interfaces::Interface>, remote: IpAddr) -> Option<interfaces::Interface> {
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

pub(crate) fn is_fake_ip(v4: Ipv4Addr) -> bool {
    matches!(v4.octets(), [198, 18 | 19, ..])
}

/// The physical ones among `addresses` (plus loopback when `include_loopback`), each IP once.
fn physical(addresses: impl IntoIterator<Item = (String, IpAddr)>, include_loopback: bool) -> Vec<(String, IpAddr)> {
    let mut seen = HashSet::new();
    addresses
        .into_iter()
        .filter(|(name, ip)| (include_loopback && ip.is_loopback()) || is_physical(name, *ip))
        .filter(|(_, ip)| seen.insert(*ip))
        .collect()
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
    fn interfaces_of_a_mac() -> Vec<(String, IpAddr)> {
        [
            ("en0", "192.168.31.254"),
            ("en0", "2408:8352:611:3fd1::ce2"),
            ("en0", "fe80::871:5fd5:e235:ceef"),
            ("en0", "169.254.7.1"),
            ("en1", "192.168.31.103"),
            ("utun8", "198.18.0.1"),
            ("utun8", "2001:2:0:6152::1"),
            ("utun8", "fe80::d211:e5ff:fe1b:2f2e"),
            ("tailscale0", "100.100.1.2"),
            ("bridge101", "10.211.55.2"),
            ("bridge101", "fdb2:2c26:f4e4::1"),
            ("vmenet0", "192.168.64.1"),
            ("lo0", "127.0.0.1"),
            ("lo0", "::1"),
            ("en2", "0.0.0.0"),
        ]
        .into_iter()
        .map(|(name, ip)| (name.to_owned(), ip.parse::<IpAddr>().unwrap()))
        .collect()
    }

    #[test]
    fn keeps_the_physical_addresses_of_a_mac() {
        let ips = |include_loopback| {
            physical(interfaces_of_a_mac(), include_loopback).into_iter().map(|(_, ip)| ip.to_string()).collect::<Vec<_>>()
        };
        assert_eq!(ips(false), ["192.168.31.254", "2408:8352:611:3fd1::ce2", "192.168.31.103"]);
        assert_eq!(ips(true), ["192.168.31.254", "2408:8352:611:3fd1::ce2", "192.168.31.103", "127.0.0.1", "::1"]);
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
            .map(|(name, ip, netmask)| interfaces::Interface {
                name: name.to_owned(),
                index: Some(1),
                ip: ip.parse().unwrap(),
                netmask: Some(netmask.parse().unwrap()),
                running: true,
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
    fn reads_back_the_link_a_socket_is_scoped_to() {
        let lo0 = interfaces::index_of("lo0").unwrap();
        for (unspecified, v6) in [(IpAddr::V4(Ipv4Addr::UNSPECIFIED), false), (IpAddr::V6(Ipv6Addr::UNSPECIFIED), true)] {
            let socket = std::net::UdpSocket::bind((unspecified, 0)).unwrap();
            assert_eq!(bound_interface(&socket, v6), None);
            bind_interface(&socket, lo0, v6).unwrap();
            assert_eq!(bound_interface(&socket, v6), Some(lo0));
        }
    }

    /// On Windows a socket is on a link by the address it binds: one bound where `bind_address` says is on the link,
    /// and one bound to the unspecified address is on none, which `bind_interface` won't pass.
    #[test]
    #[cfg(windows)]
    fn a_socket_bound_to_a_links_address_is_on_that_link() {
        assert!(bind_address(false, None).is_unspecified());
        let Some((name, _)) = physical_addresses(false).into_iter().find(|(_, ip)| ip.is_ipv4()) else { return };
        let index = interfaces::index_of(&name).expect("the link's index");
        let address = bind_address(false, Some(index));
        assert!(!address.is_unspecified(), "{name} has an address to bind");
        let socket = std::net::UdpSocket::bind((address, 0)).unwrap();
        assert_eq!(bound_interface(&socket, false), Some(index));
        bind_interface(&socket, index, false).unwrap();

        let anywhere = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
        assert_eq!(bound_interface(&anywhere, false), None);
        assert!(bind_interface(&anywhere, index, false).is_err());
    }
}
