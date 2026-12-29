//! Section 9: a TCP connection as one more way for QUIC's datagrams, for networks that slow or drop UDP. Each datagram
//! goes behind its length as a big-endian u16. A connection opens either at the host's port 5988, which tells it from
//! the stream carrier by its first byte, or as both ends dial each other at once (RFC 9293 section 3.5), which leads
//! through the stateful firewalls in front of both. Either takes an address with no NAT in front of it.

use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::ops::Range;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::tcp::OwnedReadHalf;
use tokio::net::{TcpSocket, TcpStream};
use tokio::sync::mpsc;
use tokio::task::{JoinHandle, JoinSet};

use super::exits::{Exit, exits};
use super::link::{bind_interface, is_public, mark_screen_sharing, physical_addresses, routed_addresses};
use super::port::FORGET;
use super::stream::limit_unsent;
use super::{Connection, Inbound, MAX_UDP_PAYLOAD, PORT, PathKind, Paths, Port, Reply, Sink, Way};
use crate::interfaces;

/// Datagrams that may wait for the connection. QUIC takes one dropped past that for loss and slows down, where a longer
/// queue would only make every datagram late.
pub(super) const QUEUED: usize = 128;
/// Datagrams are written together up to about this many bytes.
pub(super) const BATCH: usize = 16 * 1024;
/// The first byte of a TLS record that carries a handshake, as the stream carrier begins. A way begins with the high
/// byte of a length no greater than `MAX_UDP_PAYLOAD`.
const TLS_HANDSHAKE: u8 = 0x16;
/// Where no firewall drops it, a SYN that arrives while the peer isn't dialling is refused, and goes out again after a
/// time out of these, in milliseconds: at random, or two ends as far apart as the time is long would miss each other
/// for good.
const REDIAL: Range<u64> = 50..250;

/// Whether a connection to port 5988 is a way, and not the stream carrier's. None is taken off it.
pub(super) async fn is_way(tcp: &TcpStream) -> io::Result<bool> {
    let mut first = [0];
    match tcp.peek(&mut first).await? {
        0 => Err(io::ErrorKind::UnexpectedEof.into()),
        _ => Ok(first[0] != TLS_HANDSHAKE),
    }
}

/// A TCP candidate (RFC 6544 section 4.5), in the SDP form of section 11.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Candidate {
    address: SocketAddr,
    /// Listening, rather than about to dial as it is dialled.
    passive: bool,
}

impl Candidate {
    /// None for a candidate that isn't TCP's.
    pub(super) fn parse(line: &str) -> Option<Self> {
        let fields: Vec<&str> = line.split(' ').collect();
        let [_, _, "tcp", _, ip, port, "typ", "host", "tcptype", kind @ ("passive" | "so")] = fields[..] else {
            return None;
        };
        Some(Candidate { address: SocketAddr::new(ip.parse().ok()?, port.parse().ok()?), passive: kind == "passive" })
    }

    fn line(self) -> String {
        // The preferences of RFC 6544 section 4.2, for whoever reads them: nothing here ranks by them.
        let (foundation, priority, kind) = if self.passive { (1, 2_124_414_975, "passive") } else { (2, 2_120_220_671, "so") };
        let (ip, port) = (self.address.ip(), self.address.port());
        format!("candidate:{foundation} 1 tcp {priority} {ip} {port} typ host tcptype {kind}")
    }
}

/// The addresses, one of each family, that a peer on the internet reaches this device at with no NAT between, each with
/// its link. The one the system sends from comes before the link's others, which may be about to expire.
fn open_addresses(include_loopback: bool) -> Vec<(String, IpAddr)> {
    let routed = routed_addresses();
    let mut all = physical_addresses(include_loopback);
    all.retain(|(_, ip)| is_public(*ip) || (include_loopback && ip.is_loopback()));
    all.sort_by_key(|(_, ip)| !routed.contains(&Some(*ip)));
    [false, true].iter().filter_map(|v6| all.iter().find(|(_, ip)| ip.is_ipv6() == *v6).cloned()).collect()
}

/// The host's own port as candidates, at the addresses it may be reached at.
pub(crate) fn listening_candidates() -> Vec<String> {
    let passive = |(_, ip)| Candidate { address: SocketAddr::new(ip, PORT), passive: true }.line();
    open_addresses(false).into_iter().map(passive).collect()
}

