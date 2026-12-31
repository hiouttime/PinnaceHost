//! The stream carrier: TLS over TCP or any tunnel's byte stream, the preamble, then frames, all on one stream.

use std::io;
use std::net::SocketAddr;
#[cfg(any(target_os = "macos", target_os = "ios"))]
use std::os::fd::AsRawFd;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::task::{Context, Poll, ready};

use rustls::pki_types::ServerName;
#[cfg(any(target_os = "macos", target_os = "ios"))]
use tokio::io::Interest;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf, ReadHalf, WriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio_rustls::{TlsAcceptor, TlsConnector, client};

use super::exits::Exit;
use super::{
    Accepted, Carrier, Connection, Error, HANDSHAKE_TIMEOUT, Handoff, Link, Port, Preamble, QUEUE, Received, Route,
    Sender, Tasks, UpdateRequest, UpdateStream, client_preamble, client_update_preamble, connection, host_preamble,
    read_frames, take_in, tcp, write_frame,
};
use crate::tls::{SERVER_NAME, check_alpn, peer_key};
use crate::wire::{Channel, Frame, Parts, Peer};

/// The send queues, most urgent first. A host sends control, blob, pong and bottle frames before audio, and audio
/// before video, so a reply or a picture never waits behind the video backlog. Files take what either end has left.
pub(super) struct Queues {
    link: Arc<Link>,
    /// The one pong waiting to go out, ahead of everything else.
    pong: watch::Sender<Option<Frame>>,
    urgent: mpsc::Sender<Frame>,
    audio: mpsc::Sender<Frame>,
    bulk: mpsc::Sender<Frame>,
    files: mpsc::Sender<Frame>,
}

impl Queues {
    pub(super) async fn send(&self, frame: Frame) -> Result<(), Error> {
        let queue = match frame.channel {
            Channel::Audio => &self.audio,
            Channel::Video => {
                self.link.video_in_flight.fetch_add(frame.payload.len(), Ordering::Relaxed);
                &self.bulk
            }
            Channel::File => &self.files,
            _ => &self.urgent,
        };
        queue.send(frame).await.map_err(|_| Error::Closed)
    }

    pub(super) fn pong(&self, pong: Frame) {
        self.pong.send_replace(Some(pong));
    }
}

struct QueueReceivers {
    pong: watch::Receiver<Option<Frame>>,
    urgent: mpsc::Receiver<Frame>,
    audio: mpsc::Receiver<Frame>,
    bulk: mpsc::Receiver<Frame>,
    files: mpsc::Receiver<Frame>,
}

/// Takes a client in over `io`, any byte stream from it, which came from `address`. How long the handshake may take is
/// the caller's to limit (`HANDSHAKE_TIMEOUT`, as a `Listener` does).
pub(super) async fn accept_stream<S>(io: S, address: SocketAddr, config: Arc<rustls::ServerConfig>) -> Result<Accepted, Error>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let tls = TlsAcceptor::from(config).accept(io).await?;
    let (_, session) = tls.get_ref();
    check_alpn(session.alpn_protocol())?;
    let key = peer_key(session.peer_certificates())?;
    let (mut reader, mut writer) = tokio::io::split(tls);
    match host_preamble(&mut reader, &mut writer).await? {
        Preamble::Session => Ok(Accepted::Session(start(reader, writer, key, address, Peer::Client))),
        Preamble::Update => Ok(Accepted::Update(UpdateRequest::from_stream(key, reader, writer))),
    }
}

/// A client's TLS session that has finished its handshake but not yet exchanged preambles.
pub(super) struct Handshake<S> {
    tls: client::TlsStream<S>,
    key: String,
    address: SocketAddr,
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send + 'static> Handshake<S> {
    pub(super) async fn finish(self) -> Result<Connection, Error> {
        let (mut reader, mut writer) = tokio::io::split(self.tls);
        client_preamble(&mut reader, &mut writer).await?;
        Ok(start(reader, writer, self.key, self.address, Peer::Host))
    }

    pub(super) async fn finish_update(self) -> Result<UpdateStream, Error> {
        let (mut reader, mut writer) = tokio::io::split(self.tls);
        client_update_preamble(&mut reader, &mut writer).await?;
        Ok(UpdateStream::new(self.key, reader, writer, None))
    }
}

/// The unsent bytes a connection may hold before its writer waits.
#[cfg(unix)]
const UNSENT_LIMIT: u32 = 32 * 1024;

