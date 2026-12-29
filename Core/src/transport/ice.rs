//! Section 11: the pair ICE finds, as one more way between a client and a host. Physical interfaces are gathered here
//! and scoped to their own links, STUN maps the NAT straight over the physical uplink even when a local `utun` proxy
//! claims the default route or answers DNS with Fake-IPs, and webrtc-ice checks the pairs; the selected pair joins the
//! client's `Paths` and the host's `Port`, so the QUIC connections that run between them take it when it is the best
//! way there is, and leave it for a better one. An attempt that punches opens TCP connections beside it (see `tcp`).

use std::collections::HashSet;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use stun::agent::TransactionId;
use stun::message::{BINDING_REQUEST, Getter, Message, is_message};
use stun::xoraddr::XorMappedAddress;
use tokio::net::UdpSocket;
use tokio::sync::{Notify, mpsc};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::Instant;
use webrtc_ice::agent::Agent;
use webrtc_ice::agent::agent_config::AgentConfig;
use webrtc_ice::candidate::candidate_base::{CandidateBaseConfig, unmarshal_candidate};
use webrtc_ice::candidate::candidate_host::CandidateHostConfig;
use webrtc_ice::candidate::candidate_peer_reflexive::CandidatePeerReflexiveConfig;
use webrtc_ice::candidate::candidate_server_reflexive::CandidateServerReflexiveConfig;
use webrtc_ice::candidate::{Candidate, CandidateType};
use webrtc_ice::mdns::MulticastDnsMode;
use webrtc_ice::network_type::NetworkType;
use webrtc_ice::state::ConnectionState;
use webrtc_ice::url::Url;
use webrtc_util::Conn;

use super::exits::{Exit, exits};
use super::link::{bind_interface, is_fake_ip, is_public, is_usable_ip, mark_screen_sharing, physical_addresses};
use super::{Connection, Error, Inbound, PathKind, Paths, Port, Reply, Sink, Way, tcp, turn};
use crate::interfaces;

/// How long the client checks pairs once it has the answer, when both ends have relay candidates.
const ICE_TIMEOUT: Duration = Duration::from_secs(30);
/// Without relay pairs: all STUN checks and the 7 birthday-probe rounds (~7.8 s) fit, with room for a late pair.
const PUNCH_TIMEOUT: Duration = Duration::from_secs(12);
/// The host starts checking when it sends its answer, the client only once the answer reached it through a mailbox,
/// so the host waits this much longer than the client would before it gives up on the attempt.
const ANSWER_SLACK: Duration = Duration::from_secs(5);
/// A TURN server that UDP doesn't reach takes a TCP and a TLS handshake and two round trips more to allocate.
const GATHER_TIMEOUT: Duration = Duration::from_secs(3);
/// Binding requests to a STUN server that hasn't answered go out again at these offsets from the first.
const STUN_RESENDS: [Duration; 3] = [Duration::ZERO, Duration::from_millis(250), Duration::from_millis(600)];
/// Two answers classify the NAT at once; with one answer, wait at most `STUN_SETTLE` for a second, and with one way out
/// mapped, as long for the others.
const STUN_SETTLE: Duration = Duration::from_millis(400);
const STUN_DEADLINE: Duration = Duration::from_millis(1200);
/// Public resolvers queried over a way out itself when the system resolver hands back a Fake-IP (`198.18.0.0/15`), or
/// can't get out.
const DIRECT_DNS: [SocketAddr; 2] = [
    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(223, 5, 5, 5), 53)),
    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(1, 1, 1, 1), 53)),
];
const DNS_TIMEOUT: Duration = Duration::from_millis(800);
/// The record types asked for.
const DNS_A: u16 = 1;
const DNS_AAAA: u16 = 28;
/// Sockets mapped as server-reflexive candidates, each pairing as flows of its own. A router with several lines puts
/// each flow on one of them, so more flows find the fastest line more often, and the controlling side nominates the
/// pair answered soonest. The first is the one that probes a symmetric peer (see `probe_peer`).
const REFLEXIVE_SOCKETS: usize = 4;
/// The sockets sprayed toward a peer's server-reflexive candidate: one file descriptor each. Against M = 96 mapped
/// ports among N = 64512, a round of K = 448 random probes hits with 1 - e^(-MK/N), about 49%; four rounds about
/// 93%, and all seven rounds over 99%.
const SPRAY_SOCKETS: usize = 96;
/// Probes from a server-reflexive candidate: rounds of distinct random ports, `PROBE_BATCH` every `PROBE_INTERVAL`, so
/// a round takes ~1.12 s (~400 pkt/s, all 7 rounds in ~7.8 s), paced below gateways' flood protection.
const PROBE_ROUND: usize = 448;
const PROBE_ROUNDS: usize = 7;
const PROBE_BATCH: usize = 4;
const PROBE_INTERVAL: Duration = Duration::from_millis(10);
/// Every unprivileged port: a carrier NAT that allocates port blocks may map a subscriber anywhere. 4500 (IPsec NAT
/// traversal) is left out.
const PROBE_PORTS: RangeInclusive<u16> = 1024..=65_535;
/// The largest block of ports a carrier NAT is taken to give one subscriber. In a round among the 2047 a block may be
/// in, 96 mapped ports are all but certain to be hit, and within its first 0.3 s 95% of the time.
const PORT_BLOCK: u16 = 1024;
/// The RTP component: QUIC runs over the one component ICE checks here.
const COMPONENT: u16 = 1;
/// Datagrams that may wait for a selected pair to take them.
const OUTBOUND: usize = 256;
/// Larger than any datagram, so none is cut short on its way from the agent.
const DATAGRAM: usize = 65_536;

/// A STUN or TURN server from an `iceServers` list, one URL each. Empty `username` and `credential` mean none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IceServer {
    pub url: String,
    pub username: String,
    pub credential: String,
}

/// How a side's NAT maps its sockets, from the mappings STUN servers saw: `Independent` when they all saw the same one,
/// `Dependent` when they saw different ones, `Unknown` with fewer than two answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mapping {
    Independent,
    Dependent,
    Unknown,
}

/// One side's agent for one attempt: gather candidates, exchange them and the credentials, then `join` or answer.
pub struct IceAgent {
    agent: Closing,
    /// The server-reflexive candidates, then the physical-interface host candidates, ready before `candidates()` is
    /// called.
    initial: Vec<String>,
    /// Relay candidates arriving from TURN allocations, only when `has_local_relay`.
    gathered: Option<mpsc::UnboundedReceiver<Option<String>>>,
    mapping: Mapping,
    /// The way out the first server-reflexive candidate was mapped over, which `mapping` is of: the sprayed sockets
    /// take it too.
    exit: Exit,
    has_local_relay: bool,
    /// The sockets to dial the other end over TCP from, unless this agent relays, and what it listed to dial.
    openings: Vec<tcp::Opening>,
    tcp_remotes: Mutex<Vec<tcp::Candidate>>,
    /// Set once both ends have relay candidates (`add_pair` pairs relay only with relay).
    can_relay: AtomicBool,
}

