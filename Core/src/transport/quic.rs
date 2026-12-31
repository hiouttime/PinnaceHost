//! Section 9: the QUIC carrier. The client's bidirectional control stream carries the preambles and every frame
//! except video, files, audio, pointer moves and scroll changes; each video packet takes a unidirectional stream from
//! its sender, the host's screen or the client's camera; the files an end sends share one more, which gets what the
//! others leave; audio, pointer moves that hold the same buttons, and scroll changes go as datagrams.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, LazyLock};
use std::sync::atomic::{AtomicU16, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use bytes::Bytes;
use quinn::crypto::rustls::{HandshakeData, QuicClientConfig, QuicServerConfig};
use quinn::congestion::BbrConfig;
use quinn::{AckFrequencyConfig, IdleTimeout, RecvStream, SendStream, TransportConfig, VarInt};
use rustls::pki_types::CertificateDer;
use tokio::sync::{Mutex, mpsc, watch};
use tokio::task::JoinSet;

use super::loss::{self, Counted};
use super::{
    Accepted, Carrier, Connection, Error, Handoff, Link, Port, Preamble, QUEUE, READ_AHEAD, Received, Sender, Tasks,
    UpdateRequest, UpdateStream, client_preamble, client_update_preamble, host_preamble, read_frames, take_in,
};
use crate::tls::{SERVER_NAME, check_alpn, peer_key};
use crate::wire::{
    self, Channel, DEAD_AFTER, Datagram, Frame, FrameDecoder, HEADER_LEN, MAX_DATAGRAM, MAX_PAYLOAD, Peer, is_newer,
};

const PROTOCOL_ERROR: u32 = 1;
const CONTROL_PRIORITY: i32 = 1;
const VIDEO_PRIORITY: i32 = 0;
const FILE_PRIORITY: i32 = -1;
const NO_BUTTONS: u16 = u16::MAX;

/// The buttons of a pointer event payload (section 8: kind 0x01, x and y as f32, then the buttons), without decoding
/// the rest. The carrier routes pointer moves on them; the apps encode and decode input themselves.
fn pointer_buttons(payload: &[u8]) -> Option<u8> {
    match payload {
        [0x01, .., buttons] if payload.len() == 10 => Some(*buttons),
        _ => None,
    }
}

/// Whether an input payload is a scroll's `changed` (section 8: kind 0x02, x, y, dx and dy as f32, then phase 1). It
/// carries the distance since the scroll began, so one lost is made up by the next, and none waits for a lost one.
fn is_scroll_change(payload: &[u8]) -> bool {
    matches!(payload, [0x02, .., 1] if payload.len() == 18)
}

/// Whether a video packet is a keyframe, and its sequence (section 7: a flags byte, then the sequence as u32), without
/// decoding the rest; the carrier orders pictures by them. `None` for a payload shorter than a packet's 13-byte header.
fn keyframe_and_sequence(payload: &[u8]) -> Option<(bool, u32)> {
    if payload.len() < 13 {
        return None;
    }
    Some((payload[0] == 1, u32::from_be_bytes([payload[1], payload[2], payload[3], payload[4]])))
}

static CLIENT_TRANSPORT: LazyLock<Arc<TransportConfig>> = LazyLock::new(|| build_transport(Peer::Host));
static HOST_TRANSPORT: LazyLock<Arc<TransportConfig>> = LazyLock::new(|| build_transport(Peer::Client));

/// A QUIC connection whose handshake finished, before the control stream is opened.
pub(super) struct Handshake {
    connection: quinn::Connection,
    key: String,
}

impl Handshake {
    pub(super) async fn finish(self) -> Result<Connection, Error> {
        let (mut send, mut recv) = self.connection.open_bi().await?;
        client_preamble(&mut recv, &mut send).await?;
        Ok(start(self.connection, send, recv, self.key, Peer::Host))
    }

    pub(super) async fn finish_update(self) -> Result<UpdateStream, Error> {
        let (mut send, mut recv) = self.connection.open_bi().await?;
        client_update_preamble(&mut recv, &mut send).await?;
        Ok(UpdateStream::new(self.key, recv, send, Some(self.connection)))
    }

    pub(super) fn key(&self) -> &str {
        &self.key
    }

    /// Whether the host still holds the connection.
    pub(super) fn is_open(&self) -> bool {
        self.connection.close_reason().is_none()
    }
}

/// The handshake with the host at `address`, as `endpoint` reaches it.
pub(super) async fn handshake(
    endpoint: quinn::Endpoint,
    address: SocketAddr,
    config: Arc<rustls::ClientConfig>,
) -> Result<Handshake, Error> {
    let crypto = QuicClientConfig::try_from(config).map_err(|error| Error::QuicConfig(error.to_string()))?;
    let mut client = quinn::ClientConfig::new(Arc::new(crypto));
    client.transport_config(transport(Peer::Host));
    let connection = endpoint.connect_with(client, address, SERVER_NAME)?.await?;
    let key = verified_key(&connection)?;
    Ok(Handshake { connection, key })
}

/// Whether a handshake failed because the host's key is not one the client accepts (`tls::AcceptedKeys`): rustls
/// ends it with the `access_denied` alert, which QUIC carries as a transport error.
pub(super) fn refused_key(error: &Error) -> bool {
    let refused = quinn::TransportErrorCode::crypto(rustls::AlertDescription::AccessDenied.into());
    matches!(error, Error::QuicConnection(quinn::ConnectionError::TransportError(error)) if error.code == refused)
}

pub(super) fn server_config(config: Arc<rustls::ServerConfig>) -> Result<quinn::ServerConfig, Error> {
    let crypto = QuicServerConfig::try_from(config).map_err(|error| Error::QuicConfig(error.to_string()))?;
    let mut server = quinn::ServerConfig::with_crypto(Arc::new(crypto));
    server.transport_config(transport(Peer::Client));
    Ok(server)
}

fn transport(peer: Peer) -> Arc<TransportConfig> {
    match peer {
        Peer::Host => Arc::clone(&CLIENT_TRANSPORT),
        Peer::Client => Arc::clone(&HOST_TRANSPORT),
    }
}

/// Bytes the connection may hold accepted but not yet acknowledged. At 40 Mbps over a 300 ms path the bandwidth-delay
/// product is 1.5 MB; 2 MiB covers it.
const SEND_WINDOW: u64 = 2 * 1024 * 1024;

/// Datagrams the connection may hold unsent. Audio is AAC-ELD at 128 kbps, about 160 bytes every 10 ms, so this is a
/// quarter second of sound. When it is full the oldest datagram goes, which is the one that would play late.
const DATAGRAM_BUFFER: usize = 4 * 1024;

/// The transport of the end that hears from `peer`. It allows the peer no stream the protocol doesn't have: a client
/// its one control stream, its camera's video streams and its files' one, a host its video streams, its files' one and
/// no bidirectional one. It paces with BBR: a relayed path from mainland China to Cloudflare loses a few percent of
/// packets at 200 ms or more each way, which Cubic takes for congestion and backs off to well under 1 Mbps.
///
/// It also asks the peer to acknowledge every tenth packet, or 10 ms after the last, instead of every other packet.
/// A phone receiving video otherwise sends an ACK for every two packets it gets. That is about 300 a second at 5 Mbps.
/// Each one is a system call, and over cellular each one is also a radio transmission. A packet that arrives out of
/// order is still acknowledged at once, so losses are found as quickly as before.
///
/// Streams of one priority go out in the order they were written to, not side by side; see `Route::send_video`.
fn build_transport(peer: Peer) -> Arc<TransportConfig> {
    let mut transport = TransportConfig::default();
    transport.max_idle_timeout(Some(IdleTimeout::from(VarInt::from_u32(DEAD_AFTER.as_millis() as u32))));
    transport.congestion_controller_factory(Arc::new(Counted(Arc::new(BbrConfig::default()))));
    transport.send_fairness(false);
    transport.send_window(SEND_WINDOW);
    transport.datagram_send_buffer_size(DATAGRAM_BUFFER);
    let mut acks = AckFrequencyConfig::default();
    acks.ack_eliciting_threshold(VarInt::from_u32(9)).max_ack_delay(Some(Duration::from_millis(10)));
    transport.ack_frequency_config(Some(acks));
    match peer {
        Peer::Client => {
            transport.max_concurrent_bidi_streams(VarInt::from_u32(1));
        }
        Peer::Host => {
            transport.max_concurrent_bidi_streams(VarInt::from_u32(0));
        }
    }
    Arc::new(transport)
}

fn verified_key(connection: &quinn::Connection) -> Result<String, Error> {
    let protocol = connection
        .handshake_data()
        .and_then(|data| data.downcast::<HandshakeData>().ok())
        .and_then(|data| data.protocol);
    check_alpn(protocol.as_deref())?;
    let certificates = connection
        .peer_identity()
        .and_then(|identity| identity.downcast::<Vec<CertificateDer<'static>>>().ok());
    Ok(peer_key(certificates.as_deref().map(Vec::as_slice))?)
}

/// Takes QUIC clients in until the endpoint closes or the listener that `connections` feeds does. A client whose
/// handshake came by one of `port`'s other ways is marked by that way before it is handed on.
pub(super) async fn serve(endpoint: quinn::Endpoint, handoff: Handoff, port: Arc<Port>) {
    loop {
        let incoming = tokio::select! {
            incoming = endpoint.accept() => incoming,
            () = handoff.closed() => None,
        };
        let Some(incoming) = incoming else { return };
        let way = port.way(incoming.remote_address());
        let handshake = async move {
            let mut accepted = accept(incoming).await?;
            if let (Some(way), Accepted::Session(connection)) = (way, &mut accepted) {
                way.accepted(connection);
            }
            Ok(accepted)
        };
        tokio::spawn(take_in(handshake, handoff.clone()));
    }
}

async fn accept(incoming: quinn::Incoming) -> Result<Accepted, Error> {
    let connection = incoming.await?;
    let key = verified_key(&connection)?;
    let (mut send, mut recv) = connection.accept_bi().await?;
    match host_preamble(&mut recv, &mut send).await? {
        Preamble::Session => Ok(Accepted::Session(start(connection, send, recv, key, Peer::Client))),
        Preamble::Update => Ok(Accepted::Update(UpdateRequest::from_quic(connection, key, send, recv))),
    }
}

fn start(
    connection: quinn::Connection,
    control: SendStream,
    recv: RecvStream,
    key: String,
    peer: Peer,
) -> Connection {
    let _ = control.set_priority(CONTROL_PRIORITY);
    let remote = connection.remote_address();
    let address = SocketAddr::new(remote.ip().to_canonical(), remote.port());
    let link = Link::new(peer);
    let (pong, pongs) = watch::channel(None);
    let route = Route {
        connection: connection.clone(),
        link: link.clone(),
        control: Mutex::new(control),
        files: Mutex::new(None),
        pong,
        audio_sequence: AtomicU32::new(0),
        input_sequence: AtomicU32::new(0),
        buttons: AtomicU16::new(NO_BUTTONS),
        keyframes: watch::Sender::new(0),
    };
    let sender = Sender::new(super::Route::Quic(route), link.clone());
    let (frames, frames_receiver) = mpsc::channel(QUEUE);
    let mut handles = vec![
        tokio::spawn(read_control(recv, sender.clone(), frames.clone(), connection.clone())),
        tokio::spawn(write_pongs(sender.clone(), pongs)),
        tokio::spawn(read_datagrams(connection.clone(), frames.clone(), link.clone())),
        tokio::spawn(read_streams(connection.clone(), frames, link)),
    ];
    // The host's end sends the screen, which is what losses hurt.
    if peer == Peer::Client {
        handles.push(tokio::spawn(loss::tell(connection.clone())));
    }
    let tasks = Tasks { handles, quic: Some(connection) };
    super::connection(Carrier::Quic, key, address, sender, frames_receiver, tasks)
}

pub(super) struct Route {
    connection: quinn::Connection,
    link: Arc<Link>,
    control: Mutex<SendStream>,
    /// Opened with the first file.
    files: Mutex<Option<SendStream>>,
    /// The one pong waiting for the control stream.
    pong: watch::Sender<Option<Frame>>,
    /// Count the datagrams sent on each channel: audio from either end, input from a client.
    audio_sequence: AtomicU32,
    input_sequence: AtomicU32,
    /// The buttons of the last pointer event sent, `NO_BUTTONS` before the first.
    buttons: AtomicU16,
    /// Counts keyframes sent; a video stream still open when it moves on is reset.
    keyframes: watch::Sender<u64>,
}

impl Route {
    pub(super) async fn send(&self, frame: Frame) -> Result<(), Error> {
        match frame.channel {
            Channel::Video => self.send_video(frame).await,
            Channel::File => self.send_file(frame).await,
            Channel::Audio => self.send_datagram(frame),
            Channel::Input
                if (self.holds_buttons(&frame.payload) || is_scroll_change(&frame.payload))
                    && self.fits(frame.payload.len()) =>
            {
                self.send_datagram(frame)
            }
            _ => self.send_control(frame).await,
        }
    }

    pub(super) fn pong(&self, pong: Frame) {
        self.pong.send_replace(Some(pong));
    }

    pub(super) fn rtt(&self) -> Duration {
        self.connection.rtt()
    }

    /// The round trip over the path's shortest so far, which a queue at a bottleneck on the path raises.
    pub(super) fn queue(&self) -> Duration {
        self.connection.rtt().saturating_sub(self.connection.min_rtt())
    }

    async fn send_control(&self, frame: Frame) -> Result<(), Error> {
        write(&mut *self.control.lock().await, frame).await
    }

    async fn send_file(&self, frame: Frame) -> Result<(), Error> {
        let mut files = self.files.lock().await;
        if files.is_none() {
            let stream = self.connection.open_uni().await?;
            let _ = stream.set_priority(FILE_PRIORITY);
            *files = Some(stream);
        }
        match &mut *files {
            Some(stream) => write(stream, frame).await,
            None => Err(Error::Closed),
        }
    }

    /// Whether `payload` is a pointer event with the same buttons as the pointer event before it. A button press or
    /// release must not be lost, so it goes on the control stream.
    fn holds_buttons(&self, payload: &[u8]) -> bool {
        let Some(buttons) = pointer_buttons(payload) else {
            return false;
        };
        self.buttons.swap(u16::from(buttons), Ordering::Relaxed) == u16::from(buttons)
    }

    fn datagram_limit(&self) -> usize {
        self.connection.max_datagram_size().unwrap_or(0).min(MAX_DATAGRAM)
    }

    fn fits(&self, payload_len: usize) -> bool {
        wire::DATAGRAM_HEADER_LEN + payload_len <= self.datagram_limit()
    }

    fn send_datagram(&self, frame: Frame) -> Result<(), Error> {
        let counter = if frame.channel == Channel::Input { &self.input_sequence } else { &self.audio_sequence };
        let sequence = counter.fetch_add(1, Ordering::Relaxed);
        let bytes = Datagram { channel: frame.channel, sequence, payload: frame.payload }.encode();
        if bytes.len() > self.datagram_limit() {
            return Err(Error::DatagramTooLarge(bytes.len()));
        }
        self.connection.send_datagram(bytes.into())?;
        Ok(())
    }

    /// Opens the packet's stream and returns; the packet is written in the background, as one `video` frame and
    /// never in parts. Pictures go out one after another (`send_fairness` is off), since the client puts them back in
    /// order anyway: sent side by side, a short picture would only wait there for the long one before it. A keyframe
    /// resets the streams of every picture before it still being sent.
    ///
    /// The packet counts as `Sender::video_in_flight` until the client has acknowledged all of it, or its stream is
    /// reset.
    async fn send_video(&self, frame: Frame) -> Result<(), Error> {
        if frame.payload.first() == Some(&1) {
            self.keyframes.send_modify(|count| *count += 1);
        }
        let link = self.link.clone();
        link.video_in_flight.fetch_add(frame.payload.len(), Ordering::Relaxed);
        let mut stream = self.connection.open_uni().await?;
        let _ = stream.set_priority(VIDEO_PRIORITY);
        let mut replaced = self.keyframes.subscribe();
        tokio::spawn(async move {
            let (header, payload) = frame.wire();
            let mut chunks = [Bytes::copy_from_slice(&header), payload];
            let delivered = stream.stopped();
            let write = async {
                stream.write_all_chunks(&mut chunks).await.ok()?;
                stream.finish().ok()
            };
            let written = tokio::select! {
                written = write => written.is_some(),
                _ = replaced.changed() => false,
            };
            let reset = !written
                || tokio::select! {
                    _ = delivered => false,
                    changed = replaced.changed() => changed.is_ok(),
                };
            link.video_in_flight.fetch_sub(frame.payload.len(), Ordering::Relaxed);
            if reset {
                let _ = stream.reset(VarInt::from_u32(0));
            }
        });
        Ok(())
    }
}

async fn write(stream: &mut SendStream, frame: Frame) -> Result<(), Error> {
    let (header, payload) = frame.wire();
    stream.write_all_chunks(&mut [Bytes::copy_from_slice(&header), payload]).await?;
    Ok(())
}

async fn read_control(
    recv: RecvStream,
    sender: Sender,
    frames: mpsc::Sender<Received>,
    connection: quinn::Connection,
) {
    let error = read_frames(recv, &sender, &frames).await;
    fail(&connection, &frames, error).await;
}

/// Writes the pong waiting to go out. The control stream's reader never writes one itself, so a peer that pings
/// without reading holds up only this.
async fn write_pongs(sender: Sender, mut pongs: watch::Receiver<Option<Frame>>) {
    while pongs.changed().await.is_ok() {
        let Some(pong) = pongs.borrow_and_update().clone() else {
            continue;
        };
        if sender.send(pong).await.is_err() {
            return;
        }
    }
}

/// Reports `error` and, for a protocol error, closes the connection: the reader closes (section 4).
async fn fail(connection: &quinn::Connection, frames: &mpsc::Sender<Received>, error: Error) {
    if error.is_protocol_error() {
        connection.close(VarInt::from_u32(PROTOCOL_ERROR), b"protocol error");
    }
    let _ = frames.send(Err(error)).await;
}

/// Reads the peer's unidirectional streams, each as it comes. Video packets are passed on in `sequence` order.
async fn read_streams(connection: quinn::Connection, frames: mpsc::Sender<Received>, link: Arc<Link>) {
    let mut readers = JoinSet::new();
    let mut order = VideoOrder::default();
    loop {
        let read = tokio::select! {
            stream = connection.accept_uni() => {
                let Ok(stream) = stream else {
                    return;
                };
                readers.spawn(read_stream(stream, frames.clone(), link.clone()));
                continue;
            }
            Some(read) = readers.join_next() => read,
        };
        let ready = match read {
            Ok(Some(Ok((frame, took)))) => order.take(frame, took),
            Ok(Some(Err(error))) => Err(error),
            // The peer reset a picture it no longer wants delivered or sends no more files, or the connection went away.
            Ok(None) | Err(_) => continue,
        };
        let ready = match ready {
            Ok(ready) => ready,
            Err(error) => return fail(&connection, &frames, Error::Wire(error)).await,
        };
        for (frame, took) in ready {
            if frames.send(Ok((frame, took, 0))).await.is_err() {
                return;
            }
        }
    }
}

/// One video stream's frame and how long it took from its first chunk to its end, or `None` if the stream was reset
/// before it ended. The stream that begins with a file's frame has the peer's files, which are passed on as they come.
async fn read_stream(
    mut stream: RecvStream,
    frames: mpsc::Sender<Received>,
    link: Arc<Link>,
) -> Option<Result<(Frame, Duration), wire::Error>> {
    let mut decoder = FrameDecoder::new(link.peer);
    let mut began = None;
    loop {
        match stream.read_chunk(READ_AHEAD, true).await {
            Ok(Some(chunk)) => {
                link.received.touch();
                decoder.push(&chunk.bytes);
                if began.is_none() && chunk.bytes.first() == Some(&(Channel::File as u8)) {
                    return read_files(stream, decoder, frames, link).await.map(Err);
                }
                began.get_or_insert_with(Instant::now);
                if decoder.pending() > HEADER_LEN + MAX_PAYLOAD {
                    return Some(Err(wire::Error::Oversize { channel: Channel::Video, length: decoder.pending() }));
                }
            }
            Ok(None) => break,
            Err(_) => return None,
        }
    }
    let took = began.map_or(Duration::ZERO, |began| began.elapsed());
    Some(decoder.only_frame().and_then(|frame| match frame.channel {
        Channel::Video => Ok((frame, took)),
        other => Err(wire::Error::UnexpectedChannel(other)),
    }))
}

/// Passes on the files' frames, `decoder` holding what came of them so far, until the stream ends or breaks a rule.
async fn read_files(
    mut stream: RecvStream,
    mut decoder: FrameDecoder,
    frames: mpsc::Sender<Received>,
    link: Arc<Link>,
) -> Option<wire::Error> {
    loop {
        match decoder.next_wire_frame() {
            Ok(Some(frame)) if frame.channel == Channel::File => frames.send(Ok((frame, Duration::ZERO, 0))).await.ok()?,
            Ok(Some(frame)) => return Some(wire::Error::UnexpectedChannel(frame.channel)),
            Ok(None) => {
                decoder.push(&stream.read_chunk(READ_AHEAD, true).await.ok()??.bytes);
                link.received.touch();
            }
            Err(error) => return Some(error),
        }
    }
}

/// Puts video packets back in `sequence` order: on QUIC each has its own stream, and a short picture finishes before
/// the long one sent ahead of it.
#[derive(Default)]
struct VideoOrder {
    /// The sequence of the picture to hand on next.
    next: u32,
    /// Pictures that finished before one sent ahead of them, and how many bytes they hold.
    held: HashMap<u32, (Frame, Duration)>,
    held_bytes: usize,
}

impl VideoOrder {
    /// Takes a packet that finished, and gives the packets that can be handed on now, in order. A keyframe ahead of
    /// the picture awaited is handed on at once: its sender reset the streams of the pictures before it, which will
    /// never finish, and nothing before a keyframe is of use after it. A peer whose pictures wait for one that never
    /// comes, and no keyframe after it, would have them held without end, so they may hold one packet's worth at most.
    fn take(&mut self, frame: Frame, took: Duration) -> Result<Vec<(Frame, Duration)>, wire::Error> {
        let (keyframe, sequence) =
            keyframe_and_sequence(&frame.payload).ok_or(wire::Error::Malformed(Channel::Video))?;
        if sequence != self.next {
            // Its turn has passed: a keyframe sent after it was handed on already.
            if !is_newer(sequence, self.next) {
                return Ok(Vec::new());
            }
            if !keyframe {
                self.held_bytes += frame.payload.len();
                if self.held_bytes > MAX_PAYLOAD {
                    return Err(wire::Error::Oversize { channel: Channel::Video, length: self.held_bytes });
                }
                self.held.insert(sequence, (frame, took));
                return Ok(Vec::new());
            }
            self.held.retain(|held, _| is_newer(*held, sequence));
            self.held_bytes = self.held.values().map(|(held, _)| held.payload.len()).sum();
        }
        self.next = sequence.wrapping_add(1);
        let mut ready = vec![(frame, took)];
        while let Some(held) = self.held.remove(&self.next) {
            self.held_bytes -= held.0.payload.len();
            ready.push(held);
            self.next = self.next.wrapping_add(1);
        }
        Ok(ready)
    }
}

/// Passes on the datagrams of the channels the peer sends them on, audio from either end and input from a client, each
/// channel in order, dropping any older than one already passed on there, and counting the sequence numbers skipped
/// before each as lost. A datagram on any other channel is a protocol error.
async fn read_datagrams(connection: quinn::Connection, frames: mpsc::Sender<Received>, link: Arc<Link>) {
    let mut last_audio = None;
    let mut last_input = None;
    while let Ok(bytes) = connection.read_datagram().await {
        let datagram = match Datagram::decode(bytes) {
            Ok(datagram)
                if datagram.channel == Channel::Audio || (datagram.channel == Channel::Input && link.peer == Peer::Client) =>
            {
                datagram
            }
            Ok(datagram) => {
                return fail(&connection, &frames, Error::Wire(wire::Error::UnexpectedChannel(datagram.channel))).await;
            }
            Err(error) => return fail(&connection, &frames, Error::Wire(error)).await,
        };
        link.received.touch();
        let last = if datagram.channel == Channel::Input { &mut last_input } else { &mut last_audio };
        let lost = match *last {
            Some(previous) if !is_newer(datagram.sequence, previous) => continue,
            Some(previous) => datagram.sequence.wrapping_sub(previous).wrapping_sub(1),
            None => 0,
        };
        *last = Some(datagram.sequence);
        if frames.send(Ok((datagram.into_frame(), Duration::ZERO, lost))).await.is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A video payload: the 13-byte header (flags, sequence, send time), then `units` bytes.
    fn video(keyframe: bool, sequence: u32, units: usize) -> Frame {
        let mut payload = vec![u8::from(keyframe)];
        payload.extend_from_slice(&sequence.to_be_bytes());
        payload.resize(13 + units, 0);
        Frame::new(Channel::Video, payload).unwrap()
    }

    fn picture(keyframe: bool, sequence: u32) -> Frame {
        video(keyframe, sequence, 8)
    }

    /// The sequences `order` hands on when the picture finishes.
    fn take(order: &mut VideoOrder, keyframe: bool, sequence: u32) -> Vec<u32> {
        let ready = order.take(picture(keyframe, sequence), Duration::ZERO).unwrap();
        ready.iter().map(|(frame, _)| keyframe_and_sequence(&frame.payload).unwrap().1).collect()
    }

    #[test]
    fn peeks_read_what_the_carrier_routes_by() {
        assert_eq!(pointer_buttons(&[0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0b101]), Some(0b101));
        assert_eq!(pointer_buttons(&[0x04, 0, 0, 0, 0, 0, 0, 0, 0, 0b101]), None);
        assert_eq!(pointer_buttons(&[0x01, 0]), None);
        let scroll = |phase| [[0x02].as_slice(), &[0; 16], &[phase]].concat();
        assert!(is_scroll_change(&scroll(1)));
        assert!(!is_scroll_change(&scroll(2)));
        assert!(!is_scroll_change(&[0x02, 1]));
        assert_eq!(keyframe_and_sequence(&picture(true, 7).payload), Some((true, 7)));
        assert_eq!(keyframe_and_sequence(&[1; 12]), None);
    }

    #[test]
    fn pictures_in_order_pass_straight_through() {
        let mut order = VideoOrder::default();
        assert_eq!(take(&mut order, true, 0), [0u32]);
        assert_eq!(take(&mut order, false, 1), [1u32]);
        assert_eq!(take(&mut order, false, 2), [2u32]);
    }

    #[test]
    fn pictures_that_finish_early_wait_their_turn() {
        let mut order = VideoOrder::default();
        assert_eq!(take(&mut order, false, 2), Vec::<u32>::new());
        assert_eq!(take(&mut order, false, 1), Vec::<u32>::new());
        assert_eq!(take(&mut order, true, 0), [0u32, 1, 2]);
        assert_eq!(take(&mut order, false, 4), Vec::<u32>::new());
        assert_eq!(take(&mut order, false, 3), [3u32, 4]);
    }

    #[test]
    fn a_keyframe_ahead_goes_at_once_and_drops_what_came_before_it() {
        let mut order = VideoOrder::default();
        assert_eq!(take(&mut order, true, 0), [0u32]);
        // 1 never finishes: its stream was reset when keyframe 4 went out.
        assert_eq!(take(&mut order, false, 2), Vec::<u32>::new());
        assert_eq!(take(&mut order, false, 5), Vec::<u32>::new());
        assert_eq!(take(&mut order, true, 4), [4u32, 5]);
        // 3 finished late after all, and 2 was dropped with it.
        assert_eq!(take(&mut order, false, 3), Vec::<u32>::new());
        assert_eq!(take(&mut order, false, 6), [6u32]);
        assert!(order.held.is_empty());
        assert_eq!(order.held_bytes, 0);
    }

    #[test]
    fn pictures_held_for_one_that_never_comes_may_hold_a_packets_worth() {
        let mut order = VideoOrder::default();
        // Each picture is a little over a quarter of a packet, with its unit's length and the header.
        let held = |sequence| video(false, sequence, MAX_PAYLOAD / 2 - 60);
        assert_eq!(order.take(held(1), Duration::ZERO), Ok(Vec::new()));
        assert_eq!(order.take(held(2), Duration::ZERO), Ok(Vec::new()));
        assert!(matches!(order.take(held(3), Duration::ZERO), Err(wire::Error::Oversize { .. })));
    }

    #[test]
    fn sequences_wrap() {
        let mut order = VideoOrder { next: u32::MAX, ..VideoOrder::default() };
        assert_eq!(take(&mut order, false, 0), Vec::<u32>::new());
        assert_eq!(take(&mut order, false, u32::MAX), [u32::MAX, 0]);
        assert_eq!(take(&mut order, false, 1), [1u32]);
    }

    #[test]
    fn a_video_frame_too_short_for_its_header_is_malformed() {
        let short = Frame::new(Channel::Video, vec![1u8; 12]).unwrap();
        assert_eq!(VideoOrder::default().take(short, Duration::ZERO), Err(wire::Error::Malformed(Channel::Video)));
    }
}
