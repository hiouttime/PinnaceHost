//! What the node knows of one peer: its WireGuard session and its direct, relay and DERP paths.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use crate::transport::{self, PathKind, RoundTrips, clearly_faster};

use super::control::PeerInfo;
use super::keys::PrivateKey;
use super::probe::RelayEndpoint;
use super::wireguard::WgPeerSession;
use super::{MAX_MAPPINGS, MAX_PEER_ENDPOINTS, PROBE_COOLDOWN};

/// A flow stays the direct path this long after we last heard over it, and is forgotten after.
const DIRECT_PATH_TTL: Duration = Duration::from_secs(40);
/// A ping unanswered this long is given up.
const PING_TIMEOUT: Duration = Duration::from_secs(5);
/// The direct path gives way once a ping over it is unanswered this long with nothing heard over it since: longer than
/// a slow round trip, and short enough that a peer back on new sockets is answered before it gives up.
const PONG_WAIT: Duration = Duration::from_millis(1500);

/// A UDP flow to a peer: from our socket `lane` of the address's family, to one of its addresses. A router with several
/// lines puts each flow on one of them, by its addresses and ports.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(super) struct Flow {
    pub(super) lane: usize,
    pub(super) addr: SocketAddr,
}

impl Flow {
    /// The flow to a peer relay, which is bound from our first socket.
    pub(super) fn to_relay(addr: SocketAddr) -> Self {
        Self { lane: 0, addr }
    }
}

impl fmt::Display for Flow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} from socket {}", self.addr, self.lane)
    }
}

/// A flow we heard the peer over, and its round trips.
struct FlowStat {
    flow: Flow,
    heard: Instant,
    rtts: RoundTrips,
}

impl FlowStat {
    fn is_live(&self) -> bool {
        self.heard.elapsed() < DIRECT_PATH_TTL
    }
}

#[derive(Clone, Copy)]
pub(super) struct ActiveRelay {
    pub(super) server_disco: [u8; 32],
    pub(super) addr: SocketAddr,
    pub(super) vni: u32,
    pub(super) lamport_id: u64,
    pub(super) steady_ttl: Duration,
    pub(super) last_seen: Instant,
}

pub(super) struct PendingRelayBind {
    pub(super) endpoint: RelayEndpoint,
    pub(super) generation: u32,
    pub(super) started_at: Instant,
    pub(super) bound_addr: Option<SocketAddr>,
}

impl PendingRelayBind {
    pub(super) fn is_fresh(&self) -> bool {
        self.started_at.elapsed() < Duration::from_nanos(self.endpoint.bind_lifetime_ns)
    }
}

#[derive(Clone, Copy)]
pub(super) enum OutboundPath {
    Direct(Flow),
    Relay { addr: SocketAddr, vni: u32 },
    Derp(u16),
}

#[derive(Clone, Copy)]
pub(super) enum InboundPath {
    DirectUdp(Flow),
    RelayUdp { addr: SocketAddr, vni: u32 },
    Derp { region_id: u16, src_key: [u8; 32] },
}

pub(super) struct PeerSlot {
    pub(super) info: PeerInfo,
    /// Our own LAN endpoints, which tell what is near (see `is_near`).
    pub(super) lan: Vec<SocketAddr>,
    /// The endpoints the peer's latest CallMeMaybe gave, as it sent them.
    pub(super) call_endpoints: Vec<SocketAddr>,
    pub(super) wg: WgPeerSession,
    /// The flows we heard the peer over lately.
    flows: Vec<FlowStat>,
    /// The flow direct traffic takes while it is heard over (see `active_direct`).
    best: Option<Flow>,
    /// Our pings not yet answered: their transaction, the flow each went over, and when.
    pings: Vec<([u8; 12], Flow, Instant)>,
    pub(super) best_relay: Option<ActiveRelay>,
    pub(super) pending_binds: Vec<PendingRelayBind>,
    pub(super) alloc_gen: u32,
    pub(super) last_relay_alloc: Option<Instant>,
    pub(super) last_probe: Option<Instant>,
    /// The time to the next probe round allowed, `PROBE_COOLDOWN` and up (see `PROBE_BACKOFF_MAX`).
    pub(super) probe_gap: Duration,
    cached_path: PathKind,
    pub(super) path_watchers: Vec<transport::PathUpdater>,
}

