//! The data plane: packets over DERP and UDP, WireGuard, and the overlay datagrams QUIC runs on.

use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

use crate::transport::link::changes;
use crate::transport::{Exit, Inbound, PORT, Port, Reply, Sink, binding_response, exits};

use super::derp::{self, DerpEvent, DerpHandle};
use super::ip_udp::{DecodedIpPacket, decode_ip_packet, udp_packet_len, write_udp_packet};
use super::{TailnetNode, UDP_LANES};
use super::peer::{Flow, InboundPath, OutboundPath};
use super::probe::{GENEVE_PROTO_WG, decode_geneve, encode_geneve_header, source_probe_key, wrap_geneve};
use super::wireguard::{self, WgInputOutcome, initiation_sender_key, receiver_index_of_packet};

/// Probes refresh a direct path this often, and a peer relay path this often, while traffic flows over them.
const DIRECT_REFRESH: Duration = Duration::from_secs(25);
const RELAY_REFRESH: Duration = Duration::from_secs(10);
const UDP_REBIND_COOLDOWN: Duration = Duration::from_secs(2);
const UDP_REBIND_BACKOFF_MAX: Duration = Duration::from_secs(15);
/// A tunnel taking or giving back the default route changes no LAN address, so the ways out are looked at this often.
const ROUTE_POLL: Duration = Duration::from_secs(10);

impl TailnetNode {
    pub(super) fn derp_client(&self, region_id: u16, preferred: bool) -> Option<DerpHandle> {
        let mut st = self.lock_overlay();
        let target = if region_id != 0 { region_id } else { st.preferred_derp };
        if target == 0 {
            return None;
        }
        if let Some(existing) = st.derp_clients.get(&target) {
            if !existing.is_closed() {
                if preferred {
                    existing.set_preferred(true);
                }
                return Some(existing.clone());
            }
            st.derp_clients.remove(&target);
        }
        let region = st.derp_map.regions.get(&target)?.clone();
        let is_pref = preferred || st.preferred_derp == target;
        let handle = derp::spawn_region(region, self.node_key.clone(), is_pref, self.derp_ev_tx.clone());
        st.derp_clients.insert(target, handle.clone());
        Some(handle)
    }

