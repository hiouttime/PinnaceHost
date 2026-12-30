//! The data plane: packets over DERP and UDP, WireGuard, and the overlay datagrams QUIC runs on.

use std::io;
use std::mem::MaybeUninit;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use socket2::SockRef;
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::transport::link::changes;
use crate::transport::{Exit, Inbound, PORT, Port, Reply, Sink, binding_response, exits};

use super::derp::DerpPacket;
use super::ip_udp::{DecodedIpPacket, decode_ip_packet, udp_packet_len, write_udp_packet};
use super::{TailnetNode, UDP_LANES};
use super::peer::{Flow, InboundPath, OutboundPath};
use super::probe::{GENEVE_PROTO_WG, decode_geneve, encode_geneve_header, source_probe_key, wrap_geneve};
use super::wireguard::{self, WgInputOutcome, initiation_sender_key, receiver_index_of_packet};

/// Probes refresh a direct path this often, and a peer relay path this often, while traffic flows over them.
const DIRECT_REFRESH: Duration = Duration::from_secs(25);
const RELAY_REFRESH: Duration = Duration::from_secs(10);
/// A socket is bound again no sooner than this after the time before: at once when it worked for longer, and with a
/// pause when it fails as soon as it is bound.
const UDP_REBIND_GAP: Duration = Duration::from_secs(5);
/// A tunnel taking or giving back the default route changes no LAN address, so the ways out are looked at this often.
const ROUTE_POLL: Duration = Duration::from_secs(10);

impl TailnetNode {
    /// Sends by the DERP of `region_id`, or of our home when a peer's isn't known (0).
    pub(super) fn send_via_derp(&self, region_id: u16, dst_key: [u8; 32], data: Bytes) {
        let st = self.lock_overlay();
        let region = if region_id != 0 { region_id } else { *st.preferred_derp.borrow() };
        if let Some(handle) = st.derp_clients.get(&region) {
            let _ = handle.try_send_packet(dst_key, data);
        }
    }

    pub(super) fn send_udp_nowait(&self, flow: Flow, bytes: Bytes) {
        let Some(sock) = self.udp_socket(flow.addr.is_ipv6(), flow.lane) else { return };
        if let Err(err) = sock.try_send_to(&bytes, flow.addr)
            && err.kind() == io::ErrorKind::WouldBlock
        {
            tokio::spawn(async move {
                let _ = sock.send_to(&bytes, flow.addr).await;
            });
        }
    }