impl PeerSlot {
    pub(super) fn new(our_node_key: PrivateKey, info: PeerInfo, lan: Vec<SocketAddr>) -> Self {
        Self {
            wg: WgPeerSession::new(our_node_key, info.node_key),
            info,
            lan,
            call_endpoints: Vec::new(),
            flows: Vec::new(),
            best: None,
            pings: Vec::new(),
            best_relay: None,
            pending_binds: Vec::new(),
            alloc_gen: 0,
            last_relay_alloc: None,
            last_probe: None,
            probe_gap: PROBE_COOLDOWN,
            cached_path: PathKind::Relayed,
            path_watchers: Vec::new(),
        }
    }

    /// The direct path: the best flow, while it is heard over and answers our pings.
    pub(super) fn active_direct(&self) -> Option<Flow> {
        let best = self.best?;
        let stat = self.flows.iter().find(|s| s.flow == best && s.is_live())?;
        let unanswered = |(_, flow, at): &([u8; 12], Flow, Instant)| {
            *flow == best && *at > stat.heard && at.elapsed() >= PONG_WAIT
        };
        (!self.pings.iter().any(unanswered)).then_some(best)
    }

    /// A probe round's pings, each with a new transaction: from every socket of an address's family to each address
    /// the peer is pinged at (see `ping_targets`), and over each flow heard lately. `lanes` is how many sockets each
    /// family has, IPv4 then IPv6.
    pub(super) fn ping_round(&mut self, lanes: [usize; 2]) -> Vec<(Flow, [u8; 12])> {
        let heard = self.flows.iter().filter(|s| s.is_live()).map(|s| s.flow);
        let mut flows: Vec<Flow> = self
            .ping_targets()
            .into_iter()
            .flat_map(|addr| (0..lanes[usize::from(addr.is_ipv6())]).map(move |lane| Flow { lane, addr }))
            .chain(heard)
            .collect();
        flows.sort();
        flows.dedup();
        let now = Instant::now();
        self.pings.retain(|(_, _, at)| now - *at < PING_TIMEOUT);
        self.ping(flows, now)
    }

    /// Notes a ping over each of `flows`, sent at `now`, giving each its transaction.
    fn ping(&mut self, flows: Vec<Flow>, now: Instant) -> Vec<(Flow, [u8; 12])> {
        let pings: Vec<(Flow, [u8; 12])> = flows.into_iter().map(|flow| (flow, rand::random())).collect();
        self.pings.extend(pings.iter().map(|&(flow, tx_id)| (tx_id, flow, now)));
        pings
    }

    /// The peer's pong to our ping `tx_id` came over `arrival`, which is heard over. The flow pinged is timed, and
    /// takes the direct path when there is none or it is clearly faster than the one there (see `clearly_faster`). As
    /// all of a round's pings leave together, the first pong back is the fastest flow's. A flow over the LAN needs only
    /// not be clearly slower to take it from one through the router's public address, which may answer first.
    pub(super) fn ponged(&mut self, tx_id: [u8; 12], arrival: Flow) {
        let now = Instant::now();
        self.heard(arrival, now);
        let Some(idx) = self.pings.iter().position(|(id, ..)| *id == tx_id) else { return };
        let (_, flow, at) = self.pings.swap_remove(idx);
        let new = self.heard(flow, now).rtts.time(now - at);
        let take = self.active_direct().is_none_or(|current| {
            let nearer = self.is_near(flow) && !self.is_near(current);
            let faster = |old| if nearer { !clearly_faster(old, new) } else { clearly_faster(new, old) };
            current != flow && self.rtt(current).is_none_or(faster)
        });
        if take {
            self.set_best(flow);
        }
        self.sync_path();
    }

