//! How phones find this PC. One about to pair, by `_pinnace._tcp` over DNS-SD, only while the pairing window is open
//! (section 10): its TXT record carries `key`, a hint of which PC is which and never a reason to trust it, and
//! `addresses`, the PC's local name and then its addresses on its networks, less those the person keeps from phones. One
//! that paired, by the addresses it saved.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use mdns_sd::{ServiceDaemon, ServiceInfo};
use pinnace_host_common::Trust;
use tokio::sync::Notify;

const SERVICE: &str = "_pinnace._tcp.local.";

/// Tells `run` that the person changed which addresses phones are given.
static CHOSEN: Notify = Notify::const_new();

/// The computer's name as a DNS label: letters, digits and hyphens.
pub fn local_name(computer_name: &str) -> String {
    let label: String = computer_name
        .chars()
        .map(|character| if character.is_ascii_alphanumeric() { character.to_ascii_lowercase() } else { '-' })
        .collect();
    let label = label.trim_matches('-');
    format!("{}.local", if label.is_empty() { "pinnace-pc" } else { label })
}

/// Advertises the PC whenever the pairing window opens, anew when the person changes which addresses phones are given,
/// and stops when it closes, until the program ends.
pub async fn run(trust: Arc<Trust>, key: String, computer_name: String, port: u16) {
    let daemon = match ServiceDaemon::new() {
        Ok(daemon) => daemon,
        Err(error) => {
            log::error!("Can't advertise on the local network: {error}");
            return;
        }
    };
    let host = local_name(&computer_name);
    let mut window = trust.subscribe_window();
    let mut registered: Option<String> = None;
    let mut chosen = false;
    loop {
        let is_open = window.borrow_and_update().is_some();
        match (is_open, &registered) {
            // Registering it again replaces what it said before. A new code alone changes nothing of it.
            (true, name) if chosen || name.is_none() => {
                let addresses = [vec![host.clone()], published_addresses()].concat().join(",");
                let properties = HashMap::from([("key".to_owned(), key.clone()), ("addresses".to_owned(), addresses)]);
                let info = ServiceInfo::new(SERVICE, &computer_name, &format!("{host}."), "", port, Some(properties))
                    .map(ServiceInfo::enable_addr_auto);
                match info.and_then(|info| {
                    let name = info.get_fullname().to_owned();
                    daemon.register(info).map(|()| name)
                }) {
                    Ok(name) => {
                        log::info!("Advertising {name} for pairing");
                        registered = Some(name);
                    }
                    Err(error) => log::error!("Can't advertise for pairing: {error}"),
                }
            }
            (false, Some(name)) => {
                let _ = daemon.unregister(name);
                registered = None;
            }
            _ => {}
        }
        chosen = tokio::select! {
            changed = window.changed() => if changed.is_err() { break } else { false },
            () = CHOSEN.notified() => true,
        };
    }
    if let Some(name) = registered {
        let _ = daemon.unregister(&name);
    }
    let _ = daemon.shutdown();
}

/// This PC's IPv4 addresses on its networks, as a phone types them: not a virtual machine's, a VPN's or a TUN proxy's,
/// which no phone on the network reaches.
pub fn addresses() -> Vec<String> {
    let mut found: Vec<String> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|interface| !interface.is_loopback() && !interface.is_p2p())
        .filter_map(|interface| match interface.ip() {
            std::net::IpAddr::V4(ip) if reachable_from_the_network(&interface.name, ip) => Some(ip.to_string()),
            _ => None,
        })
        .collect();
    found.sort();
    found.dedup();
    found
}

/// The addresses phones are given, over DNS-SD and through Cloudflare: those the person didn't uncheck in the panel.
pub fn published_addresses() -> Vec<String> {
    let hidden = hidden();
    addresses().into_iter().filter(|ip| !hidden.contains(ip)).collect()
}

fn hidden_file() -> PathBuf {
    crate::system::data_dir().join("hidden-addresses.txt")
}

/// The addresses the person keeps from phones.
pub fn hidden() -> Vec<String> {
    std::fs::read_to_string(hidden_file())
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Keeps `ip` from phones, or gives it them again; the addresses kept from them now.
pub fn set_hidden(ip: &str, hide: bool) -> Vec<String> {
    let mut hidden = hidden();
    hidden.retain(|kept| kept != ip);
    if hide {
        hidden.push(ip.to_owned());
    }
    if let Err(error) = std::fs::write(hidden_file(), hidden.join("\n")) {
        log::warn!("Couldn't keep which addresses phones are given: {error}");
    }
    CHOSEN.notify_one();
    hidden
}

/// The kinds of adapter Core leaves out of its physical links (`interfaces.rs`), matched anywhere in the lowercased
/// name: Hyper-V's and WSL's `vEthernet (…)`, the hypervisors' host-only networks, VPN clients' and TUN proxies'.
const VIRTUAL_ADAPTERS: &[&str] = &[
    "vethernet", "hyper-v", "vmware", "virtualbox", "tailscale", "wireguard", "zerotier", "openvpn", "tap-windows",
    "wintun", "loopback", "bluetooth", "npcap", "mihomo", "clash",
];

fn reachable_from_the_network(adapter: &str, ip: std::net::Ipv4Addr) -> bool {
    let adapter = adapter.to_lowercase();
    // 198.18.0.0/15 is what Clash and Mihomo hand out as Fake-IPs and give their TUN adapter.
    let fake = matches!(ip.octets(), [198, 18 | 19, ..]);
    !ip.is_link_local() && !fake && !VIRTUAL_ADAPTERS.iter().any(|kind| adapter.contains(kind))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_addresses_a_phone_on_the_network_reaches_are_shown() {
        let ip = |text: &str| text.parse::<std::net::Ipv4Addr>().unwrap();
        for (adapter, address) in [("以太网 2", "192.168.31.10"), ("Ethernet", "10.0.0.8"), ("WLAN", "172.20.10.3")] {
            assert!(reachable_from_the_network(adapter, ip(address)), "{adapter} {address}");
        }
        for (adapter, address) in [
            ("vEthernet (Default Switch)", "172.22.208.1"),
            ("VMware Network Adapter VMnet8", "192.168.110.1"),
            ("Mihomo", "198.18.0.1"),
            ("以太网", "169.254.255.177"),
            ("Some TUN", "198.19.0.1"),
        ] {
            assert!(!reachable_from_the_network(adapter, ip(address)), "{adapter} {address}");
        }
    }

    #[test]
    fn names_become_dns_labels() {
        assert_eq!(local_name("DESKTOP-AB12CD"), "desktop-ab12cd.local");
        assert_eq!(local_name("Studio's PC"), "studio-s-pc.local");
        assert_eq!(local_name("书房"), "pinnace-pc.local");
    }
}