    pub(super) fn send_overlay_udp(&self, src: SocketAddr, dst: SocketAddr, payload: &[u8]) -> io::Result<()> {
        let ip_len = udp_packet_len(src, dst, payload.len())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "IP family mismatch or packet too large"))?;

        let (peer_nk, outbound, wg_pkts, refresh_probe) = {
            let mut st = self.lock_overlay();
            let Some(&nk) = st.by_ip.get(&dst.ip()) else {
                return Err(io::Error::new(io::ErrorKind::AddrNotAvailable, "unknown Tailnet peer IP"));
            };
            let Some(slot) = st.peers.get_mut(&nk) else {
                return Err(io::Error::new(io::ErrorKind::AddrNotAvailable, "missing Tailnet peer slot"));
            };
            let outbound = slot.outbound_path(None);
            let relay_hdr;
            let prefix: &[u8] = match outbound {
                OutboundPath::Relay { vni, .. } => {
                    relay_hdr = encode_geneve_header(false, GENEVE_PROTO_WG, vni);
                    &relay_hdr
                }
                OutboundPath::Direct(_) | OutboundPath::Derp(_) => &[],
            };
            let wg_pkts = slot
                .wg
                .encapsulate_with(prefix, ip_len, |buf| write_udp_packet(buf, src, dst, payload))
                .map_err(|e| io::Error::other(e.to_string()))?;
            let refresh = match outbound {
                OutboundPath::Direct(_) => slot.last_probe.is_none_or(|t| t.elapsed() >= DIRECT_REFRESH),
                OutboundPath::Relay { .. } => slot.last_probe.is_none_or(|t| t.elapsed() >= RELAY_REFRESH),
                // As `trigger_probe` would decide, without it locking the overlay again for every packet on DERP.
                OutboundPath::Derp(_) => slot.last_probe.is_none_or(|t| t.elapsed() >= slot.probe_gap),
            };
            (nk, outbound, wg_pkts, refresh)
        };

        for pkt in wg_pkts {
            match outbound {
                OutboundPath::Direct(flow) => self.send_udp_nowait(flow, pkt),
                OutboundPath::Relay { addr, .. } => self.send_udp_nowait(Flow::to_relay(addr), pkt),
                OutboundPath::Derp(home_derp) => self.send_via_derp(home_derp, peer_nk, pkt),
            }
        }
        if refresh_probe {
            self.trigger_probe(peer_nk, false);
        }
        Ok(())
    }

    /// Receives on our socket `lane` of a family, replacing it when it fails or its way out changes.
    pub(super) async fn run_udp_lane(self: Arc<Self>, v6: bool, lane: usize) {
        let mut udp = UdpLane::new(v6, lane, self.udp_socket(v6, lane));
        let mut buf = vec![0u8; 65_536];
        let mut changes = changes();
        let mut route_poll = tokio::time::interval_at(Instant::now() + ROUTE_POLL, ROUTE_POLL);
        loop {
            tokio::select! {
                received = recv_optional(&udp.sock, &mut buf) => match received {
                    Ok((len, addr)) => self.handle_inbound_raw(&buf[..len], Some(Flow { lane, addr }), None),
                    Err(err) => udp.failed(&self, &err),
                },
                () = tokio::time::sleep_until(udp.next_bind), if udp.sock.is_none() && udp.exit.is_some() => {
                    udp.rebind(&self, lane_exit(v6, lane)).await;
                }
                _ = changes.changed() => udp.rescope(&self, lane_exit(v6, lane)).await,
                _ = route_poll.tick() => udp.rescope(&self, lane_exit(v6, lane)).await,
            }
        }
    }

    pub(super) async fn run_dataplane_loop(self: Arc<Self>, mut derp_rx: mpsc::Receiver<DerpPacket>) {
        while let Some(packet) = derp_rx.recv().await {
            self.handle_inbound_raw(&packet.data, None, Some((packet.region_id, packet.src_key)));
        }
    }

    fn handle_inbound_raw(
        self: &Arc<Self>,
        pkt: &[u8],
        udp_src: Option<Flow>,
        derp_src: Option<(u16, [u8; 32])>,
    ) {
        if let Some(flow) = udp_src {
            if let Some((tx, mapped)) = binding_response(pkt) {
                self.stun_answered(tx, mapped);
                return;
            }
            if let Some(gp) = decode_geneve(pkt) {
                self.handle_inbound_geneve(gp, flow.addr);
                return;
            }
        }

        if let Some(sender_disco) = source_probe_key(pkt) {
            self.handle_inbound_probe(sender_disco, pkt, udp_src, derp_src);
            return;
        }

        let path = match (udp_src, derp_src) {
            (Some(flow), _) => InboundPath::DirectUdp(flow),
            (None, Some((region_id, src_key))) => InboundPath::Derp { region_id, src_key },
            (None, None) => return,
        };
        self.handle_inbound_wireguard(pkt, path);
    }

    pub(super) fn handle_inbound_wireguard(&self, pkt: &[u8], path: InboundPath) {
        let peer_nk = match path {
            InboundPath::Derp { src_key, .. } => Some(src_key),
            InboundPath::DirectUdp(_) | InboundPath::RelayUdp { .. } => {
                if let Some(local_idx) = receiver_index_of_packet(pkt) {
                    let st = self.lock_overlay();
                    st.peers
                        .iter()
                        .find(|(_, slot)| slot.wg.owns_local_index(local_idx))
                        .map(|(nk, _)| *nk)
                } else {
                    initiation_sender_key(&self.node_key, pkt)
                }
            }
        };
        let Some(nk) = peer_nk else { return };

        let (outcome, outbound, route_target, roamed) = {
            let mut st = self.lock_overlay();
            let Some(slot) = st.peers.get_mut(&nk) else { return };
            let Ok(outcome) = slot.wg.decapsulate(pkt) else { return };
            let (derp_override, roamed) = match path {
                InboundPath::DirectUdp(flow) => (None, slot.heard_over(flow)),
                InboundPath::RelayUdp { addr, vni } => {
                    slot.activate_relay(addr, vni);
                    (None, false)
                }
                InboundPath::Derp { region_id, .. } => (Some(region_id), false),
            };
            let outbound = slot.outbound_path(derp_override);

            let mut extra_replies = wireguard::WgOutbound::default();
            let mut delivery = None;
            if let WgInputOutcome::IpPacket { ref packet, .. } = outcome
                && !packet.is_empty()
            {
                match decode_ip_packet(packet) {
                    DecodedIpPacket::ReplyPacket(icmp_reply) => {
                        if let Ok(enc) = slot.wg.encapsulate(&icmp_reply) {
                            extra_replies = enc;
                        }
                    }
                    DecodedIpPacket::Udp { src, dst, payload } => {
                        let valid_src = match src.ip() {
                            IpAddr::V4(v4) => slot.info.ipv4 == Some(v4),
                            IpAddr::V6(v6) => slot.info.ipv6 == Some(v6),
                        };
                        // To port 5988 it is a client's, for the host's port; to a way's port, the host's answer.
                        if valid_src && dst.port() == PORT {
                            let host = st.host.as_ref().and_then(|(port, way)| Some((port.upgrade()?, Arc::clone(way))));
                            delivery = host.map(|(port, way)| Delivery::Host(port, way, Inbound { payload, from: src, to: None }));
                        } else if valid_src && src.port() == PORT {
                            let way = st.ways.get(&dst.port()).filter(|(peer, _)| *peer == src.ip());
                            delivery = way.map(|(_, sink)| Delivery::Client(sink.clone(), payload));
                        }
                    }
                    DecodedIpPacket::Ignored => {}
                }
            }
            let mut sends = match outcome {
                WgInputOutcome::IpPacket { to_send, .. } | WgInputOutcome::Control { to_send } => to_send,
            };
            sends.extend(extra_replies);
            (sends, outbound, delivery, roamed)
        };

        for wire_pkt in outcome {
            match outbound {
                OutboundPath::Direct(flow) => self.send_udp_nowait(flow, wire_pkt),
                OutboundPath::Relay { addr, vni } => {
                    let wrapped = Bytes::from(wrap_geneve(false, GENEVE_PROTO_WG, vni, &wire_pkt));
                    self.send_udp_nowait(Flow::to_relay(addr), wrapped);
                }
                OutboundPath::Derp(region) => self.send_via_derp(region, nk, wire_pkt),
            }
        }
        match route_target {
            Some(Delivery::Host(port, way, datagram)) => port.deliver_now(&way, datagram),
            Some(Delivery::Client(sink, datagram)) => sink.deliver_now(datagram),
            None => {}
        }
        if roamed {
            self.trigger_probe(nk, false);
        }
    }
}

