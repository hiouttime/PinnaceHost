//! This device's network interfaces and their addresses, read the same way on every platform the hosts run on.

use std::net::IpAddr;

/// What a link runs over, what costs nothing to use first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Medium {
    Wired,
    Wifi,
    #[default]
    Unknown,
    /// A phone's own data, or the hotspot of one.
    Cellular,
}

/// One address of one interface.
#[derive(Clone, Debug)]
pub(crate) struct Interface {
    /// The system's name for the interface: `en0` on a Mac, the adapter's name for people (`Ethernet`, `Wi-Fi`) on
    /// Windows.
    pub name: String,
    /// The interface's index, for scoping a socket to it.
    pub index: Option<u32>,
    pub ip: IpAddr,
    /// The mask of the subnet an IPv4 address is in; only Android reads it.
    #[cfg(unix)]
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub netmask: Option<std::net::Ipv4Addr>,
    /// Turned on and carrying traffic.
    pub running: bool,
    pub medium: Medium,
    /// The bits per second the link runs at now, as it settled with its other end; 0 when the system doesn't tell.
    pub rate: u64,
}

impl Interface {
    /// What `rate` comes to for data: a Wi-Fi sends one way at a time, and waits between packets.
    pub(crate) fn speed(&self) -> u64 {
        if self.medium == Medium::Wifi { self.rate / 2 } else { self.rate }
    }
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
    let addresses: Vec<_> = addresses.collect();
    // Each interface is asked about once, however many addresses it has: the asking is what takes the time.
    let mut links = std::collections::HashMap::new();
    addresses
        .iter()
        .filter_map(|ifa| {
            let ip = ifa.address.as_ref().and_then(sockaddr_ip)?;
            let name = &ifa.interface_name;
            let (index, medium, rate) = *links.entry(name).or_insert_with(|| {
                #[cfg(any(target_os = "macos", target_os = "ios"))]
                let rate = addresses.iter().filter(|other| other.interface_name == *name).map(|other| other.baudrate);
                #[cfg(not(any(target_os = "macos", target_os = "ios")))]
                let rate = std::iter::empty::<u32>();
                (index_of(name), medium(name), rate.max().unwrap_or(0).into())
            });
            Some(Interface {
                index,
                ip,
                netmask: ifa.netmask.as_ref().and_then(sockaddr_ip).and_then(|mask| match mask {
                    IpAddr::V4(mask) => Some(mask),
                    IpAddr::V6(_) => None,
                }),
                running: ifa.flags.contains(InterfaceFlags::IFF_UP | InterfaceFlags::IFF_RUNNING),
                medium: if is_iphone_hotspot(ip) { Medium::Cellular } else { medium },
                rate,
                name: name.clone(),
            })
        })
        .collect()
}

/// What the interface called `name` runs over; a tunnel, on Apple's systems, over what the link below it does.
#[cfg(unix)]
fn medium(name: &str) -> Medium {
    // The IFRTYPE_FUNCTIONAL_* of <net/if.h>.
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    match nix::ifaddrs::functional_type(name) {
        Ok(2) => return Medium::Wired,
        Ok(3) => return Medium::Wifi,
        Ok(5) => return Medium::Cellular,
        _ => {}
    }
    // Android tells an app no more than the name.
    let starts = |prefixes: &[&str]| prefixes.iter().any(|prefix| name.trim_start_matches("v4-").starts_with(prefix));
    match () {
        () if starts(&["pdp_ip", "rmnet", "ccmni", "wwan"]) => Medium::Cellular,
        () if starts(&["wlan"]) => Medium::Wifi,
        () if starts(&["eth"]) => Medium::Wired,
        () => Medium::Unknown,
    }
}

/// Whether `ip` is one an iPhone gives those on its hotspot, always out of this subnet: over Wi-Fi or a cable, what is
/// sent there goes out by its cellular data.
fn is_iphone_hotspot(ip: IpAddr) -> bool {
    matches!(ip, IpAddr::V4(ip) if matches!(ip.octets(), [172, 20, 10, 0..16]))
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
    use ipconfig::IfType;
    let Ok(adapters) = if_addrs::get_if_addrs() else { return Vec::new() };
    let links = ipconfig::get_adapters().unwrap_or_default();
    adapters
        .into_iter()
        .filter(|adapter| !adapter.is_p2p())
        .map(|adapter| {
            let link = links.iter().find(|link| link.adapter_name() == adapter.adapter_name);
            Interface {
                index: adapter.index,
                ip: adapter.ip(),
                running: adapter.is_oper_up(),
                medium: match link.map(ipconfig::Adapter::if_type) {
                    _ if is_iphone_hotspot(adapter.ip()) => Medium::Cellular,
                    Some(IfType::EthernetCsmacd) => Medium::Wired,
                    Some(IfType::Ieee80211) => Medium::Wifi,
                    // A cellular modem's and a tunnel's are among those the crate has no name for.
                    _ => Medium::Unknown,
                },
                // An adapter that is down gives all ones.
                rate: link.map_or(0, |link| link.transmit_link_speed().min(link.receive_link_speed())).min(1 << 40),
                name: adapter.name,
            }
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