/// A socket bound to dial from, whose address the peer dials as this one dials the peer's.
pub(super) struct Opening {
    socket: TcpSocket,
    link: String,
    address: SocketAddr,
}

impl Opening {
    pub(super) fn all(include_loopback: bool) -> Vec<Self> {
        let open = |(link, ip): (String, IpAddr)| {
            let socket = bind(&link, SocketAddr::new(ip, 0))?;
            let address = socket.local_addr()?;
            Ok::<_, io::Error>(Opening { socket, link, address })
        };
        let opened = open_addresses(include_loopback).into_iter().map(open);
        opened.filter_map(|opening| opening.inspect_err(|error| log::warn!("no socket to dial from: {error}")).ok()).collect()
    }

    pub(super) fn candidate(&self) -> String {
        Candidate { address: self.address, passive: false }.line()
    }

    /// Dials `remote` until it is connected, which takes `remote` dialling back.
    async fn dial(self, remote: SocketAddr) -> io::Result<TcpStream> {
        let mut socket = self.socket;
        loop {
            match socket.connect(remote).await {
                Ok(tcp) => return Ok(tcp),
                Err(error) => log::debug!("dialling {remote} from {}: {error}", self.address),
            }
            tokio::time::sleep(Duration::from_millis(rand::random_range(REDIAL))).await;
            socket = bind(&self.link, self.address)?;
        }
    }
}

/// A socket at `address`, which `link` has, that leaves by it whatever holds the system's route.
fn bind(link: &str, address: SocketAddr) -> io::Result<TcpSocket> {
    let v6 = address.is_ipv6();
    let socket = if v6 { TcpSocket::new_v6()? } else { TcpSocket::new_v4()? };
    mark_screen_sharing(&socket);
    socket.bind(address)?;
    if !address.ip().is_loopback() {
        if let Some(index) = interfaces::index_of(link) {
            bind_interface(&socket, index, v6)?;
        }
        for exit in exits(v6) {
            if let Exit::Network(network) = exit
                && network.link == link
            {
                network.hold(&socket)?;
            }
        }
    }
    Ok(socket)
}

/// Dials every one of `openings` at the candidate of `remotes` that dials it back.
fn dial_back(openings: Vec<Opening>, remotes: &[Candidate]) -> JoinSet<io::Result<TcpStream>> {
    let mut dials = JoinSet::new();
    for opening in openings {
        let pairs = |remote: &&Candidate| !remote.passive && remote.address.is_ipv6() == opening.address.is_ipv6();
        if let Some(remote) = remotes.iter().find(pairs) {
            dials.spawn(opening.dial(remote.address));
        }
    }
    dials
}

/// The client's side: dials the host's candidates, and makes the first connection the host answers over a way of
/// `paths`, named `label`. Whether it did within `within`.
pub(super) async fn join(openings: Vec<Opening>, remotes: Vec<Candidate>, paths: Paths, label: String, within: Duration) -> bool {
    let mut dials = dial_back(openings, &remotes);
    for remote in remotes.iter().filter(|remote| remote.passive).map(|remote| remote.address) {
        for exit in exits(remote.is_ipv6()) {
            dials.spawn(async move { exit.tcp(remote).await });
        }
    }
    let first = async {
        while let Some(dialled) = dials.join_next().await {
            if let Ok(Ok(tcp)) = dialled
                && let Ok(true) = paths.add_tcp(tcp, label.clone()).await
            {
                return true;
            }
        }
        false
    };
    tokio::time::timeout(within, first).await.unwrap_or(false)
}

/// The host's side: dials the client's candidates back, and answers over each connection through `port` until
/// `listening` closes. The first connection's address, if there is one within `within`.
pub(super) async fn answer(
    openings: Vec<Opening>,
    remotes: Vec<Candidate>,
    port: Arc<Port>,
    listening: mpsc::Sender<Connection>,
    within: Duration,
) -> Option<SocketAddr> {
    let mut dials = dial_back(openings, &remotes);
    let first = async {
        while let Some(dialled) = dials.join_next().await {
            let Ok(Ok(tcp)) = dialled else { continue };
            let Ok(remote) = tcp.peer_addr() else { continue };
            log::info!("{remote} is connected over TCP, each end having dialled the other");
            tokio::spawn(async move { serve(tcp, remote, port, listening.closed()).await });
            return Some(remote);
        }
        None
    };
    tokio::time::timeout(within, first).await.ok().flatten()
}