/// The way out for our lane `lane` of a family: the first there is, and for the lanes after `UDP_LANES` each of the
/// others in turn, None while there is no other.
fn lane_exit(v6: bool, lane: usize) -> Option<Exit> {
    let mut exits = exits(v6);
    let Some(beside) = lane.checked_sub(UDP_LANES[usize::from(v6)]) else { return Some(exits.swap_remove(0)) };
    let others = &exits[1..];
    others.get(beside % others.len().max(1)).cloned()
}

/// The socket a lane starts with. One that can't be bound is tried again by the lane's receiver.
pub(super) async fn bind_lane(v6: bool, lane: usize) -> Option<Arc<UdpSocket>> {
    bind_udp(v6, &lane_exit(v6, lane)?).await
}

async fn bind_udp(v6: bool, exit: &Exit) -> Option<Arc<UdpSocket>> {
    let family = if v6 { 6 } else { 4 };
    match exit.udp(v6).await {
        Ok(sock) => {
            log::info!("Tailnet UDPv{family}: bound to {exit}");
            Some(Arc::new(sock))
        }
        Err(err) => {
            log::warn!("Tailnet UDPv{family}: no socket over {exit}: {err}");
            None
        }
    }
}

async fn recv_optional(sock: &Option<Arc<UdpSocket>>, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
    match sock {
        Some(s) => s.recv_from(buf).await,
        None => std::future::pending().await,
    }
}