/// A TCP connection that makes its writer wait while about `UNSENT_LIMIT` bytes are unsent. A deep send buffer would take
/// the video in and hide a slow link from `Sender::video_in_flight`, so the picture would queue behind it. Best effort: a
/// socket that refuses the limit keeps the kernel's own. Windows has none to set but SO_SNDBUF, which counts the bytes
/// under way too and would slow a fast link to a host far away, so there the system sizes the buffer.
pub(crate) struct ShallowTcp(TcpStream);

impl ShallowTcp {
    pub(crate) fn new(tcp: TcpStream) -> Self {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let _ = socket2::SockRef::from(&tcp).set_tcp_notsent_lowat(UNSENT_LIMIT);
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let _ = nix::sys::socket::setsockopt(tcp.as_raw_fd(), nix::sys::socket::sockopt::TcpNotSentLowAt, &UNSENT_LIMIT);
        ShallowTcp(tcp)
    }

    /// Waits until less than the limit is unsent. Linux refuses a write past it, but Apple's systems take that write, and
    /// only answer that the socket isn't writable when asked, which tokio doesn't do until a write was refused.
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    fn poll_room(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        use nix::poll::{PollFd, PollFlags, poll};
        loop {
            ready!(self.0.poll_write_ready(cx))?;
            let asked = self.0.try_io(Interest::WRITABLE, || {
                match poll(&mut [PollFd::new(self.0.as_raw_fd(), PollFlags::POLLOUT)], 0) {
                    Ok(0) => Err(io::ErrorKind::WouldBlock.into()),
                    _ => Ok(()),
                }
            });
            if asked.is_ok() {
                return Poll::Ready(Ok(()));
            }
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    fn poll_room(&self, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

impl AsyncRead for ShallowTcp {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buffer: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buffer)
    }
}

impl AsyncWrite for ShallowTcp {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
        ready!(self.poll_room(cx))?;
        Pin::new(&mut self.0).poll_write(cx, bytes)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        slices: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        ready!(self.poll_room(cx))?;
        Pin::new(&mut self.0).poll_write_vectored(cx, slices)
    }

    fn is_write_vectored(&self) -> bool {
        self.0.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

pub(super) async fn tcp_handshake(
    address: SocketAddr,
    exit: Exit,
    config: Arc<rustls::ClientConfig>,
) -> Result<Handshake<ShallowTcp>, Error> {
    let tcp = exit.tcp(address).await?;
    tcp.set_nodelay(true)?;
    tls_handshake(ShallowTcp::new(tcp), address, config).await
}

pub(super) async fn tls_handshake<S>(io: S, address: SocketAddr, config: Arc<rustls::ClientConfig>) -> Result<Handshake<S>, Error>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let name = ServerName::try_from(SERVER_NAME).map_err(|error| rustls::Error::General(error.to_string()))?;
    let tls = TlsConnector::from(config).connect(name, io).await?;
    let (_, session) = tls.get_ref();
    check_alpn(session.alpn_protocol())?;
    let key = peer_key(session.peer_certificates())?;
    Ok(Handshake { tls, key, address })
}

/// Serves TCP clients until the socket fails, closing on those that reached an address `port` ignores.
pub(super) async fn serve(listener: TcpListener, config: Arc<rustls::ServerConfig>, handoff: Handoff, port: Arc<Port>) {
    loop {
        let Ok((tcp, address)) = listener.accept().await else {
            continue;
        };
        if tcp.local_addr().is_ok_and(|local| port.ignores(local.ip())) || tcp.set_nodelay(true).is_err() {
            continue;
        }
        tokio::spawn(accept(tcp, address, config.clone(), handoff.clone(), port.clone()));
    }
}

/// Takes in one TCP client: a session of the stream carrier, or a way for the port's QUIC.
async fn accept(
    tcp: TcpStream,
    address: SocketAddr,
    config: Arc<rustls::ServerConfig>,
    handoff: Handoff,
    port: Arc<Port>,
) -> Result<(), Error> {
    let is_way = tokio::time::timeout(HANDSHAKE_TIMEOUT, tcp::is_way(&tcp))
        .await
        .map_err(|_| Error::HandshakeTimeout(HANDSHAKE_TIMEOUT))??;
    if is_way {
        tcp::serve(tcp, address, port, handoff.closed()).await;
        return Ok(());
    }
    take_in(accept_stream(ShallowTcp::new(tcp), address, config), handoff).await
}

fn start<S>(
    reader: ReadHalf<S>,
    writer: WriteHalf<S>,
    key: String,
    address: SocketAddr,
    peer: Peer,
) -> Connection
where
    S: AsyncRead + AsyncWrite + Send + 'static,
{
    let link = Link::new(peer);
    let (pong, pong_receiver) = watch::channel(None);
    let (urgent, urgent_receiver) = mpsc::channel(QUEUE);
    let (audio, audio_receiver) = mpsc::channel(QUEUE);
    let (bulk, bulk_receiver) = mpsc::channel(QUEUE);
    let (files, files_receiver) = mpsc::channel(QUEUE);
    let queues = Queues { link: link.clone(), pong, urgent, audio, bulk, files };
    let sender = Sender::new(Route::Stream(queues), link.clone());
    let queues = QueueReceivers {
        pong: pong_receiver,
        urgent: urgent_receiver,
        audio: audio_receiver,
        bulk: bulk_receiver,
        files: files_receiver,
    };
    let (frames, frames_receiver) = mpsc::channel(QUEUE);
    let task = tokio::spawn(run(reader, writer, queues, sender.clone(), frames, link));
    connection(Carrier::Stream, key, address, sender, frames_receiver, Tasks { handles: vec![task], quic: None })
}

/// Reads and writes in one task, so that when either side fails both halves drop and the stream closes.
async fn run<S>(
    reader: ReadHalf<S>,
    writer: WriteHalf<S>,
    queues: QueueReceivers,
    sender: Sender,
    frames: mpsc::Sender<Received>,
    link: Arc<Link>,
) where
    S: AsyncRead + AsyncWrite + Send + 'static,
{
    let error = tokio::select! {
        error = read_frames(reader, &sender, &frames) => error,
        error = write_frames(writer, queues, &link) => error,
    };
    let _ = frames.send(Err(error)).await;
}

/// Writes the queues out, most urgent first. A video packet goes out a part at a time (section 4), and the queues
/// ahead of it are looked at again before each part, so a reply or sound waits behind one part at most.
async fn write_frames<W: AsyncWrite + Unpin>(mut writer: W, mut queues: QueueReceivers, link: &Link) -> Error {
    let mut video = Parts::default();
    loop {
        let frame = tokio::select! {
            biased;
            Ok(()) = queues.pong.changed() => match queues.pong.borrow_and_update().clone() {
                Some(pong) => pong,
                None => continue,
            },
            Some(frame) = queues.urgent.recv() => frame,
            Some(frame) = queues.audio.recv() => frame,
            Some(part) = next_part(&mut video, &mut queues.bulk) => part,
            Some(frame) = queues.files.recv() => frame,
            else => return Error::Closed,
        };
        if let Err(error) = write_frame(&mut writer, &frame).await {
            return Error::Io(error);
        }
        if matches!(frame.channel, Channel::Video | Channel::VideoPart) {
            link.video_in_flight.fetch_sub(frame.payload.len(), Ordering::Relaxed);
        }
        let idle = video.is_empty()
            && !queues.pong.has_changed().unwrap_or(false)
            && queues.urgent.is_empty()
            && queues.audio.is_empty()
            && queues.bulk.is_empty()
            && queues.files.is_empty();
        if idle && let Err(error) = writer.flush().await {
            return Error::Io(error);
        }
    }
}

/// The next part of the video packet going out, or the first of the next packet once that one is done.
async fn next_part(video: &mut Parts, bulk: &mut mpsc::Receiver<Frame>) -> Option<Frame> {
    if let Some(part) = video.next() {
        return Some(part);
    }
    *video = bulk.recv().await?.into_parts();
    video.next()
}

#[cfg(all(test, any(target_os = "macos", target_os = "ios")))]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::io::AsyncReadExt;

    /// The reader stands for a slow link: what its end hasn't taken waits in the writer's kernel.
    #[tokio::test]
    async fn a_writer_waits_for_what_is_unsent_and_goes_on_once_it_is_sent() {
        const WRITE: usize = 16 * 1024;
        const TOTAL: usize = 256 * WRITE;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let near = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        let (mut far, _) = listener.accept().await.unwrap();
        let mut near = ShallowTcp::new(near);

        let mut taken = 0;
        while let Ok(written) = tokio::time::timeout(Duration::from_millis(200), near.write(&[0; WRITE])).await {
            taken += written.unwrap();
        }
        let arrived = far.peek(&mut vec![0; TOTAL]).await.unwrap();
        assert!(taken - arrived <= UNSENT_LIMIT as usize + WRITE, "{} bytes wait in the kernel", taken - arrived);

        let rest = tokio::spawn(async move { near.write_all(&vec![0; TOTAL - taken]).await });
        tokio::time::timeout(Duration::from_secs(10), far.read_exact(&mut vec![0; TOTAL])).await.unwrap().unwrap();
        rest.await.unwrap().unwrap();
    }
}