/// Hands `port` what comes from the client at `from`, and answers it over the connection, until that ends, nothing came
/// for as long as a port remembers a way, or `ended`.
pub(super) async fn serve(tcp: TcpStream, from: SocketAddr, port: Arc<Port>, ended: impl Future<Output = ()>) {
    let (mut read, queue) = split(tcp);
    let way: Arc<dyn Reply> = Arc::new(TcpReply(queue));
    let deliver = async {
        while let Ok(Some(payload)) = tokio::time::timeout(FORGET, read_datagram(&mut read)).await {
            port.deliver(&way, Inbound { payload, from, to: None }).await;
        }
    };
    tokio::select! {
        () = deliver => {}
        () = ended => {}
    }
    port.close(from);
}

/// The connection's reading half, and the queue of the task that writes, which ends with the queue.
fn split(tcp: TcpStream) -> (BufReader<OwnedReadHalf>, mpsc::Sender<Bytes>) {
    let _ = tcp.set_nodelay(true);
    limit_unsent(&tcp);
    let (read, write) = tcp.into_split();
    let (queue, queued) = mpsc::channel(QUEUED);
    tokio::spawn(write_queued(write, queued));
    (BufReader::with_capacity(BATCH, read), queue)
}

/// Writes what is queued, as much at once as is there, until the queue is let go of or a write fails.
pub(super) async fn write_queued(mut to: impl AsyncWrite + Unpin, mut queued: mpsc::Receiver<Bytes>) {
    let mut batch = Vec::with_capacity(2 * BATCH);
    while let Some(first) = queued.recv().await {
        batch.clear();
        let mut next = Some(first);
        while let Some(message) = next {
            batch.extend_from_slice(&message);
            next = if batch.len() < BATCH { queued.try_recv().ok() } else { None };
        }
        if to.write_all(&batch).await.is_err() || to.flush().await.is_err() {
            return;
        }
    }
}

/// Queues `datagram` behind its length, or drops it while the queue is full.
fn enqueue(queue: &mpsc::Sender<Bytes>, datagram: &[u8]) {
    let framed = [&(datagram.len() as u16).to_be_bytes(), datagram].concat();
    let _ = queue.try_send(framed.into());
}

/// The next datagram; none once the connection ended, or carries something else.
async fn read_datagram(tcp: &mut BufReader<OwnedReadHalf>) -> Option<Bytes> {
    let length = tcp.read_u16().await.ok().filter(|length| *length <= MAX_UDP_PAYLOAD)?;
    let mut datagram = vec![0; length.into()];
    tcp.read_exact(&mut datagram).await.ok()?;
    Some(datagram.into())
}

/// A TCP connection as a client's way to the host.
struct TcpWay {
    remote: IpAddr,
    queue: mpsc::Sender<Bytes>,
    /// Until the way starts receiving.
    read: Mutex<Option<BufReader<OwnedReadHalf>>>,
}

impl Way for TcpWay {
    fn receive(self: Arc<Self>, sink: Sink) -> Option<JoinHandle<()>> {
        let mut read = self.read.lock().unwrap_or_else(PoisonError::into_inner).take()?;
        Some(tokio::spawn(async move {
            while let Some(datagram) = read_datagram(&mut read).await {
                if !sink.deliver(datagram).await {
                    return;
                }
            }
            sink.remove();
        }))
    }

    fn send(&self, datagram: &[u8]) {
        enqueue(&self.queue, datagram);
    }

    fn kind(&self) -> PathKind {
        PathKind::Tcp
    }

    fn remote(&self) -> IpAddr {
        self.remote
    }

    /// The host holds a socket for it, and lets go of one that nothing comes by.
    fn upkeep(&self) -> bool {
        true
    }
}

/// A TCP connection as a host's way back to the client.
struct TcpReply(mpsc::Sender<Bytes>);

impl Reply for TcpReply {
    fn reply(&self, _: SocketAddr, datagram: &[u8]) -> io::Result<()> {
        enqueue(&self.0, datagram);
        Ok(())
    }

    fn accepted(&self, connection: &mut Connection) {
        connection.set_path_kind(PathKind::Tcp);
    }
}