/// A lane's socket, bound again when it fails or the lane's way out changes.
pub(super) struct UdpLane {
    v6: bool,
    index: usize,
    pub(super) sock: Option<Arc<UdpSocket>>,
    /// The way out `sock` was bound for, or is to be bound for again.
    exit: Option<Exit>,
    /// A socket that failed, or couldn't be bound, is replaced no sooner than this.
    pub(super) next_bind: Instant,
}

impl UdpLane {
    pub(super) fn new(v6: bool, index: usize, sock: Option<Arc<UdpSocket>>) -> Self {
        let exit = sock.as_ref().and_then(|_| lane_exit(v6, index));
        Self { v6, index, sock, exit, next_bind: Instant::now() }
    }

    /// Lets go of the socket at once, as receiving on one iOS ended (`ENOTCONN`) fails without end.
    pub(super) fn failed(&mut self, node: &TailnetNode, err: &io::Error) {
        let family = if self.v6 { 6 } else { 4 };
        log::warn!("Tailnet UDPv{family} socket {} recv failed ({err}); replacing it", self.index);
        self.sock = None;
        node.set_udp_socket(self.v6, self.index, None);
    }

    /// Binds afresh when `exit`, the way out the lane is to have now, is another than the socket was bound for: a
    /// tunnel took or gave back the default route, or a link came, went or got another address. Also when iOS ended the
    /// socket while the app was suspended, which receiving on it may tell only seconds after the app woke.
    pub(super) async fn rescope(&mut self, node: &TailnetNode, exit: Option<Exit>) {
        let ended = self.sock.as_ref().is_some_and(|sock| {
            let peeked = SockRef::from(&**sock).peek(&mut [MaybeUninit::uninit()]);
            peeked.is_err_and(|err| err.kind() == io::ErrorKind::NotConnected)
        });
        if ended || exit != self.exit {
            self.rebind(node, exit).await;
        }
    }

    /// Puts a fresh socket by `exit` on the lane, or none for no way out, ending every peer's flows from the socket
    /// before it. The netcheck loop then takes the LAN endpoints of the new socket and measures the DERP regions
    /// again, which refreshes the STUN mapping, so direct Disco paths self-heal.
    pub(super) async fn rebind(&mut self, node: &TailnetNode, exit: Option<Exit>) {
        self.next_bind = Instant::now() + UDP_REBIND_GAP;
        self.sock = match &exit {
            Some(exit) => bind_udp(self.v6, exit).await,
            None => None,
        };
        self.exit = exit;
        node.set_udp_socket(self.v6, self.index, self.sock.clone());
        for slot in node.lock_overlay().peers.values_mut() {
            slot.forget_lane(self.v6, self.index);
        }
        node.netcheck_notify.notify_one();
    }
}

/// Where a datagram a peer sent through the overlay goes: a host's port, or a client's way to that peer.
enum Delivery {
    Host(Arc<Port>, Arc<dyn Reply>, Inbound),
    Client(Sink, Bytes),
}