impl IceAgent {
    /// Gathers physical-interface host candidates, starts TURN allocations if any, and maps the NAT with the STUN
    /// servers: each socket that asked them becomes a server-reflexive candidate of this side. Loopback addresses are
    /// candidates only for tests.
    pub async fn gather(servers: &[IceServer], include_loopback: bool) -> Result<Self, Error> {
        let (stun, turn): (Vec<&IceServer>, Vec<&IceServer>) = servers.iter().partition(|server| server.url.starts_with("stun:"));
        let urls = turn.into_iter().map(server_url).collect::<Result<Vec<_>, _>>()?;
        let has_local_relay = !urls.is_empty();
        // Host candidates are bound and scoped to physical links below; webrtc-ice gathers TURN allocations alone.
        let candidate_types = if has_local_relay { vec![CandidateType::Relay] } else { vec![CandidateType::Host] };
        let agent = Closing::new(
            Agent::new(AgentConfig {
                urls,
                candidate_types,
                network_types: vec![NetworkType::Udp4, NetworkType::Udp6],
                multicast_dns_mode: MulticastDnsMode::Disabled,
                include_loopback,
                check_interval: Duration::from_millis(150),
                srflx_acceptance_min_wait: Some(Duration::from_millis(100)),
                prflx_acceptance_min_wait: Some(Duration::from_millis(200)),
                relay_dialer: Some(turn::dialer()),
                ..Default::default()
            })
            .await?,
        );
        let gathered = if has_local_relay {
            let (sender, receiver) = mpsc::unbounded_channel();
            agent.agent.on_candidate(Box::new(move |candidate| {
                if candidate.as_ref().is_none_or(|candidate| candidate.candidate_type() == CandidateType::Relay) {
                    let _ = sender.send(candidate.map(|candidate| format!("candidate:{}", candidate.marshal())));
                }
                Box::pin(std::future::ready(()))
            }));
            agent.agent.gather_candidates()?;
            Some(receiver)
        } else {
            None
        };
        let interfaces = physical_addresses(include_loopback);
        let hosts = gather_hosts(&agent.agent, &interfaces).await?;
        let (mapping, mut initial, exit) = map_nat(&agent.agent, &stun, include_loopback).await?;
        initial.extend(hosts);
        let openings = if has_local_relay { Vec::new() } else { tcp::Opening::all(include_loopback) };
        initial.extend(openings.iter().map(tcp::Opening::candidate));
        Ok(IceAgent {
            agent,
            initial,
            gathered,
            mapping,
            exit,
            has_local_relay,
            openings,
            tcp_remotes: Mutex::default(),
            can_relay: AtomicBool::new(false),
        })
    }

    /// The candidates gathered, each once, waiting up to `GATHER_TIMEOUT` only when TURN allocations are in flight.
    /// Lines are in the SDP form of section 11, `candidate:` included.
    pub async fn candidates(&mut self) -> Vec<String> {
        if let Some(mut gathered) = self.gathered.take() {
            let _ = tokio::time::timeout(GATHER_TIMEOUT, async {
                while let Some(Some(candidate)) = gathered.recv().await {
                    self.initial.push(candidate);
                }
            })
            .await;
        }
        self.initial.clone()
    }

    pub fn mapping(&self) -> Mapping {
        self.mapping
    }

    pub async fn credentials(&self) -> (String, String) {
        self.agent.agent.get_local_user_credentials().await
    }

    /// Adds the other side's candidates and mapping. Where one side's NAT is symmetric and the other's is not, they
    /// punch by birthday collision: the symmetric side sprays sockets toward the other's server-reflexive candidate,
    /// and the other side probes random ports (see `spray` and `probe_peer`). An attempt punches or relays, never
    /// both: the pair an agent selects is final, and it would settle for a relayed one while the probes still run.
    pub async fn add_remote(&self, candidates: &[String], peer: Mapping) -> Result<(), Error> {
        let (tcp, udp): (Vec<_>, Vec<_>) =
            candidates.iter().map(|line| (tcp::Candidate::parse(line), line)).partition(|(tcp, _)| tcp.is_some());
        *self.tcp_remotes.lock().unwrap_or_else(PoisonError::into_inner) = tcp.into_iter().filter_map(|(tcp, _)| tcp).collect();
        let remotes = udp
            .into_iter()
            .map(|(_, candidate)| {
                let raw = candidate.strip_prefix("candidate:").unwrap_or(candidate);
                Ok::<_, Error>(Arc::new(unmarshal_candidate(raw)?) as Arc<dyn Candidate + Send + Sync>)
            })
            .collect::<Result<Vec<_>, _>>()?;
        // An attempt relays or punches (see above), whatever the other side sent: an agent with relay candidates pairs
        // with relay candidates alone, one without them with the rest alone.
        let remotes: Vec<_> =
            remotes.into_iter().filter(|remote| (remote.candidate_type() == CandidateType::Relay) == self.has_local_relay).collect();
        if self.has_local_relay && !remotes.is_empty() {
            self.can_relay.store(true, Ordering::Relaxed);
        }
        // In the order sent: the other side's first server-reflexive candidate is the one that probes.
        for remote in &remotes {
            self.agent.agent.add_remote_candidate_now(remote).await;
        }
        match (self.mapping, peer) {
            (Mapping::Dependent, Mapping::Independent) => self.spray().await?,
            (Mapping::Independent, Mapping::Dependent) => self.probe_peer(&remotes),
            (ours, theirs) => log::info!("NAT {ours:?} with {theirs:?}: no birthday punching"),
        }
        Ok(())
    }

    /// How long checks may run before the attempt is given up: longer with relay pairs, whose TURN permissions take
    /// a while.
    fn check_timeout(&self) -> Duration {
        if self.can_relay.load(Ordering::Relaxed) { ICE_TIMEOUT } else { PUNCH_TIMEOUT }
    }