impl Paths {
    /// Adds a TCP connection to the host as a way. Whether the host answered over it.
    pub(super) async fn add_tcp(&self, tcp: TcpStream, label: String) -> io::Result<bool> {
        let remote = tcp.peer_addr()?;
        let key = format!("tcp {remote} from {}", tcp.local_addr()?);
        let (read, queue) = split(tcp);
        let way = TcpWay { remote: remote.ip(), queue, read: Mutex::new(Some(read)) };
        let id = self.add(key, label, Arc::new(way), false);
        Ok(self.probed(id).await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_are_read_as_they_are_written() {
        for (passive, ip) in [(true, "2408:8352::7"), (false, "203.0.113.5")] {
            let candidate = Candidate { address: SocketAddr::new(ip.parse().unwrap(), 5988), passive };
            assert_eq!(Candidate::parse(&candidate.line()), Some(candidate));
        }
        assert_eq!(Candidate::parse("candidate:1 1 udp 2130706431 192.168.1.20 61234 typ host"), None);
    }

    #[tokio::test]
    async fn an_opening_dials_from_its_own_address_until_it_is_let_in() {
        let opening = Opening::all(true).remove(0);
        let ours = opening.address;
        let refusing = std::net::TcpListener::bind((ours.ip(), 0)).unwrap();
        let remote = refusing.local_addr().unwrap();
        drop(refusing);
        let dialled = tokio::spawn(opening.dial(remote));
        tokio::time::sleep(Duration::from_millis(REDIAL.end * 2)).await;
        let listener = tokio::net::TcpListener::bind(remote).await.unwrap();
        let (_accepted, from) = listener.accept().await.unwrap();
        assert_eq!(from, ours);
        assert_eq!(dialled.await.unwrap().unwrap().peer_addr().unwrap(), remote);
    }

    /// A session over a connection to the host's port, until UDP answers.
    #[tokio::test]
    async fn a_session_over_tcp_moves_to_udp_once_it_answers() {
        use crate::identity::Identity;
        use crate::tls::{AcceptedKeys, client_config, server_config};
        use crate::transport::{Carrier, Listener};
        use crate::wire::{Channel, Frame};
        let control = |text: &'static str| Frame::new(Channel::Control, text).unwrap();
        let (host, client) = (Identity::generate().unwrap(), Identity::generate().unwrap());
        let config = Arc::new(server_config(&host, AcceptedKeys::only([client.key()])).unwrap());
        let mut listener = Listener::bind("127.0.0.1:0".parse().unwrap(), config).await.unwrap();
        let paths = Paths::new(client_config(&client, AcceptedKeys::only([host.key()])).unwrap()).unwrap();

        let listening = Candidate { address: listener.local_addr(), passive: true };
        assert!(join(Vec::new(), vec![listening], paths.clone(), "tcp".into(), Duration::from_secs(5)).await);
        let (accepted, connected) = tokio::join!(listener.accept(), paths.connect());
        let (mut accepted, connected) = (accepted.unwrap(), connected.unwrap());
        assert_eq!((accepted.path_kind(), connected.path_kind()), (PathKind::Tcp, PathKind::Tcp));
        assert_eq!(connected.carrier(), Carrier::Quic);
        connected.send(control("over TCP")).await.unwrap();
        assert_eq!(accepted.recv().await.unwrap(), control("over TCP"));

        paths.add_udp(listener.local_addr(), "udp".into(), PathKind::Punched, Exit::System, false).await.unwrap();
        paths.settled().await;
        connected.send(control("over UDP")).await.unwrap();
        assert_eq!(accepted.recv().await.unwrap(), control("over UDP"));
        assert_eq!(connected.path_kind(), PathKind::Punched);
    }

    #[tokio::test]
    async fn the_hosts_port_still_takes_the_stream_carrier() {
        use crate::identity::Identity;
        use crate::tls::{AcceptedKeys, client_config, server_config};
        use crate::transport::Listener;
        let (host, client) = (Identity::generate().unwrap(), Identity::generate().unwrap());
        let config = Arc::new(server_config(&host, AcceptedKeys::only([client.key()])).unwrap());
        let mut listener = Listener::bind("127.0.0.1:0".parse().unwrap(), config).await.unwrap();
        let config = client_config(&client, AcceptedKeys::only([host.key()])).unwrap();
        let address = listener.local_addr();
        let session = async {
            let handshake = super::super::stream::tcp_handshake(address, Exit::System, config).await?;
            handshake.finish().await
        };
        let (accepted, connected) = tokio::join!(listener.accept(), session);
        connected.unwrap();
        assert_eq!(accepted.unwrap().carrier(), super::super::Carrier::Stream);
    }
}
