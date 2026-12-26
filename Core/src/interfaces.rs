//! This device's network interfaces and their addresses, read the same way on every platform the hosts run on.

use std::net::IpAddr;

/// One address of one interface.
#[derive(Clone, Debug)]
pub(crate) struct Interface {
    /// The system's name for the interface: `en0` on a Mac, the adapter's name for people (`Ethernet`, `Wi-Fi`) on
    /// Windows.
    pub name: String,
    /// The interface's index, for scoping a socket to it; only Windows and Android read it from here, the others ask by
    /// name.
    #[cfg_attr(not(any(windows, target_os = "android")), allow(dead_code))]
    pub index: Option<u32>,
    pub ip: IpAddr,
    /// The mask of the subnet an IPv4 address is in; only Android reads it.
    #[cfg(unix)]
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub netmask: Option<std::net::Ipv4Addr>,
    /// Turned on and carrying traffic.
    pub running: bool,
}

/// Interfaces that carry a tunnel, an overlay (Tailscale has its own way), a virtual machine's network, a Thunderbolt
/// bridge or an Apple peer-to-peer link (`awdl`, `llw`, `anpi`): none carries general LAN or WAN hole-punch traffic, and
/// a `utun` proxy's userspace NAT isolates inbound punches. These are Unix names, matched as prefixes.
pub(crate) const VIRTUAL_INTERFACES: &[&str] = &[
    "utun", "tun", "tap", "tailscale", "wg", "ipsec", "ppp", "gif", "stf", "bridge", "vmenet", "awdl", "llw", "anpi",
];

/// The same kinds of interface as Windows names its adapters, matched anywhere in the lowercased name: Hyper-V's and
/// WSL's `vEthernet (…)`, the hypervisors' host-only networks, VPN clients' adapters and Bluetooth tethering.
#[cfg(any(windows, test))]
const VIRTUAL_ADAPTERS: &[&str] = &[
    "vethernet",
    "hyper-v",
    "vmware",
    "virtualbox",
    "tailscale",
    "wireguard",
    "zerotier",
    "openvpn",
    "tap-windows",
    "wintun",
    "loopback",
    "bluetooth",
    "npcap",
];

/// Whether `name` is a tunnel's, an overlay's or a virtual machine's interface rather than a physical network's.
pub(crate) fn is_virtual(name: &str) -> bool {
    if VIRTUAL_INTERFACES.iter().any(|prefix| name.starts_with(prefix)) {
        return true;
    }
    #[cfg(windows)]
    if is_virtual_adapter(name) {
        return true;
    }
    false
}

#[cfg(any(windows, test))]
fn is_virtual_adapter(name: &str) -> bool {
    let name = name.to_lowercase();
    VIRTUAL_ADAPTERS.iter().any(|kind| name.contains(kind))
}

/// Every address of every interface.
#[cfg(unix)]
pub(crate) fn all() -> Vec<Interface> {
    use nix::net::if_::InterfaceFlags;
    let Ok(addresses) = nix::ifaddrs::getifaddrs() else { return Vec::new() };
    addresses
        .filter_map(|ifa| {
            let ip = ifa.address.as_ref().and_then(sockaddr_ip)?;
            Some(Interface {
                index: nix::net::if_::if_nametoindex(ifa.interface_name.as_str()).ok(),
                ip,
                netmask: ifa.netmask.as_ref().and_then(sockaddr_ip).and_then(|mask| match mask {
                    IpAddr::V4(mask) => Some(mask),
                    IpAddr::V6(_) => None,
                }),
                running: ifa.flags.contains(InterfaceFlags::IFF_UP | InterfaceFlags::IFF_RUNNING),
                name: ifa.interface_name,
            })
        })
        .collect()
}

#[cfg(unix)]
fn sockaddr_ip(address: &nix::sys::socket::SockaddrStorage) -> Option<IpAddr> {
    address
        .as_sockaddr_in()
        .map(|v4| IpAddr::V4(std::net::Ipv4Addr::from(v4.ip())))
        .or_else(|| address.as_sockaddr_in6().map(|v6| IpAddr::V6(v6.ip())))
}

/// Every address of every adapter. Windows reports only whether an adapter carries traffic, so an adapter that is up
/// is taken as running too. A point-to-point adapter, which is how a VPN's shows, counts as virtual: it is left out.
#[cfg(windows)]
pub(crate) fn all() -> Vec<Interface> {
    let Ok(adapters) = if_addrs::get_if_addrs() else { return Vec::new() };
    adapters
        .into_iter()
        .filter(|adapter| !adapter.is_p2p())
        .map(|adapter| Interface {
            index: adapter.index,
            ip: adapter.ip(),
            running: adapter.is_oper_up(),
            name: adapter.name,
        })
        .collect()
}

/// The index of the interface called `name`.
pub(crate) fn index_of(name: &str) -> Option<u32> {
    #[cfg(unix)]
    return nix::net::if_::if_nametoindex(name).ok();
    #[cfg(windows)]
    return all().into_iter().find(|interface| interface.name == name).and_then(|interface| interface.index);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_adapters_of_virtual_machines_and_vpns_are_virtual() {
        for name in ["vEthernet (WSL)", "VMware Network Adapter VMnet8", "Tailscale", "OpenVPN TAP-Windows6"] {
            assert!(is_virtual_adapter(name), "{name} should be virtual");
        }
        for name in ["Ethernet", "Wi-Fi", "Ethernet 2", "以太网", "WLAN"] {
            assert!(!is_virtual_adapter(name), "{name} should be physical");
        }
    }

    #[test]
    fn every_listed_address_has_its_interface_name() {
        assert!(all().iter().all(|interface| !interface.name.is_empty()));
    }
}