    fn tcp_remotes(&self) -> Vec<tcp::Candidate> {
        std::mem::take(&mut *self.tcp_remotes.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// The controlling side: checks until a pair is selected, then adds it to `paths` as a way to the host, named
    /// `label`, and beside it a TCP connection, if one opens. Whether the host answered over either. The connection
    /// may join the paths after the pair did.
    pub async fn join(
        mut self,
        paths: &Paths,
        label: String,
        remote_ufrag: String,
        remote_pwd: String,
    ) -> Result<bool, Error> {
        let (openings, remotes) = (std::mem::take(&mut self.openings), self.tcp_remotes());
        let mut tcp = JoinSet::new();
        tcp.spawn(tcp::join(openings, remotes, paths.clone(), label.clone(), PUNCH_TIMEOUT));
        let paired = self.join_pair(paths, label, remote_ufrag, remote_pwd).await;
        if let Ok(true) = paired {
            tcp.detach_all();
            return Ok(true);
        }
        if let Some(Ok(true)) = tcp.join_next().await { Ok(true) } else { paired }
    }

    /// Whether the host answered over the pair selected: one that reaches no host, or another one, is taken out again.
    async fn join_pair(self, paths: &Paths, label: String, remote_ufrag: String, remote_pwd: String) -> Result<bool, Error> {
        let timeout = self.check_timeout();
        let (_cancel, cancel) = mpsc::channel(1);
        let conn: Arc<dyn Conn + Send + Sync> =
            tokio::time::timeout(timeout, self.agent.agent.dial(cancel, remote_ufrag, remote_pwd))
                .await
                .map_err(|_| Error::IceTimeout(timeout))??;
        let selected = Selected::new(&self.agent.agent, &conn)?;
        let way = Arc::new(PairWay {
            kind: selected.kind,
            remote: selected.remote.ip(),
            outbound: outbound(Arc::clone(&conn)),
            conn,
            agent: self.agent,
        });
        let id = paths.add(format!("ice {}", selected.pair), label, way, false);
        Ok(paths.probed(id).await)
    }

    /// The controlled side: waits for the pair the controlling side selects, and dials it over TCP, then answers the
    /// client's datagrams through `port`. Gives the selected pair, or without one the address TCP reached.
    pub(super) async fn answer(
        mut self,
        remote_ufrag: String,
        remote_pwd: String,
        port: Arc<Port>,
        listening: mpsc::Sender<Connection>,
    ) -> Result<String, Error> {
        let (openings, remotes) = (std::mem::take(&mut self.openings), self.tcp_remotes());
        let within = PUNCH_TIMEOUT + ANSWER_SLACK;
        let tcp = tokio::spawn(tcp::answer(openings, remotes, port.clone(), listening.clone(), within));
        let paired = self.answer_pair(remote_ufrag, remote_pwd, port, listening).await;
        match paired {
            Err(error) => tcp.await.ok().flatten().map(|remote| format!("TCP to {remote}")).ok_or(error),
            paired => paired,
        }
    }

    /// Answers over the pair until ICE fails or closes, or the listener that `listening` feeds does. A client lets go
    /// of a pair it has no use for, and ICE on this side then fails.
    async fn answer_pair(
        self,
        remote_ufrag: String,
        remote_pwd: String,
        port: Arc<Port>,
        listening: mpsc::Sender<Connection>,
    ) -> Result<String, Error> {
        let timeout = self.check_timeout() + ANSWER_SLACK;
        let (_cancel, cancel) = mpsc::channel(1);
        let conn: Arc<dyn Conn + Send + Sync> =
            tokio::time::timeout(timeout, self.agent.agent.accept(cancel, remote_ufrag, remote_pwd))
                .await
                .map_err(|_| Error::IceTimeout(timeout))??;
        let selected = Selected::new(&self.agent.agent, &conn)?;
        let ended = Arc::new(Notify::new());
        let on_state = Arc::clone(&ended);
        self.agent.agent.on_connection_state_change(Box::new(move |state| {
            if matches!(state, ConnectionState::Failed | ConnectionState::Closed) {
                on_state.notify_one();
            }
            Box::pin(std::future::ready(()))
        }));
        let way: Arc<dyn Reply> = Arc::new(PairReply { kind: selected.kind, outbound: outbound(Arc::clone(&conn)) });
        let (agent, remote) = (self.agent, selected.remote);
        tokio::spawn(async move {
            let mut buffer = vec![0; DATAGRAM];
            loop {
                let length = tokio::select! {
                    received = conn.recv(&mut buffer) => match received {
                        Ok(length) => length,
                        Err(_) => break,
                    },
                    () = ended.notified() => break,
                    () = listening.closed() => break,
                };
                port.deliver(&way, Inbound { payload: Bytes::copy_from_slice(&buffer[..length]), from: remote, to: None }).await;
            }
            port.close(remote);
            drop(agent);
        });
        Ok(selected.pair)
    }

    /// Opens a socket per port the symmetric NAT may map: each is a local peer-reflexive candidate, whose checks toward
    /// the peer's server-reflexive candidate open this NAT's mappings toward it. The peer's probes then reach one.
    async fn spray(&self) -> Result<(), Error> {
        raise_open_files();
        for _ in 0..SPRAY_SOCKETS {
            let socket = self.exit.udp(false).await?;
            let port = socket.local_addr()?.port();
            let candidate: Arc<dyn Candidate + Send + Sync> = Arc::new(
                CandidatePeerReflexiveConfig {
                    base_config: CandidateBaseConfig {
                        candidate_id: String::new(),
                        network: "udp".to_owned(),
                        address: "0.0.0.0".to_owned(),
                        port,
                        component: COMPONENT,
                        priority: 0,
                        foundation: String::new(),
                        conn: Some(Arc::new(socket)),
                        initialized_ch: None,
                    },
                    rel_addr: "0.0.0.0".to_owned(),
                    rel_port: 0,
                }
                .new_candidate_peer_reflexive()?,
            );
            self.agent.agent.add_local_candidate(&candidate).await?;
        }
        log::info!("sprayed {SPRAY_SOCKETS} sockets toward the peer's server-reflexive candidate");
        Ok(())
    }

    /// Probes the symmetric peer's ports from this side's server-reflexive candidate, once the checks start.
    fn probe_peer(&self, remotes: &[Arc<dyn Candidate + Send + Sync>]) {
        let mapped: Vec<SocketAddr> = remotes
            .iter()
            .filter(|candidate| candidate.candidate_type() == CandidateType::ServerReflexive)
            .filter_map(|candidate| Some(SocketAddr::new(candidate.address().parse().ok()?, candidate.port())))
            .collect();
        let Some(first) = mapped.first() else {
            log::info!("NAT Independent with Dependent: the peer has no server-reflexive candidate to probe");
            return;
        };
        let ip = first.ip();
        let ports: Vec<u16> = mapped.iter().filter(|address| address.ip() == ip).map(SocketAddr::port).collect();
        let block = port_block(&ports);
        log::info!("probing {PROBE_ROUNDS} rounds of {PROBE_ROUND} ports at {ip}, the first among {block:?}");
        self.agent.agent.probe(probe_targets(ip, block), PROBE_BATCH, PROBE_INTERVAL);
    }
}

fn server_url(server: &IceServer) -> Result<Url, webrtc_ice::Error> {
    let mut url = Url::parse_url(&server.url)?;
    url.username = server.username.clone();
    url.password = server.credential.clone();
    Ok(url)
}

/// Binds one UDP socket per `(interface, ip)` and scopes non-loopback sockets to their own interface, so checks from a
/// physical host candidate leave on that physical wire even when a tunnel claims `0.0.0.0/1`. On Android an IPv4 one
/// reaches the link's own subnet alone, as past it a NAT makes it a server-reflexive one (see `map_nat`), and an IPv6
/// one takes the network that runs over its link.
async fn gather_hosts(agent: &Agent, interfaces: &[(String, IpAddr)]) -> Result<Vec<String>, Error> {
    let exits = exits(true);
    let mut hosts = Vec::with_capacity(interfaces.len());
    for (name, ip) in interfaces {
        let Ok(socket) = UdpSocket::bind(SocketAddr::new(*ip, 0)).await else { continue };
        mark_screen_sharing(&socket);
        if !ip.is_loopback()
            && let Some(index) = interfaces::index_of(name)
        {
            let _ = bind_interface(&socket, index, ip.is_ipv6());
            #[cfg(target_os = "android")]
            super::link::keep_to_subnet(&socket, name, *ip);
            if ip.is_ipv6()
                && let Some(Err(error)) = exits.iter().find_map(|exit| match exit {
                    Exit::Network(network) if network.link == *name => Some(network.hold(&socket)),
                    _ => None,
                })
            {
                log::warn!("an IPv6 candidate can't be put on {name}: {error}");
            }
        }
        let port = socket.local_addr()?.port();
        let candidate: Arc<dyn Candidate + Send + Sync> = Arc::new(
            CandidateHostConfig {
                base_config: CandidateBaseConfig {
                    candidate_id: String::new(),
                    network: "udp".to_owned(),
                    address: ip.to_string(),
                    port,
                    component: COMPONENT,
                    priority: 0,
                    foundation: String::new(),
                    conn: Some(Arc::new(socket)),
                    initialized_ch: None,
                },
                ..Default::default()
            }
            .new_candidate_host()?,
        );
        agent.add_local_candidate(&candidate).await?;
        hosts.push(format!("candidate:{}", candidate.marshal()));
    }
    Ok(hosts)
}

/// Maps the NAT with `servers` from `REFLEXIVE_SOCKETS` sockets on each way out, and makes each socket answered a
/// server-reflexive candidate on its first answer's mapping, those of the exit to punch from first (see `map_exits`).
/// None answered leaves nothing to punch with. That exit's first socket classifies the NAT, as any two sockets are
/// mapped apart. Also returns the exit, for the punch sockets.
///
/// IPv6 is mapped only where the links have addresses for it and none of the internet's, as behind a router that
/// translates them (NAT66): any other is a host candidate as it is. Those come after IPv4's, whose NAT `Mapping` is of.
async fn map_nat(
    agent: &Agent,
    servers: &[&IceServer],
    include_loopback: bool,
) -> Result<(Mapping, Vec<String>, Exit), Error> {
    let exits = |v6| if include_loopback { vec![Exit::System] } else { exits(v6) };
    let v6: Vec<IpAddr> = physical_addresses(false).into_iter().map(|(_, ip)| ip).filter(IpAddr::is_ipv6).collect();
    let translated = !v6.is_empty() && !v6.into_iter().any(is_public);
    let (v4_exits, v6_exits) = (exits(false), exits(true));
    let [v4, v6] = stun_addresses(servers, include_loopback, &v4_exits, translated).await;
    let v6 = tokio::spawn(async move { if translated { map_exits(&v6, &v6_exits).await } else { Vec::new() } });
    let mapped = map_exits(&v4, &v4_exits).await;
    let (mapping, exit) = match mapped.first() {
        Some((exit, sockets)) => (mapping_of(sockets), exit.clone()),
        None => (Mapping::Unknown, v4_exits[0].clone()),
    };
    let v6 = tokio::time::timeout(STUN_SETTLE, v6).await.ok().and_then(Result::ok).unwrap_or_default();
    let mut reflexive = Vec::new();
    for (exit, sockets) in mapped.into_iter().chain(v6) {
        log::info!(
            "NAT {:?} over {exit}: {:?} from {} sockets",
            mapping_of(&sockets),
            sockets.iter().map(|(_, answers)| answers).collect::<Vec<_>>(),
            sockets.len()
        );
        for (socket, answers) in sockets {
            let local = socket.local_addr()?;
            let conn: Arc<dyn Conn + Send + Sync> = Arc::new(socket);
            let candidate: Arc<dyn Candidate + Send + Sync> = Arc::new(
                CandidateServerReflexiveConfig {
                    base_config: CandidateBaseConfig {
                        candidate_id: String::new(),
                        network: "udp".to_owned(),
                        address: answers[0].ip().to_string(),
                        port: answers[0].port(),
                        component: COMPONENT,
                        priority: 0,
                        foundation: String::new(),
                        conn: Some(conn),
                        initialized_ch: None,
                    },
                    rel_addr: local.ip().to_string(),
                    rel_port: local.port(),
                }
                .new_candidate_server_reflexive()?,
            );
            agent.add_local_candidate(&candidate).await?;
            reflexive.push(format!("candidate:{}", candidate.marshal()));
        }
    }
    Ok((mapping, reflexive, exit))
}

/// A socket STUN servers answered, and the mappings they saw it at.
type Mapped = (UdpSocket, Vec<SocketAddr>);

/// `map_sockets` over every one of `exits` at once, leaving out those no server answered over in time. The one to punch
/// from comes first: one with a NAT that maps independently, as a hole is punched easiest there, and of several alike
/// the first that was answered.
async fn map_exits(addresses: &[SocketAddr], exits: &[Exit]) -> Vec<(Exit, Vec<Mapped>)> {
    let map = |exit: Exit| {
        let addresses = addresses.to_vec();
        async move { (map_sockets(&addresses, &exit).await, exit) }
    };
    let mut tasks: JoinSet<_> = exits.iter().cloned().map(map).collect();
    let mut found = Vec::with_capacity(exits.len());
    let mut deadline = Instant::now() + 2 * STUN_DEADLINE;
    while let Ok(Some(Ok((sockets, exit)))) = tokio::time::timeout_at(deadline, tasks.join_next()).await {
        if !sockets.is_empty() {
            deadline = deadline.min(Instant::now() + STUN_SETTLE);
            found.push((exit, sockets));
        }
    }
    found.sort_by_key(|(_, sockets)| mapping_of(sockets) != Mapping::Independent);
    found
}

/// `map_ports` from `REFLEXIVE_SOCKETS` sockets on `exit` at once: each socket answered, with its answers, in the order
/// bound.
async fn map_sockets(addresses: &[SocketAddr], exit: &Exit) -> Vec<Mapped> {
    let Some(ipv6) = addresses.first().map(SocketAddr::is_ipv6) else { return Vec::new() };
    let mut tasks = Vec::with_capacity(REFLEXIVE_SOCKETS);
    for _ in 0..REFLEXIVE_SOCKETS {
        let socket = match exit.udp(ipv6).await {
            Ok(socket) => socket,
            Err(error) => {
                log::warn!("no socket to map the NAT with over {exit}: {error}");
                break;
            }
        };
        let addresses = addresses.to_vec();
        tasks.push(tokio::spawn(async move { map_ports(socket, &addresses).await }));
    }
    let mut mapped = Vec::with_capacity(tasks.len());
    for task in tasks {
        mapped.extend(task.await.ok().flatten());
    }
    mapped
}

/// The IPv4 and, if `wants_v6`, the IPv6 addresses of `servers`, each once, resolved concurrently; Fake-IP answers are
/// dropped. A name the system resolved to Fake-IPs only is asked of `DIRECT_DNS` over `exits` in turn. One the system
/// couldn't resolve is asked over those past its own route, and left unresolved where there are none.
async fn stun_addresses(
    servers: &[&IceServer],
    include_loopback: bool,
    exits: &[Exit],
    wants_v6: bool,
) -> [Vec<SocketAddr>; 2] {
    let allowed = move |ip: IpAddr| (include_loopback && ip.is_loopback()) || is_usable_ip(ip);
    let mut lookups = JoinSet::new();
    for (index, server) in servers.iter().enumerate() {
        let Ok(url) = Url::parse_url(&server.url) else { continue };
        let exits = exits.to_vec();
        lookups.spawn(async move {
            if let Ok(ip) = url.host.parse::<IpAddr>() {
                if !allowed(ip) {
                    return (index, None, None);
                }
                let addr = SocketAddr::new(ip, url.port);
                return if ip.is_ipv4() { (index, Some(addr), None) } else { (index, None, Some(addr)) };
            }
            let mut v4 = None;
            let mut v6 = None;
            let mut fake = false;
            if let Ok(addrs) = tokio::net::lookup_host((url.host.as_str(), url.port)).await {
                for addr in addrs {
                    fake |= matches!(addr.ip(), IpAddr::V4(v4) if is_fake_ip(v4));
                    match addr {
                        SocketAddr::V4(_) if v4.is_none() && allowed(addr.ip()) => v4 = Some(addr),
                        SocketAddr::V6(_) if v6.is_none() && allowed(addr.ip()) => v6 = Some(addr),
                        _ => {}
                    }
                }
            }
            if fake || (v4.is_none() && v6.is_none()) {
                for exit in exits.iter().filter(|exit| fake || **exit != Exit::System) {
                    let ask = async |found: Option<SocketAddr>, wanted, v6| match found {
                        None if wanted => Some(SocketAddr::new(resolve_direct(&url.host, exit, v6).await?, url.port)),
                        found => found,
                    };
                    (v4, v6) = tokio::join!(ask(v4, true, false), ask(v6, wants_v6, true));
                    if v4.is_some() {
                        break;
                    }
                }
            }
            (index, v4, v6)
        });
    }
    let mut resolved = Vec::new();
    while let Some(Ok(item)) = lookups.join_next().await {
        resolved.push(item);
    }
    resolved.sort_unstable_by_key(|(index, _, _)| *index);
    let dedup = |family: Vec<SocketAddr>| {
        let mut seen = HashSet::new();
        family.into_iter().filter(|addr| seen.insert(*addr)).collect::<Vec<_>>()
    };
    let v4 = resolved.iter().filter_map(|(_, v4, _)| *v4).collect();
    [dedup(v4), dedup(resolved.into_iter().filter_map(|(_, _, v6)| v6).collect())]
}

/// Queries `DIRECT_DNS` for an address of `host` in one family, straight over `exit`, for when `mDNSResponder` is
/// poisoned by a local Fake-IP resolver, or the system's resolver doesn't know that way out.
pub(crate) async fn resolve_direct(host: &str, exit: &Exit, v6: bool) -> Option<IpAddr> {
    let id: u16 = rand::random();
    let query = build_dns_query(host, id, v6)?;
    let socket = exit.udp(false).await.ok()?;
    let mut sent = false;
    for resolver in DIRECT_DNS {
        sent |= socket.send_to(&query, resolver).await.is_ok();
    }
    if !sent {
        return None;
    }
    let mut buffer = [0u8; 512];
    tokio::time::timeout(DNS_TIMEOUT, async {
        loop {
            let (len, from) = socket.recv_from(&mut buffer).await.ok()?;
            if DIRECT_DNS.contains(&from)
                && let Some(ip) = parse_dns_response(&buffer[..len], id)
            {
                return Some(ip);
            }
        }
    })
    .await
    .ok()
    .flatten()
}

fn build_dns_query(host: &str, id: u16, v6: bool) -> Option<Vec<u8>> {
    let host = host.strip_suffix('.').unwrap_or(host);
    if host.is_empty() {
        return None;
    }
    let [hi, lo] = id.to_be_bytes();
    let mut packet = vec![hi, lo, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
    for label in host.split('.') {
        if label.is_empty() || label.len() > 63 || !label.is_ascii() {
            return None;
        }
        packet.push(label.len() as u8);
        packet.extend_from_slice(label.as_bytes());
    }
    let kind = if v6 { DNS_AAAA } else { DNS_A };
    packet.push(0x00);
    packet.extend_from_slice(&kind.to_be_bytes());
    packet.extend_from_slice(&[0x00, 0x01]);
    (packet.len() <= 512).then_some(packet)
}

fn skip_dns_name(packet: &[u8], mut offset: usize) -> Option<usize> {
    loop {
        let &len = packet.get(offset)?;
        match len & 0xC0 {
            0x00 if len == 0 => return Some(offset + 1),
            0x00 => offset = offset.checked_add(1 + usize::from(len))?,
            0xC0 => return (offset + 2 <= packet.len()).then_some(offset + 2),
            _ => return None,
        }
    }
}

/// The first usable address in an answer to the query `expected_id`.
fn parse_dns_response(packet: &[u8], expected_id: u16) -> Option<IpAddr> {
    if packet.len() < 12
        || u16::from_be_bytes([packet[0], packet[1]]) != expected_id
        || packet[2] & 0x80 == 0
        || packet[3] & 0x0F != 0
    {
        return None;
    }
    let questions = u16::from_be_bytes([packet[4], packet[5]]);
    let answers = u16::from_be_bytes([packet[6], packet[7]]);
    let mut offset = 12;
    for _ in 0..questions {
        offset = skip_dns_name(packet, offset)?.checked_add(4)?;
    }
    for _ in 0..answers {
        offset = skip_dns_name(packet, offset)?;
        let header = packet.get(offset..offset + 10)?;
        let rr_type = u16::from_be_bytes([header[0], header[1]]);
        let rr_class = u16::from_be_bytes([header[2], header[3]]);
        let rdlen = usize::from(u16::from_be_bytes([header[8], header[9]]));
        offset += 10;
        let rdata = packet.get(offset..offset + rdlen)?;
        offset += rdlen;
        let ip = match rr_type {
            _ if rr_class != 1 => None,
            DNS_A => <[u8; 4]>::try_from(rdata).ok().map(IpAddr::from),
            DNS_AAAA => <[u8; 16]>::try_from(rdata).ok().map(IpAddr::from),
            _ => None,
        };
        if let Some(ip) = ip.filter(|ip| is_usable_ip(*ip)) {
            return Some(ip);
        }
    }
    None
}

/// `socket` sends a binding request to each address, all of its own family, and reads the mapping each answer saw, in
/// the order of the addresses. Stops as soon as two servers have answered, enough to classify the NAT. None when none
/// answered.
async fn map_ports(socket: UdpSocket, addresses: &[SocketAddr]) -> Option<Mapped> {
    let ipv6 = socket.local_addr().ok()?.is_ipv6();
    let requests = addresses.iter().map(|_| binding_request()).collect::<Result<Vec<_>, _>>().ok()?;
    let mut mapped: Vec<Option<SocketAddr>> = vec![None; addresses.len()];
    let enough = 2.min(addresses.len());
    let start = Instant::now();
    let mut round = 0;
    let mut first_answer: Option<Instant> = None;
    let mut buffer = vec![0; 1500];
    loop {
        let now = Instant::now();
        let deadline = first_answer.map_or(start + STUN_DEADLINE, |at| (at + STUN_SETTLE).min(start + STUN_DEADLINE));
        if now >= deadline || mapped.iter().filter(|a| a.is_some()).count() >= enough {
            break;
        }
        if STUN_RESENDS.get(round).is_some_and(|offset| now >= start + *offset) {
            for ((address, (_, raw)), _) in addresses.iter().zip(&requests).zip(&mapped).filter(|(_, answer)| answer.is_none()) {
                let _ = socket.send_to(raw, address).await;
            }
            round += 1;
            continue;
        }
        let next = STUN_RESENDS.get(round).map_or(deadline, |offset| (start + *offset).min(deadline));
        let received = tokio::select! {
            received = socket.recv_from(&mut buffer) => received,
            () = tokio::time::sleep_until(next) => continue,
        };
        let Ok((length, _)) = received else { break };
        let Some((id, address)) = binding_response(&buffer[..length]) else { continue };
        if address.is_ipv6() != ipv6 {
            continue;
        }
        let Some(index) = requests.iter().position(|(request, _)| *request == id) else { continue };
        mapped[index] = Some(address);
        first_answer.get_or_insert_with(Instant::now);
    }
    first_answer?;
    Some((socket, mapped.into_iter().flatten().collect()))
}

/// A STUN binding request, with its transaction.
pub(crate) fn binding_request() -> Result<(TransactionId, Vec<u8>), stun::Error> {
    let mut message = Message::new();
    message.build(&[Box::new(BINDING_REQUEST), Box::new(TransactionId::new())])?;
    Ok((message.transaction_id, message.raw))
}

/// The transaction of a STUN response and the mapping it saw; `None` for anything else, which a packet without STUN's
/// magic cookie is found to be without decoding it.
pub(crate) fn binding_response(packet: &[u8]) -> Option<(TransactionId, SocketAddr)> {
    if !is_message(packet) {
        return None;
    }
    let mut reply = Message::new();
    reply.unmarshal_binary(packet).ok()?;
    let mut xor = XorMappedAddress::default();
    xor.get_from(&reply).ok()?;
    Some((reply.transaction_id, SocketAddr::new(xor.ip, xor.port)))
}

/// The NAT's, by the first socket answered.
fn mapping_of(sockets: &[Mapped]) -> Mapping {
    sockets.first().map_or(Mapping::Unknown, |(_, answers)| classify(answers))
}

/// Independent when every answer saw the same mapping, dependent when they differ; unknown with fewer than two answers.
fn classify(mapped: &[SocketAddr]) -> Mapping {
    let [first, rest @ ..] = mapped else { return Mapping::Unknown };
    if rest.is_empty() {
        return Mapping::Unknown;
    }
    if rest.iter().all(|address| address == first) { Mapping::Independent } else { Mapping::Dependent }
}

/// Where a carrier NAT that gives each subscriber a block of ports may map this one's others, by the `ports` it mapped
/// so far: any block of `PORT_BLOCK` that holds them all. None when they are further apart, or one alone.
fn port_block(ports: &[u16]) -> Option<RangeInclusive<u16>> {
    let (min, max) = (*ports.iter().min()?, *ports.iter().max()?);
    let near = ports.len() > 1 && max - min < PORT_BLOCK;
    near.then(|| {
        let from = (max - (PORT_BLOCK - 1).min(max)).max(*PROBE_PORTS.start());
        from..=min.saturating_add(PORT_BLOCK - 1)
    })
}

/// Rounds of distinct random ports, `PROBE_ROUND` each: the first in `block`, if the peer's NAT seems to have one, and
/// the others in all of `PROBE_PORTS`. Sequential prediction is not tried: NATs randomize (RFC 6056), and a carrier's
/// is shared by many subscribers whose mappings interleave.
fn probe_targets(ip: IpAddr, block: Option<RangeInclusive<u16>>) -> Vec<SocketAddr> {
    let round = |ports: RangeInclusive<u16>| {
        let span = usize::from(ports.end() - ports.start()) + 1;
        let offsets = rand::seq::index::sample(&mut rand::rng(), span, PROBE_ROUND.min(span));
        offsets.into_iter().map(move |offset| ports.start() + offset as u16)
    };
    block
        .into_iter()
        .chain(std::iter::repeat(PROBE_PORTS))
        .take(PROBE_ROUNDS)
        .flat_map(round)
        .filter(|port| *port != 4500)
        .map(|port| SocketAddr::new(ip, port))
        .collect()
}

/// Raises the soft open-file limit to the hard one, up to 4096: a spray is a socket per port. Apple's start at 256.
#[cfg(unix)]
fn raise_open_files() {
    use nix::sys::resource::{Resource, getrlimit, setrlimit};
    let Ok((soft, hard)) = getrlimit(Resource::RLIMIT_NOFILE) else { return };
    let wanted = hard.min(4096);
    if wanted > soft {
        let _ = setrlimit(Resource::RLIMIT_NOFILE, wanted, hard);
    }
}

/// Windows limits sockets by memory, not by a count per process: there is nothing to raise.
#[cfg(windows)]
fn raise_open_files() {}

/// Closes the agent on the runtime it was created on when its owner lets go, even if dropped from an app thread
/// (such as UniFFI freeing a cancelled `join` future on Swift's executor).
struct Closing {
    agent: Arc<Agent>,
    runtime: tokio::runtime::Handle,
}

impl Closing {
    fn new(agent: Agent) -> Self {
        Closing { agent: Arc::new(agent), runtime: tokio::runtime::Handle::current() }
    }
}

impl Drop for Closing {
    fn drop(&mut self) {
        let agent = Arc::clone(&self.agent);
        self.runtime.spawn(async move {
            let _ = agent.close().await;
        });
    }
}

/// The pair an agent selected: what it runs over, and where its datagrams come from.
struct Selected {
    kind: PathKind,
    remote: SocketAddr,
    /// `type address:port to type address:port`, for logs.
    pair: String,
}

impl Selected {
    fn new(agent: &Agent, conn: &Arc<dyn Conn + Send + Sync>) -> Result<Self, Error> {
        let remote = conn.remote_addr().ok_or(Error::Closed)?;
        // The agent stores the pair before `dial` or `accept` returns, and the controlling side nominates only once.
        let pair = agent.get_selected_candidate_pair().ok_or(Error::Closed)?;
        let kind = path_kind(pair.local.candidate_type(), pair.remote.candidate_type());
        let pair = format!(
            "{} {}:{} to {} {}:{}",
            pair.local.candidate_type(),
            pair.local.address(),
            pair.local.port(),
            pair.remote.candidate_type(),
            pair.remote.address(),
            pair.remote.port()
        );
        log::info!("selected ICE pair: {pair}");
        Ok(Selected { kind, remote, pair })
    }
}

/// Queues datagrams for a selected pair, whose send waits: a task hands them over, until the queue is let go of. One
/// the queue has no room for is dropped, as a full socket buffer drops one.
fn outbound(conn: Arc<dyn Conn + Send + Sync>) -> mpsc::Sender<Bytes> {
    let (queue, mut queued) = mpsc::channel::<Bytes>(OUTBOUND);
    tokio::spawn(async move {
        while let Some(datagram) = queued.recv().await {
            let _ = conn.send(&datagram).await;
        }
    });
    queue
}

/// A selected pair as a client's way to the host. The agent closes with it.
struct PairWay {
    kind: PathKind,
    remote: IpAddr,
    outbound: mpsc::Sender<Bytes>,
    conn: Arc<dyn Conn + Send + Sync>,
    agent: Closing,
}

impl Way for PairWay {
    /// The way goes when ICE fails or closes.
    fn receive(self: Arc<Self>, sink: Sink) -> Option<JoinHandle<()>> {
        let failed = sink.clone();
        self.agent.agent.on_connection_state_change(Box::new(move |state| {
            if matches!(state, ConnectionState::Failed | ConnectionState::Closed) {
                failed.remove();
            }
            Box::pin(std::future::ready(()))
        }));
        let conn = Arc::clone(&self.conn);
        Some(tokio::spawn(async move {
            let mut buffer = vec![0; DATAGRAM];
            while let Ok(length) = conn.recv(&mut buffer).await {
                if !sink.deliver(Bytes::copy_from_slice(&buffer[..length])).await {
                    return;
                }
            }
            sink.remove();
        }))
    }

    fn send(&self, datagram: &[u8]) {
        let _ = self.outbound.try_send(Bytes::copy_from_slice(datagram));
    }

    fn kind(&self) -> PathKind {
        self.kind
    }

    fn remote(&self) -> IpAddr {
        self.remote
    }

    /// The agent's consent checks go out every 2 s for as long as the pair is open.
    fn upkeep(&self) -> bool {
        true
    }
}

/// A selected pair as a host's way back to the client.
struct PairReply {
    kind: PathKind,
    outbound: mpsc::Sender<Bytes>,
}

impl Reply for PairReply {
    fn reply(&self, _: SocketAddr, datagram: &[u8]) -> io::Result<()> {
        let _ = self.outbound.try_send(Bytes::copy_from_slice(datagram));
        Ok(())
    }

    fn accepted(&self, connection: &mut Connection) {
        connection.set_path_kind(self.kind);
    }
}

fn path_kind(local: CandidateType, remote: CandidateType) -> PathKind {
    use CandidateType::{Host, PeerReflexive, Relay, ServerReflexive};
    match (local, remote) {
        (Relay, _) | (_, Relay) => PathKind::Relayed,
        (ServerReflexive | PeerReflexive, _) | (_, ServerReflexive | PeerReflexive) => PathKind::Punched,
        (Host, Host) => PathKind::Lan,
        _ => PathKind::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_mappings() {
        let (a, b) = ("1.2.3.4:5000".parse().unwrap(), "1.2.3.4:5004".parse().unwrap());
        assert_eq!(classify(&[]), Mapping::Unknown);
        assert_eq!(classify(&[a]), Mapping::Unknown);
        assert_eq!(classify(&[a, a]), Mapping::Independent);
        assert_eq!(classify(&[a, b]), Mapping::Dependent);
    }

    /// A STUN server that sees every socket at its own address, plus `shift` ports.
    async fn stun_server(shift: u16) -> SocketAddr {
        use stun::message::BINDING_SUCCESS;
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let address = socket.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buffer = [0; 1500];
            while let Ok((length, from)) = socket.recv_from(&mut buffer).await {
                let mut request = Message::new();
                request.unmarshal_binary(&buffer[..length]).unwrap();
                let seen = XorMappedAddress { ip: from.ip(), port: from.port().wrapping_add(shift) };
                let mut reply = Message::new();
                reply.build(&[Box::new(BINDING_SUCCESS), Box::new(request.transaction_id), Box::new(seen)]).unwrap();
                let _ = socket.send_to(&reply.raw, from).await;
            }
        });
        address
    }

    #[tokio::test]
    async fn every_way_out_is_mapped_and_one_that_fails_costs_the_others_nothing() {
        let network = |handle, tie| Exit::Network(super::super::Network { handle, link: format!("wlan{handle}"), tie });
        let up = network(1, |_, _| Ok(()));
        let gone = network(2, |_, _| Err(io::ErrorKind::NetworkUnreachable.into()));
        let servers = [stun_server(0).await, stun_server(0).await];

        let mapped = map_exits(&servers, &[Exit::System, gone.clone(), up.clone()]).await;
        assert_eq!(mapped.len(), 2);
        assert!([Exit::System, up].iter().all(|exit| mapped.iter().any(|(over, _)| over == exit)));
        assert!(mapped.iter().all(|(_, sockets)| sockets.len() == REFLEXIVE_SOCKETS));
        assert!(map_exits(&servers, &[gone]).await.is_empty());
    }

    #[test]
    fn probes_rounds_of_distinct_unprivileged_ports() {
        let ip = "1.2.3.4".parse().unwrap();
        let targets = probe_targets(ip, None);
        assert!(targets.len() >= (PROBE_ROUND - 1) * PROBE_ROUNDS);
        assert!(targets.iter().all(|target| target.ip() == ip && target.port() >= 1024 && target.port() != 4500));
        let mut round: Vec<u16> = targets[..PROBE_ROUND - 1].iter().map(SocketAddr::port).collect();
        round.sort_unstable();
        round.dedup();
        assert_eq!(round.len(), PROBE_ROUND - 1);
    }

    #[test]
    fn a_peer_with_a_block_of_ports_is_probed_there_first() {
        assert_eq!(port_block(&[20_100, 20_500, 20_130, 20_900]), Some(19_877..=21_123));
        assert_eq!(port_block(&[1030, 1040]), Some(1024..=2053));
        assert_eq!(port_block(&[65_000, 65_100]), Some(64_077..=65_535));
        assert_eq!(port_block(&[20_100, 30_000]), None);
        assert_eq!(port_block(&[20_100]), None);
        let targets = probe_targets("1.2.3.4".parse().unwrap(), Some(20_000..=22_046));
        assert!(targets[..PROBE_ROUND].iter().all(|target| (20_000..=22_046).contains(&target.port())));
        assert!(targets[PROBE_ROUND..].iter().any(|target| target.port() > 22_046));
    }

    #[test]
    fn encodes_and_parses_direct_dns_a_answers() {
        let query = build_dns_query("stun.hitv.com.", 0x4242, false).unwrap();
        assert!(build_dns_query("", 1, false).is_none());

        // Response carrying a Fake-IP A record, a CNAME with pointer compression, and then a real public A record.
        let mut reply = query.clone();
        reply[2] = 0x81;
        reply[3] = 0x80;
        reply[6..8].copy_from_slice(&3u16.to_be_bytes());
        // Answer 1: Fake-IP 198.18.0.12 (must be skipped).
        reply.extend_from_slice(&[0xC0, 0x0C, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x3C, 0x00, 0x04, 198, 18, 0, 12]);
        // Answer 2: CNAME -> alias (type 5, compressed target).
        reply.extend_from_slice(&[0xC0, 0x0C, 0x00, 0x05, 0x00, 0x01, 0x00, 0x00, 0x00, 0x3C, 0x00, 0x02, 0xC0, 0x0C]);
        // Answer 3: Real A record 36.155.132.3.
        reply.extend_from_slice(&[0xC0, 0x0C, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x3C, 0x00, 0x04, 36, 155, 132, 3]);

        assert_eq!(parse_dns_response(&reply, 0x9999), None);
        assert_eq!(parse_dns_response(&reply, 0x4242), Some(Ipv4Addr::new(36, 155, 132, 3).into()));
    }

    #[test]
    fn dropping_agent_off_runtime_closes_underlying_ice_agent() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let (closed_tx, mut closed_rx) = tokio::sync::oneshot::channel();
        let ice_agent = runtime.block_on(async {
            let gathered = IceAgent::gather(&[], true).await.unwrap();
            let tx = std::sync::Mutex::new(Some(closed_tx));
            gathered.agent.agent.on_connection_state_change(Box::new(move |state| {
                if state == ConnectionState::Closed
                    && let Some(tx) = tx.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take()
                {
                    let _ = tx.send(());
                }
                Box::pin(std::future::ready(()))
            }));
            gathered
        });

        std::thread::spawn(move || {
            assert!(tokio::runtime::Handle::try_current().is_err());
            drop(ice_agent);
        })
        .join()
        .unwrap();

        runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(2), &mut closed_rx)
                .await
                .expect("Closing::drop should close the underlying Agent even off the Tokio runtime")
                .unwrap();
        });
    }

    /// The agent's state callback reaches the way's paths, which hold the way, which holds the agent: a pair that ends
    /// must still let its agent go.
    #[tokio::test]
    async fn an_ended_pair_leaves_its_paths_and_releases_its_agent() {
        use webrtc_util::vnet::net::{Net, NetConfig};
        let net = Net::new(Some(NetConfig { static_ips: vec!["127.0.0.1".to_owned()], ..Default::default() }));
        let conn = net.bind("127.0.0.1:50000".parse().unwrap()).await.unwrap();
        conn.connect("127.0.0.1:50001".parse().unwrap()).await.unwrap();
        let (host, client) = (crate::identity::Identity::generate().unwrap(), crate::identity::Identity::generate().unwrap());
        let paths = Paths::new(
            crate::tls::client_config(&client, crate::tls::AcceptedKeys::only([host.key()])).unwrap(),
        )
        .unwrap();

        let gathered = IceAgent::gather(&[], true).await.unwrap();
        let agent = Arc::downgrade(&gathered.agent.agent);
        let way = PairWay {
            kind: PathKind::Lan,
            remote: "127.0.0.1".parse().unwrap(),
            outbound: outbound(Arc::clone(&conn)),
            conn,
            agent: gathered.agent,
        };
        paths.add("ice".into(), "ice".into(), Arc::new(way), false);

        let _ = agent.upgrade().unwrap().close().await;
        for _ in 0..100 {
            if agent.upgrade().is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(agent.upgrade().is_none(), "the ended pair kept its agent");
    }
}