    /// The peer pinged us over `flow`: gives the pings to send in return. A ping shows only the way in. Under a VPN
    /// that takes all we send, the LAN still reaches us and our answers never get back, so a flow becomes a path by our
    /// own ping's pong. A flow new to us may also mean the peer left the direct path's, so that one is pinged too. A
    /// flow with a ping on its way gets no other.
    pub(super) fn pinged_over(&mut self, flow: Flow) -> Vec<(Flow, [u8; 12])> {
        if self.flows.iter().any(|s| s.flow == flow && s.is_live()) {
            return Vec::new();
        }
        let now = Instant::now();
        self.pings.retain(|(_, _, at)| now - *at < PING_TIMEOUT);
        let mut flows = vec![flow];
        flows.extend(self.active_direct());
        flows.retain(|flow| !self.pings.iter().any(|(_, pinged, _)| pinged == flow));
        self.ping(flows, now)
    }

    /// The peer's WireGuard data came over `flow`, which it sends over once a ping of its own was answered there. The
    /// flow takes the direct path when there is none, or from another flow when no flow to its address has been timed
    /// lately: the peer roamed there. True then, so a probe round times it.
    pub(super) fn heard_over(&mut self, flow: Flow) -> bool {
        self.heard(flow, Instant::now());
        let roamed = !self.flows.iter().any(|s| s.flow.addr == flow.addr && s.rtts.rtt().is_some());
        let take = self.best != Some(flow) && (roamed || self.active_direct().is_none());
        if take {
            self.set_best(flow);
        }
        self.sync_path();
        take && roamed
    }

    /// Our socket `lane` of a family was replaced, ending the flows from it. When the direct path was one, the fastest
    /// flow left heard over takes it.
    pub(super) fn forget_lane(&mut self, v6: bool, lane: usize) {
        let gone = |flow: &Flow| flow.lane == lane && flow.addr.is_ipv6() == v6;
        self.flows.retain(|s| !gone(&s.flow));
        self.pings.retain(|(_, flow, _)| !gone(flow));
        if self.best.as_ref().is_some_and(gone) {
            self.best = self
                .flows
                .iter()
                .filter(|s| s.is_live())
                .filter_map(|s| Some((s.rtts.rtt()?, s.flow)))
                .min()
                .map(|(_, flow)| flow);
        }
        self.sync_path();
    }

    /// Marks `flow` heard over at `now`, forgetting the flows not heard over for `DIRECT_PATH_TTL`: one heard again
    /// after starts its round trips afresh, as the line under it may have changed.
    fn heard(&mut self, flow: Flow, now: Instant) -> &mut FlowStat {
        self.flows.retain(|s| now - s.heard < DIRECT_PATH_TTL);
        let idx = self.flows.iter().position(|s| s.flow == flow).unwrap_or_else(|| {
            self.flows.push(FlowStat { flow, heard: now, rtts: RoundTrips::default() });
            self.flows.len() - 1
        });
        let stat = &mut self.flows[idx];
        stat.heard = now;
        stat
    }

    fn rtt(&self, flow: Flow) -> Option<Duration> {
        self.flows.iter().find(|s| s.flow == flow)?.rtts.rtt()
    }

    /// Makes `flow` the best, logging the flow it replaces; the caller syncs the path.
    fn set_best(&mut self, flow: Flow) {
        if let Some(old) = self.active_direct() {
            let ms = |flow| self.rtt(flow).map_or_else(|| "untimed".to_owned(), |rtt| format!("{rtt:?}"));
            let name = &self.info.name;
            log::info!("Tailnet peer {name}: direct over {flow} ({}) instead of {old} ({})", ms(flow), ms(old));
        }
        self.best = Some(flow);
    }

    pub(super) fn active_relay(&self) -> Option<ActiveRelay> {
        self.best_relay.filter(|r| r.last_seen.elapsed() < r.steady_ttl)
    }

