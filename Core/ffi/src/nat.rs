//! How this device's network treats the UDP that reaching it from afar punches with, found by the same gathering an
//! attempt starts with (section 11), for the hosts and the apps to show as a diagnosis.

use std::net::Ipv6Addr;

use pinnace_core::cloudflare::STUN_SERVERS;
use pinnace_core::transport::{self, IceServer, Mapping};

use crate::{PinnaceError, on_runtime};

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NatKind {
    /// The device has a public address of its own: there is no NAT to punch through.
    Open,
    /// Every STUN server saw the same mapping (endpoint-independent): punching works with almost any other side.
    Cone,
    /// Each server saw a different mapping (endpoint-dependent): punching works only when the other side is a cone.
    Symmetric,
    /// One server answered, too few to tell the mapping.
    Unknown,
    /// No server answered: UDP out is blocked, or there is no internet. Only relays get through.
    Blocked,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NatReport {
    pub kind: NatKind,
    /// The public IP the STUN servers saw; none when none answered.
    pub public_ip: Option<String>,
    /// Whether the device has a global IPv6 address, which reaches another such address with no NAT in the way.
    pub has_ipv6: bool,
}

/// Maps the NAT with the public STUN servers, in a few seconds at most.
#[uniffi::export]
pub async fn probe_nat() -> Result<NatReport, PinnaceError> {
    on_runtime(async {
        let servers: Vec<IceServer> = STUN_SERVERS
            .iter()
            .map(|url| IceServer { url: (*url).to_owned(), username: String::new(), credential: String::new() })
            .collect();
        let mut agent = transport::IceAgent::gather(&servers, false).await?;
        Ok(read(&agent.candidates().await, agent.mapping()))
    })
    .await
}

/// What the candidates gathered, in the core's lines (`candidate:<foundation> <component> udp <priority> <address>
/// <port> typ <type> …`), and the mapping say.
fn read(candidates: &[String], mapping: Mapping) -> NatReport {
    let fields: Vec<Vec<&str>> =
        candidates.iter().map(|line| line.split(' ').collect::<Vec<_>>()).filter(|fields| fields.len() > 7).collect();
    let hosts: Vec<&str> = fields.iter().filter(|fields| fields[7] == "host").map(|fields| fields[4]).collect();
    // 2000::/3, the global unicast range: not link-local, unique-local or loopback.
    let has_ipv6 =
        hosts.iter().any(|host| host.parse::<Ipv6Addr>().is_ok_and(|address| address.octets()[0] & 0xE0 == 0x20));
    let Some(reflexive) = fields.iter().find(|fields| fields[7] == "srflx") else {
        return NatReport { kind: NatKind::Blocked, public_ip: None, has_ipv6 };
    };
    let kind = match mapping {
        _ if hosts.contains(&reflexive[4]) => NatKind::Open,
        Mapping::Independent => NatKind::Cone,
        Mapping::Dependent => NatKind::Symmetric,
        Mapping::Unknown => NatKind::Unknown,
    };
    NatReport { kind, public_ip: Some(reflexive[4].to_owned()), has_ipv6 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(candidates: &[(&str, &str)]) -> Vec<String> {
        candidates
            .iter()
            .map(|(address, kind)| format!("candidate:1 1 udp 2130706431 {address} 50000 typ {kind}"))
            .collect()
    }

    #[test]
    fn the_candidates_tell_the_nat() {
        let behind = lines(&[("192.168.1.2", "host"), ("fe80::1", "host"), ("203.0.113.9", "srflx")]);
        assert_eq!(
            read(&behind, Mapping::Independent),
            NatReport { kind: NatKind::Cone, public_ip: Some("203.0.113.9".into()), has_ipv6: false }
        );
        assert_eq!(read(&behind, Mapping::Dependent).kind, NatKind::Symmetric);
        let public = lines(&[("203.0.113.9", "host"), ("2001:db8::1", "host"), ("203.0.113.9", "srflx")]);
        assert_eq!(
            read(&public, Mapping::Unknown),
            NatReport { kind: NatKind::Open, public_ip: Some("203.0.113.9".into()), has_ipv6: true }
        );
        assert_eq!(
            read(&lines(&[("192.168.1.2", "host")]), Mapping::Unknown),
            NatReport { kind: NatKind::Blocked, public_ip: None, has_ipv6: false }
        );
    }
}
