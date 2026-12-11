//! Tailscale active path discovery (`Ping` / `Pong` / `Call` + Peer Relay `0x04..0x09` & RFC 8926 Geneve framing).

use std::net::{IpAddr, Ipv6Addr, SocketAddr};

#[cfg(unix)]
use nix::net::if_::InterfaceFlags;
use rand::RngCore;

use super::Error;
use super::keys::{PrivateKey, nacl_box_open, nacl_box_seal};

pub const PROBE_MAGIC: [u8; 6] = [0x54, 0x53, 0xf0, 0x9f, 0x92, 0xac];
const HEADER_LEN: usize = 6 + 32 + 24;

pub const GENEVE_HEADER_LEN: usize = 8;
pub const GENEVE_PROTO_DISCO: u16 = 0x7a11;
pub const GENEVE_PROTO_WG: u16 = 0x7a12;

const TYPE_PING: u8 = 0x01;
const TYPE_PONG: u8 = 0x02;
const TYPE_CALL: u8 = 0x03;
const TYPE_BIND_RELAY: u8 = 0x04;
const TYPE_BIND_RELAY_CHALLENGE: u8 = 0x05;
const TYPE_BIND_RELAY_ANSWER: u8 = 0x06;
const TYPE_CALL_VIA: u8 = 0x07;
const TYPE_ALLOC_RELAY_REQ: u8 = 0x08;
const TYPE_ALLOC_RELAY_RESP: u8 = 0x09;
const VERSION_0: u8 = 0x00;

const BIND_COMMON_LEN: usize = 4 + 4 + 32 + 32;
const RELAY_EP_FIXED_LEN: usize = 32 + 64 + 8 + 4 + 8 + 8;
const ALLOC_REQ_LEN: usize = 64 + 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GenevePacket<'a> {
    pub control: bool,
    pub protocol: u16,
    pub vni: u32,
    pub payload: &'a [u8],
}

pub const fn encode_geneve_header(control: bool, protocol: u16, vni: u32) -> [u8; GENEVE_HEADER_LEN] {
    [
        0x00,
        if control { 0x80 } else { 0x00 },
        (protocol >> 8) as u8,
        protocol as u8,
        ((vni >> 16) & 0xff) as u8,
        ((vni >> 8) & 0xff) as u8,
        (vni & 0xff) as u8,
        0x00,
    ]
}

pub fn wrap_geneve(control: bool, protocol: u16, vni: u32, inner: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(GENEVE_HEADER_LEN + inner.len());
    out.extend_from_slice(&encode_geneve_header(control, protocol, vni));
    out.extend_from_slice(inner);
    out
}