    /// Where a probe pings the peer: its latest CallMeMaybe's endpoints, then the control server's, at most
    /// `MAX_PEER_ENDPOINTS`. Each list is replaced as it is updated, so an endpoint both have dropped is no longer
    /// pinged.
    fn ping_targets(&self) -> Vec<SocketAddr> {
        let control = self.info.endpoints.iter().copied().filter(|ep| !self.call_endpoints.contains(ep));
        self.call_endpoints.iter().copied().chain(control).take(MAX_PEER_ENDPOINTS).collect()
    }

    /// Keeps `watcher` at what the Tailnet carries the peer over, and gives what that is now.
    pub(super) fn watch_path(&mut self, watcher: transport::PathUpdater) -> PathKind {
        self.sync_path();
        self.path_watchers.push(watcher);
        self.path_watchers.retain(|watcher| watcher.set(self.cached_path));
        self.cached_path
    }

    fn current_path_kind(&self) -> PathKind {
        match self.active_direct() {
            Some(flow) if self.is_near(flow) => PathKind::Lan,
            Some(_) => PathKind::Punched,
            None if self.active_relay().is_some() => PathKind::PeerRelay,
            None => PathKind::Relayed,
        }
    }

    /// Where the peer answers on our LAN, by the fastest flow there. IPv4 only, as this is to be saved and a device's
    /// IPv6 addresses change by the day.
    pub(super) fn lan_ip(&self) -> Option<Ipv4Addr> {
        let live = self.flows.iter().filter(|s| s.is_live());
        let near = live.filter_map(|s| match s.flow.addr.ip() {
            IpAddr::V4(ip) if ip.is_private() => Some((s.rtts.rtt()?, ip)),
            _ => None,
        });
        near.min().map(|(_, ip)| ip)
    }

    /// Whether `flow` stays on the LAN: to a private address, or to an IPv6 one under a prefix of ours.
    fn is_near(&self, flow: Flow) -> bool {
        let prefix = |ip| match ip {
            IpAddr::V4(_) => None,
            IpAddr::V6(v6) => Some(v6.to_bits() >> 64),
        };
        let ip = flow.addr.ip();
        is_private_lan_ip(ip)
            || prefix(ip).is_some_and(|theirs| self.lan.iter().any(|ours| prefix(ours.ip()) == Some(theirs)))
    }

    fn sync_path(&mut self) {
        let next = self.current_path_kind();
        if next != self.cached_path {
            let at = self
                .active_direct()
                .map(|flow| flow.to_string())
                .or_else(|| self.active_relay().map(|relay| relay.addr.to_string()));
            log::info!(
                "Tailnet peer {}: {:?} → {next:?}{}",
                self.info.name,
                self.cached_path,
                at.map_or_else(String::new, |at| format!(" at {at}"))
            );
            self.cached_path = next;
            self.probe_gap = PROBE_COOLDOWN;
            self.path_watchers.retain(|w| w.set(next));
        }
    }

    pub(super) fn outbound_path(&mut self, derp_override: Option<u16>) -> OutboundPath {
        self.sync_path();
        if let Some(flow) = self.active_direct() {
            OutboundPath::Direct(flow)
        } else if let Some(relay) = self.active_relay() {
            OutboundPath::Relay { addr: relay.addr, vni: relay.vni }
        } else {
            OutboundPath::Derp(derp_override.unwrap_or(self.info.home_derp))
        }
    }

    pub(super) fn activate_relay(&mut self, addr: SocketAddr, vni: u32) {
        let now = Instant::now();
        if let Some(cur) = self.best_relay.as_mut()
            && cur.vni == vni
        {
            cur.addr = addr;
            cur.last_seen = now;
            self.sync_path();
            return;
        }
        self.pending_binds.retain(PendingRelayBind::is_fresh);
        let Some(idx) = self.pending_binds.iter().position(|b| b.endpoint.vni == vni) else {
            return;
        };
        let b = &self.pending_binds[idx];
        let candidate = ActiveRelay {
            server_disco: b.endpoint.server_disco,
            addr,
            vni,
            lamport_id: b.endpoint.lamport_id,
            steady_ttl: Duration::from_nanos(b.endpoint.steady_lifetime_ns),
            last_seen: now,
        };
        let replace = match self.active_relay() {
            None => true,
            Some(cur) if cur.server_disco == candidate.server_disco => candidate.lamport_id >= cur.lamport_id,
            Some(_) => true,
        };
        if replace {
            self.best_relay = Some(candidate);
        }
        self.pending_binds.swap_remove(idx);
        self.sync_path();
    }
}

