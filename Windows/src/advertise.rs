//! How a phone about to pair finds this PC: `_pinnace._tcp` over DNS-SD, only while the pairing window is open
//! (section 10). A phone that paired connects by the addresses it saved. Its TXT record carries `key`, a hint of which
//! PC is which and never a reason to trust it, and `host`, the PC's local name.

use std::collections::HashMap;
use std::sync::Arc;

use mdns_sd::{ServiceDaemon, ServiceInfo};

use crate::trust::Trust;

const SERVICE: &str = "_pinnace._tcp.local.";

/// The computer's name as a DNS label: letters, digits and hyphens.
pub fn local_name(computer_name: &str) -> String {
    let label: String = computer_name
        .chars()
        .map(|character| if character.is_ascii_alphanumeric() { character.to_ascii_lowercase() } else { '-' })
        .collect();
    let label = label.trim_matches('-');
    format!("{}.local", if label.is_empty() { "pinnace-pc" } else { label })
}

/// Advertises the PC whenever the pairing window opens, and stops when it closes, until the program ends.
pub async fn run(trust: Arc<Trust>, key: String, computer_name: String, port: u16) {
    let daemon = match ServiceDaemon::new() {
        Ok(daemon) => daemon,
        Err(error) => {
            log::error!("Can't advertise on the local network: {error}");
            return;
        }
    };
    let host = local_name(&computer_name);
    let mut open = trust.subscribe_open();
    let mut registered: Option<String> = None;
    loop {
        let is_open = *open.borrow_and_update();
        match (is_open, &registered) {
            (true, None) => {
                let properties = HashMap::from([("key".to_owned(), key.clone()), ("host".to_owned(), host.clone())]);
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
        if open.changed().await.is_err() {
            break;
        }
    }
    if let Some(name) = registered {
        let _ = daemon.unregister(&name);
    }
    let _ = daemon.shutdown();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_become_dns_labels() {
        assert_eq!(local_name("DESKTOP-AB12CD"), "desktop-ab12cd.local");
        assert_eq!(local_name("Studio's PC"), "studio-s-pc.local");
        assert_eq!(local_name("书房"), "pinnace-pc.local");
    }
}