/// Classifies and strips a fixed 8-byte Geneve header carrying Tailscale Disco (`0x7A11`) or WireGuard (`0x7A12`).
pub fn decode_geneve(pkt: &[u8]) -> Option<GenevePacket<'_>> {
    if pkt.len() < GENEVE_HEADER_LEN || pkt[0] != 0 {
        return None;
    }
    let protocol = u16::from_be_bytes([pkt[2], pkt[3]]);
    if protocol != GENEVE_PROTO_DISCO && protocol != GENEVE_PROTO_WG {
        return None;
    }
    let vni = (u32::from(pkt[4]) << 16) | (u32::from(pkt[5]) << 8) | u32::from(pkt[6]);
    if vni == 0 {
        return None;
    }
    Some(GenevePacket {
        control: (pkt[1] & 0x80) != 0,
        protocol,
        vni,
        payload: &pkt[GENEVE_HEADER_LEN..],
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayBindCommon {
    pub vni: u32,
    pub generation: u32,
    pub remote_key: [u8; 32],
    pub challenge: [u8; 32],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayEndpoint {
    pub server_disco: [u8; 32],
    pub client_disco: [[u8; 32]; 2],
    pub lamport_id: u64,
    pub vni: u32,
    pub bind_lifetime_ns: u64,
    pub steady_lifetime_ns: u64,
    pub addr_ports: Vec<SocketAddr>,
}

impl RelayEndpoint {
    pub fn peer_disco_for(&self, our_disco: &[u8; 32]) -> Option<[u8; 32]> {
        if &self.client_disco[0] == our_disco {
            Some(self.client_disco[1])
        } else if &self.client_disco[1] == our_disco {
            Some(self.client_disco[0])
        } else {
            None
        }
    }

    pub fn has_clients(&self, a: &[u8; 32], b: &[u8; 32]) -> bool {
        (&self.client_disco[0] == a && &self.client_disco[1] == b)
            || (&self.client_disco[0] == b && &self.client_disco[1] == a)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeMessage {
    Ping { tx_id: [u8; 12], node_key: [u8; 32] },
    Pong { tx_id: [u8; 12], src: SocketAddr },
    Call { endpoints: Vec<SocketAddr> },
    BindRelay(RelayBindCommon),
    BindRelayChallenge(RelayBindCommon),
    BindRelayAnswer(RelayBindCommon),
    CallVia(RelayEndpoint),
    AllocRelayReq { client_disco: [[u8; 32]; 2], generation: u32 },
    AllocRelayResp { generation: u32, endpoint: RelayEndpoint },
}

pub fn source_probe_key(pkt: &[u8]) -> Option<[u8; 32]> {
    if pkt.len() < HEADER_LEN + 16 || pkt[0..6] != PROBE_MAGIC {
        return None;
    }
    pkt[6..38].try_into().ok()
}

pub fn seal(our_key: &PrivateKey, peer_pub: &[u8; 32], msg: &ProbeMessage) -> Result<Vec<u8>, Error> {
    let inner = encode_inner(msg);
    let mut nonce = [0u8; 24];
    rand::rng().fill_bytes(&mut nonce);
    let boxed = nacl_box_seal(our_key, peer_pub, &nonce, &inner)?;

    let mut out = Vec::with_capacity(HEADER_LEN + boxed.len());
    out.extend_from_slice(&PROBE_MAGIC);
    out.extend_from_slice(&our_key.public_bytes());
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&boxed);
    Ok(out)
}

pub fn open(our_key: &PrivateKey, peer_pub: &[u8; 32], pkt: &[u8]) -> Result<ProbeMessage, Error> {
    if pkt.len() < HEADER_LEN + 16 || pkt[0..6] != PROBE_MAGIC {
        return Err(Error::Protocol("not a probe packet".into()));
    }
    let nonce: [u8; 24] = pkt[38..62].try_into().expect("24-byte nonce");
    let plain = nacl_box_open(our_key, peer_pub, &nonce, &pkt[62..])?;
    decode_inner(&plain)
}

fn encode_inner(msg: &ProbeMessage) -> Vec<u8> {
    let msg_type = match msg {
        ProbeMessage::Ping { .. } => TYPE_PING,
        ProbeMessage::Pong { .. } => TYPE_PONG,
        ProbeMessage::Call { .. } => TYPE_CALL,
        ProbeMessage::BindRelay(_) => TYPE_BIND_RELAY,
        ProbeMessage::BindRelayChallenge(_) => TYPE_BIND_RELAY_CHALLENGE,
        ProbeMessage::BindRelayAnswer(_) => TYPE_BIND_RELAY_ANSWER,
        ProbeMessage::CallVia(_) => TYPE_CALL_VIA,
        ProbeMessage::AllocRelayReq { .. } => TYPE_ALLOC_RELAY_REQ,
        ProbeMessage::AllocRelayResp { .. } => TYPE_ALLOC_RELAY_RESP,
    };
    let mut out = vec![msg_type, VERSION_0];
    match msg {
        ProbeMessage::Ping { tx_id, node_key } => {
            out.extend_from_slice(tx_id);
            if node_key != &[0u8; 32] {
                out.extend_from_slice(node_key);
            }
        }
        ProbeMessage::Pong { tx_id, src } => {
            out.extend_from_slice(tx_id);
            put_addr_port(&mut out, *src);
        }
        ProbeMessage::Call { endpoints } => endpoints.iter().for_each(|addr| put_addr_port(&mut out, *addr)),
        ProbeMessage::BindRelay(c) | ProbeMessage::BindRelayChallenge(c) | ProbeMessage::BindRelayAnswer(c) => {
            out.extend_from_slice(&c.vni.to_be_bytes());
            out.extend_from_slice(&c.generation.to_be_bytes());
            out.extend_from_slice(&c.remote_key);
            out.extend_from_slice(&c.challenge);
        }
        ProbeMessage::CallVia(ep) => put_relay_endpoint(&mut out, ep),
        ProbeMessage::AllocRelayReq { client_disco, generation } => {
            out.extend_from_slice(&client_disco[0]);
            out.extend_from_slice(&client_disco[1]);
            out.extend_from_slice(&generation.to_be_bytes());
        }
        ProbeMessage::AllocRelayResp { generation, endpoint } => {
            out.extend_from_slice(&generation.to_be_bytes());
            put_relay_endpoint(&mut out, endpoint);
        }
    }
    out
}

fn decode_inner(plain: &[u8]) -> Result<ProbeMessage, Error> {
    let [msg_type, ver, body @ ..] = plain else {
        return Err(Error::Protocol("short probe payload".into()));
    };
    let short = |what: &str| Err(Error::Protocol(format!("short {what}")));
    match *msg_type {
        TYPE_PING => {
            if body.len() < 12 {
                return short("probe Ping");
            }
            let node_key = if body.len() >= 44 { take(&body[12..]) } else { [0u8; 32] };
            Ok(ProbeMessage::Ping { tx_id: take(body), node_key })
        }
        TYPE_PONG => {
            if body.len() < 30 {
                return short("probe Pong");
            }
            Ok(ProbeMessage::Pong { tx_id: take(body), src: get_addr_port(&body[12..]) })
        }
        TYPE_CALL if *ver == VERSION_0 && body.len().is_multiple_of(18) => {
            Ok(ProbeMessage::Call { endpoints: body.as_chunks::<18>().0.iter().map(|chunk| get_addr_port(chunk)).collect() })
        }
        TYPE_CALL => Ok(ProbeMessage::Call { endpoints: Vec::new() }),
        TYPE_BIND_RELAY | TYPE_BIND_RELAY_CHALLENGE | TYPE_BIND_RELAY_ANSWER => {
            if *ver != VERSION_0 || body.len() < BIND_COMMON_LEN {
                return short("or unsupported relay bind message");
            }
            let common = RelayBindCommon {
                vni: u32::from_be_bytes(take(body)),
                generation: u32::from_be_bytes(take(&body[4..])),
                remote_key: take(&body[8..]),
                challenge: take(&body[40..]),
            };
            Ok(match *msg_type {
                TYPE_BIND_RELAY => ProbeMessage::BindRelay(common),
                TYPE_BIND_RELAY_CHALLENGE => ProbeMessage::BindRelayChallenge(common),
                _ => ProbeMessage::BindRelayAnswer(common),
            })
        }
        TYPE_CALL_VIA => get_relay_endpoint(*ver, body).map(ProbeMessage::CallVia),
        TYPE_ALLOC_RELAY_REQ => {
            if *ver != VERSION_0 || body.len() < ALLOC_REQ_LEN {
                return short("relay alloc request");
            }
            Ok(ProbeMessage::AllocRelayReq {
                client_disco: [take(body), take(&body[32..])],
                generation: u32::from_be_bytes(take(&body[64..])),
            })
        }
        TYPE_ALLOC_RELAY_RESP => {
            if *ver != VERSION_0 || body.len() < 4 + RELAY_EP_FIXED_LEN {
                return short("relay alloc response");
            }
            let endpoint = get_relay_endpoint(*ver, &body[4..])?;
            Ok(ProbeMessage::AllocRelayResp { generation: u32::from_be_bytes(take(body)), endpoint })
        }
        other => Err(Error::Protocol(format!("unsupported probe message type 0x{other:02x}"))),
    }
}

fn put_relay_endpoint(out: &mut Vec<u8>, ep: &RelayEndpoint) {
    out.extend_from_slice(&ep.server_disco);
    out.extend_from_slice(&ep.client_disco[0]);
    out.extend_from_slice(&ep.client_disco[1]);
    out.extend_from_slice(&ep.lamport_id.to_be_bytes());
    out.extend_from_slice(&ep.vni.to_be_bytes());
    out.extend_from_slice(&ep.bind_lifetime_ns.to_be_bytes());
    out.extend_from_slice(&ep.steady_lifetime_ns.to_be_bytes());
    ep.addr_ports.iter().for_each(|addr| put_addr_port(out, *addr));
}

fn get_relay_endpoint(ver: u8, body: &[u8]) -> Result<RelayEndpoint, Error> {
    if ver != VERSION_0 || body.len() < RELAY_EP_FIXED_LEN {
        return Err(Error::Protocol("short or unsupported relay endpoint".into()));
    }
    Ok(RelayEndpoint {
        server_disco: take(body),
        client_disco: [take(&body[32..]), take(&body[64..])],
        lamport_id: u64::from_be_bytes(take(&body[96..])),
        vni: u32::from_be_bytes(take(&body[104..])),
        bind_lifetime_ns: u64::from_be_bytes(take(&body[108..])),
        steady_lifetime_ns: u64::from_be_bytes(take(&body[116..])),
        addr_ports: body[RELAY_EP_FIXED_LEN..].as_chunks::<18>().0.iter().map(|chunk| get_addr_port(chunk)).collect(),
    })
}

/// An address as 16 bytes of IPv6, IPv4 mapped, then the port.
fn put_addr_port(out: &mut Vec<u8>, addr: SocketAddr) {
    let ip16 = match addr.ip() {
        IpAddr::V4(v4) => v4.to_ipv6_mapped().octets(),
        IpAddr::V6(v6) => v6.octets(),
    };
    out.extend_from_slice(&ip16);
    out.extend_from_slice(&addr.port().to_be_bytes());
}

fn get_addr_port(bytes: &[u8]) -> SocketAddr {
    SocketAddr::new(Ipv6Addr::from(take::<16>(bytes)).to_canonical(), u16::from_be_bytes(take(&bytes[16..])))
}

/// The first `N` bytes of `bytes`, whose length the caller has checked.
fn take<const N: usize>(bytes: &[u8]) -> [u8; N] {
    bytes[..N].try_into().expect("a length checked before")
}

/// This device's addresses on its physical networks, each at the port of its family's socket. They are read off the
/// interfaces, not asked of the routes: a VPN's or a virtual machine's network can own the route, and then the OS picks
/// that network's address as the source. As Tailscale's own nodes do, every physical address is offered.
#[cfg(unix)]
pub fn local_lan_endpoints(v4_port: Option<u16>, v6_port: Option<u16>) -> Vec<SocketAddr> {
    let Ok(interfaces) = nix::ifaddrs::getifaddrs() else { return Vec::new() };
    let addresses = interfaces
        .filter(|ifa| ifa.flags.contains(InterfaceFlags::IFF_UP | InterfaceFlags::IFF_RUNNING))
        .filter_map(|ifa| {
            let address = ifa.address?;
            let ip = address
                .as_sockaddr_in()
                .map(|v4| IpAddr::V4(std::net::Ipv4Addr::from(v4.ip())))
                .or_else(|| address.as_sockaddr_in6().map(|v6| IpAddr::V6(v6.ip())))?;
            Some((ifa.interface_name, ip))
        });
    lan_endpoints_of(addresses, v4_port, v6_port)
}

/// This device's addresses on its physical networks, each at the port of its family's socket (see the Unix one).
/// Windows names an adapter for people ("Ethernet", "Tailscale"), so the names are compared in lowercase, and a
/// point-to-point adapter, which is how a VPN's shows, is left out.
#[cfg(windows)]
pub fn local_lan_endpoints(v4_port: Option<u16>, v6_port: Option<u16>) -> Vec<SocketAddr> {
    let Ok(interfaces) = if_addrs::get_if_addrs() else { return Vec::new() };
    let addresses = interfaces
        .into_iter()
        .filter(|interface| interface.is_oper_up() && !interface.is_p2p)
        .map(|interface| (interface.name.to_lowercase(), interface.ip()));
    lan_endpoints_of(addresses, v4_port, v6_port)
}

/// Interfaces that carry a tunnel, a virtual machine's network or a Thunderbolt bridge rather than a LAN.
const VIRTUAL_INTERFACES: [&str; 11] =
    ["utun", "tun", "tap", "tailscale", "wg", "ipsec", "ppp", "gif", "stf", "bridge", "vmenet"];

/// The LAN endpoints among `addresses`, each at its family's port, sorted so one network always lists the same way.
fn lan_endpoints_of(
    addresses: impl IntoIterator<Item = (String, IpAddr)>,
    v4_port: Option<u16>,
    v6_port: Option<u16>,
) -> Vec<SocketAddr> {
    let mut endpoints: Vec<SocketAddr> = addresses
        .into_iter()
        .filter(|(name, ip)| !VIRTUAL_INTERFACES.iter().any(|prefix| name.starts_with(prefix)) && is_lan_address(*ip))
        .filter_map(|(_, ip)| (if ip.is_ipv4() { v4_port } else { v6_port }).map(|port| SocketAddr::new(ip, port)))
        .collect();
    endpoints.sort_unstable();
    endpoints
}

/// Not unspecified, loopback or link-local: an address another device on the same network can reach.
fn is_lan_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => !(v4.is_unspecified() || v4.is_loopback() || v4.is_link_local()),
        IpAddr::V6(v6) => !(v6.is_unspecified() || v6.is_loopback() || v6.is_unicast_link_local()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lan_endpoints_take_the_port_of_their_own_family() {
        let endpoints = local_lan_endpoints(Some(1111), Some(2222));
        assert!(endpoints.iter().all(|endpoint| endpoint.port() == if endpoint.is_ipv4() { 1111 } else { 2222 }));
        assert!(local_lan_endpoints(Some(1111), None).iter().all(SocketAddr::is_ipv4));
        assert!(local_lan_endpoints(None, None).is_empty());
    }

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
    fn lan_endpoints_are_the_physical_addresses_at_their_family_ports() {
        assert_eq!(
            lan_endpoints_of(interfaces_of_a_mac(), Some(1111), Some(2222)),
            ["192.168.31.103:1111", "192.168.31.254:1111", "[2408:8352:611:3fd1::ce2]:2222"]
                .map(|ep| ep.parse::<SocketAddr>().unwrap())
                .to_vec()
        );
    }

    #[test]
    fn lan_endpoints_are_only_for_the_families_bound() {
        let v4_only = lan_endpoints_of(interfaces_of_a_mac(), Some(1111), None);
        assert_eq!(v4_only.len(), 2);
        assert!(v4_only.iter().all(|ep| ep.is_ipv4() && ep.port() == 1111));
        assert!(lan_endpoints_of(interfaces_of_a_mac(), None, None).is_empty());
    }

    #[test]
    fn probe_messages_and_geneve_roundtrip() {
        let a = PrivateKey::generate();
        let b = PrivateKey::generate();
        let r = PrivateKey::generate();
        let node = PrivateKey::generate();

        let ping = ProbeMessage::Ping { tx_id: [9u8; 12], node_key: node.public_bytes() };
        let wire = seal(&a, &b.public_bytes(), &ping).unwrap();
        assert_eq!(source_probe_key(&wire), Some(a.public_bytes()));
        assert_eq!(open(&b, &a.public_bytes(), &wire).unwrap(), ping);
        assert!(decode_geneve(&wire).is_none());

        let wrapped = wrap_geneve(false, GENEVE_PROTO_DISCO, 0x026b, &wire);
        let gp = decode_geneve(&wrapped).unwrap();
        assert!(!gp.control);
        assert_eq!(gp.protocol, GENEVE_PROTO_DISCO);
        assert_eq!(gp.vni, 0x026b);
        assert_eq!(gp.payload, wire.as_slice());

        let src_v4 = SocketAddr::new(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 41641);
        let addr_v6 = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 51234);
        let ep = RelayEndpoint {
            server_disco: r.public_bytes(),
            client_disco: [a.public_bytes(), b.public_bytes()],
            lamport_id: 42,
            vni: 619,
            bind_lifetime_ns: 10_000_000_000,
            steady_lifetime_ns: 30_000_000_000,
            addr_ports: vec![src_v4, addr_v6],
        };
        assert_eq!(ep.peer_disco_for(&a.public_bytes()), Some(b.public_bytes()));
        assert!(ep.has_clients(&b.public_bytes(), &a.public_bytes()));

        for msg in [
            ProbeMessage::Call { endpoints: vec![src_v4, addr_v6] },
            ProbeMessage::AllocRelayReq {
                client_disco: [a.public_bytes(), b.public_bytes()],
                generation: 7,
            },
            ProbeMessage::AllocRelayResp { generation: 7, endpoint: ep.clone() },
            ProbeMessage::CallVia(ep),
            ProbeMessage::BindRelay(RelayBindCommon {
                vni: 619,
                generation: 99,
                remote_key: b.public_bytes(),
                challenge: [0u8; 32],
            }),
            ProbeMessage::BindRelayChallenge(RelayBindCommon {
                vni: 619,
                generation: 99,
                remote_key: b.public_bytes(),
                challenge: [0xabu8; 32],
            }),
            ProbeMessage::BindRelayAnswer(RelayBindCommon {
                vni: 619,
                generation: 99,
                remote_key: b.public_bytes(),
                challenge: [0xabu8; 32],
            }),
        ] {
            let sealed = seal(&a, &r.public_bytes(), &msg).unwrap();
            assert_eq!(open(&r, &a.public_bytes(), &sealed).unwrap(), msg);
        }
    }
}