/// Makes `addr` the newest of `list`, our public mappings, keeping at most `MAX_MAPPINGS`: the oldest goes first. True
/// when `addr` is a new mapping rather than one seen again. A private address is no mapping: a peer on our LAN saw us
/// there, where our LAN endpoints already reach us, and kept it would push those out of what a peer pings.
pub(super) fn remember_mapping(list: &mut Vec<SocketAddr>, addr: SocketAddr) -> bool {
    if is_private_lan_ip(addr.ip()) {
        return false;
    }
    let new = !list.contains(&addr);
    list.retain(|ep| *ep != addr);
    list.insert(0, addr);
    list.truncate(MAX_MAPPINGS);
    new
}

fn is_private_lan_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => (v6.segments()[0] & 0xfe00) == 0xfc00 || (v6.segments()[0] & 0xffc0) == 0xfe80,
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};

    use super::*;

    #[test]
    fn remembered_mappings_stay_bounded_and_newest_first() {
        let mapping = |port: u16| SocketAddr::new(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 7)), port);
        let mut list = Vec::new();
        let last = 40_000 + MAX_MAPPINGS as u16 + 3;
        for port in 40_000..=last {
            assert!(remember_mapping(&mut list, mapping(port)));
            assert!(!remember_mapping(&mut list, mapping(port)));
        }
        assert_eq!(list.len(), MAX_MAPPINGS);
        assert_eq!(list[0], mapping(last));
        let oldest = list[MAX_MAPPINGS - 1];
        assert!(!remember_mapping(&mut list, oldest));
        assert!(remember_mapping(&mut list, mapping(50_000)));
        assert_eq!(list[0], mapping(50_000));
        assert!(list.contains(&oldest) && !list.contains(&mapping(40_005)), "{list:?}");
        assert!(!remember_mapping(&mut list, SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 9)), 41_641)));
        assert_eq!(list[0], mapping(50_000));
    }

    fn ep(port: u16) -> SocketAddr {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 2)), port)
    }

    fn slot(endpoints: Vec<SocketAddr>) -> PeerSlot {
        let info = PeerInfo {
            id: 1,
            user_id: 1,
            cap: 0,
            name: String::new(),
            hostname: String::new(),
            os: String::new(),
            node_key: [1; 32],
            disco_key: [2; 32],
            ipv4: None,
            ipv6: None,
            endpoints,
            home_derp: 0,
            online: None,
        };
        PeerSlot::new(PrivateKey::generate(), info, Vec::new())
    }

    /// Answers our latest ping over `flow` as if it took `ms`.
    fn pong(slot: &mut PeerSlot, flow: Flow, ms: u64) {
        let ping = slot.pings.iter_mut().rev().find(|(_, pinged, _)| *pinged == flow).unwrap();
        ping.2 = Instant::now() - Duration::from_millis(ms);
        let tx_id = ping.0;
        slot.ponged(tx_id, flow);
    }

    #[test]
    fn a_peers_pings_follow_its_latest_call_then_the_control_servers_list() {
        let mut slot = slot(vec![ep(1), ep(2)]);
        slot.call_endpoints = vec![ep(3), ep(1)];
        assert_eq!(slot.ping_targets(), vec![ep(3), ep(1), ep(2)]);
        // Both lists have dropped `ep(1)` since: it is no longer pinged.
        slot.info.endpoints = vec![ep(2)];
        slot.call_endpoints = vec![ep(3)];
        assert_eq!(slot.ping_targets(), vec![ep(3), ep(2)]);
    }

    #[test]
    fn a_probe_round_pings_each_address_from_every_socket_of_its_family_and_each_flow_heard() {
        let v6 = SocketAddr::new(IpAddr::V6("2001:db8::2".parse().unwrap()), 41641);
        let mut slot = slot(vec![ep(1), v6]);
        slot.heard_over(Flow { lane: 1, addr: ep(1) });
        slot.heard_over(Flow { lane: 0, addr: ep(9) });
        let mut flows: Vec<Flow> = slot.ping_round([3, 1]).into_iter().map(|(flow, _)| flow).collect();
        flows.sort();
        let want = [(0, ep(1)), (0, ep(9)), (0, v6), (1, ep(1)), (2, ep(1))];
        assert_eq!(flows, want.map(|(lane, addr)| Flow { lane, addr }));
        assert_eq!(slot.pings.len(), 5);
    }

    #[test]
    fn the_fastest_flow_takes_the_direct_path_and_one_barely_faster_does_not() {
        let mut slot = slot(vec![ep(1)]);
        let lane = |lane: usize| Flow { lane, addr: ep(1) };
        slot.ping_round([3, 0]);
        pong(&mut slot, lane(1), 274);
        assert_eq!(slot.active_direct(), Some(lane(1)));
        assert_eq!(slot.current_path_kind(), PathKind::Punched);
        pong(&mut slot, lane(0), 25);
        assert_eq!(slot.active_direct(), Some(lane(0)));
        pong(&mut slot, lane(2), 22);
        assert_eq!(slot.active_direct(), Some(lane(0)), "3 ms faster is within the margin");
        // The flow carrying the path is timed by its shortest trip: one slow pong doesn't hand the path away.
        slot.ping_round([3, 0]);
        pong(&mut slot, lane(0), 200);
        assert_eq!(slot.active_direct(), Some(lane(0)));
        assert_eq!(slot.rtt(lane(0)).map(|rtt| rtt.as_millis() / 10), Some(2));
    }

    #[test]
    fn a_flow_over_the_lan_takes_the_path_from_a_public_address_unless_it_is_clearly_slower() {
        let near = Flow { lane: 0, addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 9)), 41_641) };
        let public = Flow { lane: 0, addr: ep(1) };
        let mut slot = slot(vec![ep(1), near.addr]);
        slot.ping_round([1, 0]);
        pong(&mut slot, public, 5);
        assert_eq!(slot.current_path_kind(), PathKind::Punched);
        pong(&mut slot, near, 6);
        assert_eq!(slot.active_direct(), Some(near));
        assert_eq!(slot.current_path_kind(), PathKind::Lan);
        // The public one doesn't take it back for being barely faster, only for being clearly so, and then keeps it.
        slot.ping_round([1, 0]);
        pong(&mut slot, public, 4);
        assert_eq!(slot.active_direct(), Some(near));
        let mut slot = self::slot(vec![ep(1), near.addr]);
        slot.ping_round([1, 0]);
        pong(&mut slot, near, 300);
        pong(&mut slot, public, 40);
        assert_eq!(slot.active_direct(), Some(public));
        slot.ping_round([1, 0]);
        pong(&mut slot, near, 300);
        assert_eq!(slot.active_direct(), Some(public));
    }

    #[test]
    fn the_lan_address_is_the_ipv4_one_that_answers_whichever_flow_is_taken() {
        let near = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 9)), 41_641);
        let mut slot = slot(vec![ep(1), near]);
        slot.ping_round([1, 0]);
        pong(&mut slot, Flow { lane: 0, addr: ep(1) }, 5);
        assert_eq!(slot.lan_ip(), None);
        pong(&mut slot, Flow { lane: 0, addr: near }, 300);
        assert_eq!(slot.active_direct(), Some(Flow { lane: 0, addr: ep(1) }));
        assert_eq!(slot.lan_ip(), Some(Ipv4Addr::new(192, 168, 1, 9)));
    }

    #[test]
    fn a_public_ipv6_address_under_our_prefix_is_on_the_lan() {
        let v6 = |ip: &str| SocketAddr::new(IpAddr::V6(ip.parse().unwrap()), 41_641);
        let (beside, elsewhere) = (v6("2001:db8:0:1::2"), v6("2001:db8:0:2::2"));
        let mut slot = slot(vec![beside, elsewhere]);
        slot.lan = vec![v6("2001:db8:0:1::9")];
        slot.ping_round([0, 1]);
        pong(&mut slot, Flow { lane: 0, addr: elsewhere }, 5);
        assert_eq!(slot.current_path_kind(), PathKind::Punched);
        pong(&mut slot, Flow { lane: 0, addr: beside }, 5);
        assert_eq!(slot.current_path_kind(), PathKind::Lan);
    }

    #[test]
    fn data_from_an_untimed_address_takes_the_path_and_asks_for_a_round() {
        let mut slot = slot(vec![ep(1)]);
        let timed = Flow { lane: 0, addr: ep(1) };
        slot.ping_round([2, 0]);
        pong(&mut slot, timed, 25);
        // A ping from a new address, or data over another socket to a timed one, leaves the path be.
        slot.pinged_over(Flow { lane: 0, addr: ep(9) });
        assert!(!slot.heard_over(Flow { lane: 1, addr: ep(1) }));
        assert_eq!(slot.active_direct(), Some(timed));
        let roamed = Flow { lane: 1, addr: ep(9) };
        assert!(slot.heard_over(roamed));
        assert_eq!(slot.active_direct(), Some(roamed));
        assert!(!slot.heard_over(roamed), "already there");
    }

    #[test]
    fn a_flow_the_peer_only_pings_over_is_pinged_back_and_becomes_the_path_by_its_pong() {
        let mut slot = slot(Vec::new());
        let lan = Flow { lane: 0, addr: ep(1) };
        assert_eq!(slot.pinged_over(lan).into_iter().map(|(flow, _)| flow).collect::<Vec<_>>(), vec![lan]);
        assert!(slot.pinged_over(lan).is_empty(), "one ping back is on its way");
        assert_eq!(slot.active_direct(), None, "nothing shows our answers get out over it");
        pong(&mut slot, lan, 20);
        assert_eq!(slot.active_direct(), Some(lan));
        assert!(slot.pinged_over(lan).is_empty(), "known both ways");
    }

    #[test]
    fn a_peer_back_on_a_new_socket_takes_the_path_from_the_one_that_no_longer_answers() {
        let mut slot = slot(vec![ep(1)]);
        let (old, new) = (Flow { lane: 0, addr: ep(1) }, Flow { lane: 0, addr: ep(2) });
        slot.ping_round([1, 0]);
        pong(&mut slot, old, 20);
        slot.flows[0].heard -= Duration::from_secs(10);
        assert_eq!(slot.pinged_over(new).into_iter().map(|(flow, _)| flow).collect::<Vec<_>>(), vec![new, old]);
        pong(&mut slot, new, 20);
        assert_eq!(slot.active_direct(), Some(old), "its ping may still be answered");
        slot.pings[0].2 -= PONG_WAIT;
        assert_eq!(slot.active_direct(), None);
        assert!(!slot.heard_over(new), "timed already");
        assert_eq!(slot.active_direct(), Some(new));
        // Heard again after its ping, the old flow would have kept the path.
        slot.best = Some(old);
        slot.heard(old, Instant::now());
        assert_eq!(slot.active_direct(), Some(old));
    }

    #[test]
    fn replacing_a_socket_hands_the_path_to_the_fastest_flow_left() {
        let mut slot = slot(vec![ep(1)]);
        let lane = |lane: usize| Flow { lane, addr: ep(1) };
        slot.ping_round([3, 0]);
        pong(&mut slot, lane(0), 25);
        pong(&mut slot, lane(1), 274);
        pong(&mut slot, lane(2), 30);
        slot.forget_lane(true, 0);
        assert_eq!(slot.active_direct(), Some(lane(0)), "another family's socket");
        slot.forget_lane(false, 0);
        assert_eq!(slot.active_direct(), Some(lane(2)));
        assert!(slot.pings.is_empty());
        slot.forget_lane(false, 2);
        slot.forget_lane(false, 1);
        assert_eq!(slot.active_direct(), None);
        assert_eq!(slot.cached_path, PathKind::Relayed);
    }
}