    pub(super) fn send_via_derp(&self, region_id: u16, dst_key: [u8; 32], data: Bytes) {
        if let Some(handle) = self.derp_client(region_id, false) {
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

    /// Puts `sock` on our lane `lane` of a family after iOS NECP (`ENOTCONN`), interface invalidation, or a change of
    /// the lane's way out, ending every peer's flows from the socket before it. The netcheck loop then takes the LAN
    /// endpoints of the new socket and measures the DERP regions again, which refreshes the STUN mapping, so direct
    /// Disco paths self-heal without spinning.
    fn replace_udp(&self, v6: bool, lane: usize, sock: Option<Arc<UdpSocket>>) {
        self.set_udp_socket(v6, lane, sock);
        for slot in self.lock_overlay().peers.values_mut() {
            slot.forget_lane(v6, lane);
        }
        self.netcheck_notify.notify_one();
    }

    /// Receives on our socket `lane` of a family, replacing it when it fails or its way out changes.
    pub(super) async fn run_udp_lane(self: Arc<Self>, v6: bool, lane: usize) {
        let mut closed = self.closed.subscribe();
        let mut udp = UdpLane::new(v6, lane, self.udp_socket(v6, lane));
        let mut buf = vec![0u8; 65_536];
        let mut changes = changes();
        let mut route_poll = tokio::time::interval_at(tokio::time::Instant::now() + ROUTE_POLL, ROUTE_POLL);
        loop {
            tokio::select! {
                _ = closed.changed() => if *closed.borrow() { return },
                res = recv_optional(&udp.sock, &mut buf), if udp.sock.is_some() => {
                    match res {
                        Ok((len, src)) => {
                            udp.note_ok();
                            self.handle_inbound_raw(&buf[..len], Some(Flow { lane, addr: src }), None);
                        }
                        Err(err) => udp.handle_err(&self, err).await,
                    }
                }
                () = sleep_optional(udp.rebind_at), if udp.rebind_at.is_some() => udp.rebind(&self, lane_exit(v6, lane)).await,
                _ = changes.changed() => udp.rescope(&self, lane_exit(v6, lane)).await,
                _ = route_poll.tick() => udp.rescope(&self, lane_exit(v6, lane)).await,
            }
        }
    }

    pub(super) async fn run_dataplane_loop(self: Arc<Self>, mut derp_ev_rx: mpsc::Receiver<DerpEvent>) {
        let mut closed = self.closed.subscribe();
        loop {
            tokio::select! {
                _ = closed.changed() => if *closed.borrow() { return },
                Some(ev) = derp_ev_rx.recv() => {
                    match ev {
                        DerpEvent::Packet { region_id, src_key, data } => {
                            self.handle_inbound_raw(&data, None, Some((region_id, src_key)));
                        }
                        DerpEvent::Disconnected { region_id } => {
                            let reconnect_home = {
                                let mut st = self.lock_overlay();
                                if st.derp_clients.get(&region_id).is_some_and(DerpHandle::is_closed) {
                                    st.derp_clients.remove(&region_id);
                                }
                                st.preferred_derp == region_id && !st.derp_clients.contains_key(&region_id)
                            };
                            if reconnect_home {
                                let node = Arc::clone(&self);
                                tokio::spawn(async move {
                                    tokio::time::sleep(Duration::from_secs(2)).await;
                                    let _ = node.derp_client(region_id, true);
                                });
                            }
                        }
                    }
                }
            }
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

async fn sleep_optional(until: Option<tokio::time::Instant>) {
    match until {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

/// One socket's receive state with cooldown-guarded rebinding so iOS NECP `ENOTCONN` invalidations drop the dead file
/// descriptor immediately and never spin the Tokio worker thread.
pub(super) struct UdpLane {
    v6: bool,
    index: usize,
    pub(super) sock: Option<Arc<UdpSocket>>,
    /// The way out `sock` was bound for.
    exit: Option<Exit>,
    backoff: Duration,
    last_bind: Option<Instant>,
    pub(super) rebind_at: Option<tokio::time::Instant>,
}

impl UdpLane {
    pub(super) fn new(v6: bool, index: usize, sock: Option<Arc<UdpSocket>>) -> Self {
        Self {
            v6,
            index,
            exit: sock.as_ref().and_then(|_| lane_exit(v6, index)),
            sock,
            backoff: Duration::from_secs(1),
            last_bind: None,
            rebind_at: None,
        }
    }

    pub(super) fn note_ok(&mut self) {
        self.backoff = Duration::from_secs(1);
    }

    pub(super) async fn handle_err(&mut self, node: &TailnetNode, err: io::Error) {
        let family = if self.v6 { 6 } else { 4 };
        log::warn!("Tailnet UDPv{family} socket {} recv failed ({err}); replacing it", self.index);
        self.sock = None;
        node.set_udp_socket(self.v6, self.index, None);
        if self.last_bind.is_some_and(|t| t.elapsed() < UDP_REBIND_COOLDOWN) {
            return self.schedule_backoff();
        }
        self.rebind(node, lane_exit(self.v6, self.index)).await;
    }

    /// Binds afresh when `exit`, the way out the lane is to have now, is another than the socket was bound for: a
    /// tunnel took or gave back the default route, or a link came, went or got another address.
    pub(super) async fn rescope(&mut self, node: &TailnetNode, exit: Option<Exit>) {
        if exit != self.exit {
            self.rebind(node, exit).await;
        }
    }

    /// Puts a fresh socket by `exit` on the lane, or none for no way out. The backoff stays until a datagram arrives
    /// (`note_ok`), so a socket that binds but fails at once keeps backing off.
    pub(super) async fn rebind(&mut self, node: &TailnetNode, exit: Option<Exit>) {
        self.rebind_at = None;
        self.sock = match &exit {
            Some(exit) => bind_udp(self.v6, exit).await,
            None => None,
        };
        if self.sock.is_some() {
            self.last_bind = Some(Instant::now());
        } else if exit.is_some() {
            self.schedule_backoff();
        }
        self.exit = exit;
        node.replace_udp(self.v6, self.index, self.sock.clone());
    }

    fn schedule_backoff(&mut self) {
        self.rebind_at = Some(tokio::time::Instant::now() + self.backoff);
        self.backoff = (self.backoff * 2).min(UDP_REBIND_BACKOFF_MAX);
    }
}

/// Where a datagram a peer sent through the overlay goes: a host's port, or a client's way to that peer.
enum Delivery {
    Host(Arc<Port>, Arc<dyn Reply>, Inbound),
    Client(Sink, Bytes),
}
