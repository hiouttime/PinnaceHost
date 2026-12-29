//! The phone's end of a relay to a host: control messages both ways, video and sound in, and what came measured every
//! quarter second for the host's bitrate. The app keeps the device bridge (Xcode's tunnel) and the network monitor, and
//! reports the network with `RelayClient::path_changed`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use pinnace_protocol::video::units_fill;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::task::JoinHandle;

use super::mailbox::{Exchange, Mailbox};
use super::paths::{AfarHold, AfarProgress, HostPaths};
use super::{ClientError, NetworkLink, NetworkSnapshot, NetworkStatus, Route, StreamSample, network_link, rank};
use crate::codec::{
    AudioCodec, Blob, ControlRequest, ControlResponse, FileMessage, InputEvent, Integer, ReceiverReport, SessionPhase,
    TunnelMessage, VIDEO_HEADER_LEN, VideoCodec, VideoHeader, decode_blob, decode_file, decode_response, decode_tunnel,
};
use crate::{Carrier, Channel, Connection, Frame, PathKind, RUNTIME};

/// How often what came is measured and reported.
const REPORT_EVERY: Duration = Duration::from_millis(250);
/// Keyframe requests closer together than this while waiting through P-frames would only repeat the one already asked for.
const KEYFRAME_GAP: Duration = Duration::from_millis(500);
/// Floor between requests even after a keyframe arrived, so a stream of broken keyframes cannot spin faster than 10 Hz.
const KEYFRAME_MIN_GAP: Duration = Duration::from_millis(100);
/// Early QUIC video packets buffered at most if they overtake `sessionReady` on the control stream.
const EARLY_VIDEO_LIMIT: usize = 4;
/// A host's bitrate follows a second's worth of measurements.
const SAMPLE_MS: i64 = 1_000;
/// A frame has to be this big and take this long to tell the link's speed: a smaller or quicker one says little.
const SPEED_MIN_BYTES: usize = 16_000;
const SPEED_MIN_TOOK_US: i64 = 1_500;

static MADE: AtomicU64 = AtomicU64::new(0);
/// Times are microseconds from here. Only differences matter: the host's clock differs from this one by a constant.
static CLOCK: LazyLock<Instant> = LazyLock::new(Instant::now);

/// What the relay tells the app as it happens. Called from the relay's task, so each call should return quickly.
#[uniffi::export(with_foreign)]
pub trait RelayListener: Send + Sync {
    /// Negotiated codecs from `sessionReady`, guaranteed to arrive before any `video` or `audio` packet.
    fn codecs(&self, video: VideoCodec, audio: AudioCodec);
    /// Whether the host's video stream is HDR (BT.2020 HLG), announced by `quality`.
    fn hdr(&self, hdr: bool);
    /// A video packet as it arrived, its layout already checked.
    fn video(&self, payload: Vec<u8>);
    fn audio(&self, payload: Vec<u8>, lost: u32);
    fn tunnel(&self, message: TunnelMessage);
    /// The relay has ended, for the reason given. Nothing more comes after.
    fn ended(&self, error: ClientError);
}

/// What the relay tells a session that follows it.
pub(super) enum RelayNews {
    /// The connection is made, before the host says anything.
    Ready,
    Sample(StreamSample),
    Link(NetworkLink),
    Afar(AfarProgress),
    /// The host's took, kept or cancel for a file this device sends.
    File(FileMessage),
}

/// A connection to a host, kept by the relay: the first way the host answers over carries it, and it moves to better ways
/// from there. Control messages come through `receive_control`, blobs through `next_blob`.
#[derive(uniffi::Object)]
pub struct RelayClient {
    /// `None` for one that plays a script.
    paths: Option<Arc<HostPaths>>,
    client_key: String,
    commands: UnboundedSender<Command>,
    shared: Arc<Mutex<Shared>>,
    control: tokio::sync::Mutex<UnboundedReceiver<Result<ControlResponse, ClientError>>>,
    blobs: tokio::sync::Mutex<UnboundedReceiver<Blob>>,
}

/// What the getters read, written by the relay's task.
#[derive(Default)]
pub(super) struct Shared {
    connection: Option<Arc<Connection>>,
    pub peer_key: Option<String>,
    link: Option<NetworkLink>,
    pub failure: Option<ClientError>,
}

/// Everything the relay's task hears of, in the order it came: the app's calls, the connection's frames, and the dial's end.
pub(super) enum Command {
    Request(ControlRequest),
    Keyframe,
    Input(InputEvent),
    Video(Vec<u8>),
    Audio(Vec<u8>),
    File(FileMessage),
    Tunnel(TunnelMessage),
    SessionReady,
    Path(NetworkSnapshot),
    Follow(UnboundedSender<RelayNews>),
    Dialed(Result<Arc<Connection>, ClientError>),
    Received(Frame),
    Fail(ClientError),
}

#[uniffi::export]
impl RelayClient {
    /// Dials the host over `paths`. A status check goes without looking from afar, which `finds_afar` false says.
    #[uniffi::constructor]
    pub fn new(paths: Arc<HostPaths>, finds_afar: bool, listener: Arc<dyn RelayListener>) -> Arc<Self> {
        let _entered = RUNTIME.enter();
        let (commands, inbox) = mpsc::unbounded_channel();
        let (control_tx, control_rx) = mpsc::unbounded_channel();
        let (blobs_tx, blobs_rx) = mpsc::unbounded_channel();
        let shared = Arc::new(Mutex::new(Shared::default()));
        let kind = if finds_afar { "session" } else { "check" };
        let name = format!("{} {kind} {}", paths.name(), MADE.fetch_add(1, Ordering::Relaxed) + 1);
        let actor = Actor {
            paths: paths.clone(),
            finds_afar,
            listener,
            shared: shared.clone(),
            keyframes: Keyframes::default(),
            commands: commands.clone(),
            control: Some(control_tx),
            blobs: Some(blobs_tx),
            name,
            began: Instant::now(),
            afar_hold: finds_afar.then(|| paths.hold_afar()),
            dial: Some(tokio::spawn(dial_host(paths.clone(), finds_afar, commands.clone()))),
            exchange: Exchange::new({
                let commands = commands.clone();
                move |offer| drop(commands.send(Command::Request(offer)))
            }),
            improving: None,
            connection: None,
            outbox: None,
            news: None,
            path: None,
            best_rank: u8::MAX,
            link: None,
            told_stage: None,
            session_ready: false,
            codecs_ready: false,
            early_video: Vec::new(),
            held: Vec::new(),
            meter: Meter::new(now_us()),
            second_ms: 0,
            second_bytes: 0,
            second_frames: 0,
            closed: false,
        };
        tokio::spawn(run(actor, inbox));
        Arc::new(Self {
            client_key: paths.client_key(),
            paths: Some(paths),
            commands,
            shared,
            control: tokio::sync::Mutex::new(control_rx),
            blobs: tokio::sync::Mutex::new(blobs_rx),
        })
    }

    /// Sends a control request. A session's request made before the session is ready waits for it; any other goes out at once.
    pub fn send_request(&self, request: ControlRequest) {
        self.tell(Command::Request(request));
    }

    /// Asks the host for a keyframe, as when a picture couldn't be decoded; throttled so a run of undecodable P-frames
    /// asks once per [`KEYFRAME_GAP`] and retries automatically if the keyframe was lost. Ignored until the session is
    /// ready, as every session opens with a keyframe of its own.
    pub fn request_keyframe(&self) {
        self.tell(Command::Keyframe);
    }

    /// Sends an input event. Dropped until the session is ready, as the host has no screen to act on before then.
    pub fn send_input(&self, event: InputEvent) {
        self.tell(Command::Input(event));
    }

    /// Sends a picture from the phone's camera, laid out as the host reads it. Dropped until the session is ready.
    pub fn send_video(&self, payload: Vec<u8>) {
        self.tell(Command::Video(payload));
    }

    /// Sends a packet of the device's microphone, which the host asks for only once the session is ready. Dropped until it is.
    pub fn send_audio(&self, payload: Vec<u8>) {
        self.tell(Command::Audio(payload));
    }

    /// Sends a frame of the device bridge's tunnel, which the app sends only once the host has been asked for it.
    pub fn send_tunnel(&self, message: TunnelMessage) {
        self.tell(Command::Tunnel(message));
    }

    /// The phone's network as it is now, whenever the platform reports a change to it.
    pub fn path_changed(&self, path: NetworkSnapshot) {
        self.tell(Command::Path(path));
    }

    /// Ends the relay. The app calls this when it stops waiting on the relay, as cancelling a Swift task doesn't cancel the Rust call.
    pub fn close(&self) {
        self.tell(Command::Fail(ClientError::ConnectionClosed));
    }

    /// The next control message the host sent. Once the relay has ended, the error that ended it comes first, then
    /// `ConnectionClosed`.
    pub async fn receive_control(&self) -> Result<ControlResponse, ClientError> {
        self.control.lock().await.recv().await.unwrap_or(Err(ClientError::ConnectionClosed))
    }

    /// The next blob the host sent: the icons, the window and Touch Bar pictures, and the preview. `None` once the relay has ended.
    pub async fn next_blob(&self) -> Option<Blob> {
        self.blobs.lock().await.recv().await
    }

    /// The key the host presented, once connected.
    pub fn host_key(&self) -> Option<String> {
        lock(&self.shared).peer_key.clone()
    }

    /// How the connection reaches the host, once connected.
    pub fn link(&self) -> Option<NetworkLink> {
        lock(&self.shared).link
    }

    /// What the connection's packets travel over now, once connected.
    pub fn path_kind(&self) -> Option<PathKind> {
        lock(&self.shared).connection.as_ref().map(|connection| connection.path_kind())
    }

    /// What carries the connection, once connected: QUIC over the ways, or TLS over TCP to a saved address. A connection
    /// keeps its carrier.
    pub fn carrier(&self) -> Option<Carrier> {
        lock(&self.shared).connection.as_ref().map(|connection| connection.carrier())
    }

    /// The way the connection goes by now, once connected.
    pub fn route(&self) -> Option<Route> {
        if lock(&self.shared).connection.is_none() {
            return None;
        }
        self.paths.as_ref()?.route()
    }

    /// Why the relay ended, once it has.
    pub fn failure(&self) -> Option<ClientError> {
        lock(&self.shared).failure.clone()
    }
}

impl RelayClient {
    fn tell(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    /// Called once the host says the session is ready: input and reports go out from here, and what was held goes out in
    /// order.
    pub(super) fn mark_session_ready(&self) {
        self.tell(Command::SessionReady);
    }

    /// Sends a step of a file, once the session is ready.
    pub(super) fn send_file(&self, message: FileMessage) {
        self.tell(Command::File(message));
    }

    /// What the relay has to tell from here on, beginning with how far it has come.
    pub(super) fn follow(&self) -> UnboundedReceiver<RelayNews> {
        let (news, inbox) = mpsc::unbounded_channel();
        self.tell(Command::Follow(news));
        inbox
    }

    /// The key this device presents, which pairing proofs are tied to.
    pub(super) fn client_key(&self) -> String {
        self.client_key.clone()
    }

    /// A relay with no host behind it: what is sent goes to the first given, and what the host would say comes from the
    /// others.
    pub(super) fn scripted(
        host_key: String,
        client_key: String,
    ) -> (Arc<Self>, UnboundedReceiver<Command>, UnboundedSender<Result<ControlResponse, ClientError>>, UnboundedSender<Blob>) {
        let (commands, inbox) = mpsc::unbounded_channel();
        let (control_tx, control_rx) = mpsc::unbounded_channel();
        let (blobs_tx, blobs_rx) = mpsc::unbounded_channel();
        let relay = Self {
            paths: None,
            client_key,
            commands,
            shared: Arc::new(Mutex::new(Shared { peer_key: Some(host_key), ..Shared::default() })),
            control: tokio::sync::Mutex::new(control_rx),
            blobs: tokio::sync::Mutex::new(blobs_rx),
        };
        (Arc::new(relay), inbox, control_tx, blobs_tx)
    }
}

/// Dropping the last handle ends the relay, as dropping a connection closes it.
impl Drop for RelayClient {
    fn drop(&mut self) {
        self.close();
    }
}

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The relay's state, owned by its task. Every change to it happens there, in the order the commands came.
struct Actor {
    paths: Arc<HostPaths>,
    finds_afar: bool,
    listener: Arc<dyn RelayListener>,
    shared: Arc<Mutex<Shared>>,
    keyframes: Keyframes,
    commands: UnboundedSender<Command>,
    control: Option<UnboundedSender<Result<ControlResponse, ClientError>>>,
    blobs: Option<UnboundedSender<Blob>>,
    name: String,
    began: Instant,
    /// Keeps the look from afar going while the relay is open; dropped when it ends.
    afar_hold: Option<AfarHold>,
    /// The dial until it has connected or failed, and aborted if the relay ends first.
    dial: Option<JoinHandle<()>>,
    /// The look for a better way through the connection itself, while a session runs, and its offer under way.
    exchange: Arc<Exchange>,
    improving: Option<AbortOnDrop>,
    connection: Option<Arc<Connection>>,
    /// The queue the frames leave through, drained in order by one task. `None` until connected.
    outbox: Option<UnboundedSender<Frame>>,
    /// The session that follows the relay.
    news: Option<UnboundedSender<RelayNews>>,
    path: Option<NetworkSnapshot>,
    best_rank: u8,
    link: Option<NetworkLink>,
    told_stage: Option<AfarProgress>,
    session_ready: bool,
    codecs_ready: bool,
    early_video: Vec<Frame>,
    /// Requests only a session takes, made before it is ready; they go out, in order, once it is.
    held: Vec<Frame>,
    meter: Meter,
    second_ms: i64,
    second_bytes: i64,
    second_frames: i64,
    closed: bool,
}

async fn run(mut actor: Actor, mut inbox: UnboundedReceiver<Command>) {
    let mut reports = tokio::time::interval_at(tokio::time::Instant::now() + REPORT_EVERY, REPORT_EVERY);
    while !actor.closed {
        let due = actor.keyframes.due;
        tokio::select! {
            _ = reports.tick() => actor.report(),
            _ = tokio::time::sleep_until(due.unwrap_or_else(Instant::now).into()), if due.is_some() => actor.ask_keyframe(),
            Some(command) = inbox.recv() => actor.handle(command),
        }
    }
}

/// Dials the host and hands the connection, or the failure, to the relay's task. If the relay has ended by then, the
/// connection is dropped with the message, which closes it.
async fn dial_host(paths: Arc<HostPaths>, finds_afar: bool, commands: UnboundedSender<Command>) {
    let dialed = paths.connect(finds_afar).await;
    let _ = commands.send(Command::Dialed(dialed));
}

/// Sends the frames queued for the connection one after another, so they leave in the order they were queued.
async fn send_frames(connection: Arc<Connection>, mut frames: UnboundedReceiver<Frame>, commands: UnboundedSender<Command>) {
    while let Some(frame) = frames.recv().await {
        if let Err(error) = connection.send(frame).await {
            let _ = commands.send(Command::Fail(error.into()));
            return;
        }
    }
}

/// Passes what the connection receives to the relay's task, until the connection fails or the relay has ended.
async fn receive_frames(connection: Arc<Connection>, commands: UnboundedSender<Command>) {
    let error = loop {
        match connection.recv().await {
            Ok(frame) => {
                if commands.send(Command::Received(frame)).is_err() {
                    return;
                }
            }
            Err(error) => break error,
        }
    };
    let _ = commands.send(Command::Fail(error.into()));
}

impl Actor {
    fn handle(&mut self, command: Command) {
        match command {
            Command::Request(request) => self.request(request),
            Command::Keyframe => self.ask_keyframe(),
            Command::Input(event) => {
                if self.session_ready {
                    self.transmit(outgoing(Channel::Input, event.encode()));
                }
            }
            Command::Video(payload) => {
                if self.session_ready {
                    self.transmit(outgoing(Channel::Video, payload));
                }
            }
            Command::Audio(payload) => {
                if self.session_ready {
                    self.transmit(outgoing(Channel::Audio, payload));
                }
            }
            Command::File(message) => {
                if self.session_ready {
                    self.transmit(outgoing(Channel::File, message.encode()));
                }
            }
            Command::Tunnel(message) => self.transmit(outgoing(Channel::Tunnel, message.encode())),
            Command::SessionReady => self.mark_session_ready(),
            Command::Path(path) => self.path_changed(path),
            Command::Follow(news) => {
                self.news = Some(news);
                match self.link {
                    Some(link) => {
                        self.tell(RelayNews::Link(link));
                        self.tell(RelayNews::Ready);
                    }
                    None => self.tell_afar_stage(),
                }
            }
            Command::Dialed(Ok(connection)) => self.connected(connection),
            Command::Dialed(Err(error)) => self.fail(error),
            Command::Received(frame) => self.deliver(frame),
            Command::Fail(error) => self.fail(error),
        }
    }

    fn request(&mut self, request: ControlRequest) {
        let frame = outgoing(Channel::Control, request.encode());
        if !self.session_ready && request.phases() == [SessionPhase::Session] {
            self.held.push(frame);
            return;
        }
        self.transmit(frame);
    }

    fn ask_keyframe(&mut self) {
        if !self.session_ready || !self.keyframes.ask(Instant::now()) {
            return;
        }
        log::info!("{}: asking for a keyframe", self.name);
        self.request(ControlRequest::RequestKeyframe {});
    }

    fn tell(&self, news: RelayNews) {
        if let Some(session) = &self.news {
            let _ = session.send(news);
        }
    }

    fn mark_session_ready(&mut self) {
        self.session_ready = true;
        if let Some(connection) = &self.connection {
            connection.enter_session();
        }
        for frame in std::mem::take(&mut self.held) {
            self.transmit(frame);
        }
        if self.finds_afar {
            let through = Mailbox::connection(self.exchange.clone());
            self.improving = Some(AbortOnDrop(self.paths.improve(through)));
        }
    }

    fn connected(&mut self, connection: Arc<Connection>) {
        let active = self.paths.active();
        let (ip, label) = active.as_ref().map_or(("", ""), |active| (active.ip.as_str(), active.label.as_str()));
        let link = network_link(self.path.as_ref(), ip, label);
        self.best_rank = rank(self.paths.best());
        self.link = Some(link);
        log::info!(
            "{}: connected in {} ms by {label}, {:?}, {ip}",
            self.name,
            self.began.elapsed().as_millis(),
            connection.path_kind()
        );
        {
            let mut shared = lock(&self.shared);
            shared.connection = Some(connection.clone());
            shared.peer_key = Some(connection.peer_key());
            shared.link = Some(link);
        }
        let (outbox, frames) = mpsc::unbounded_channel();
        self.outbox = Some(outbox);
        tokio::spawn(send_frames(connection.clone(), frames, self.commands.clone()));
        tokio::spawn(receive_frames(connection.clone(), self.commands.clone()));
        self.connection = Some(connection);
        self.tell(RelayNews::Link(link));
        self.tell(RelayNews::Ready);
    }

    fn path_changed(&mut self, next: NetworkSnapshot) {
        // Another interface, or none, is another network. The addresses and routers that come in after it are still the
        // same one, and the link's estimated quality changes every few seconds.
        let switched = self.path.as_ref().is_some_and(|path| {
            path.status != next.status || path.interfaces.first() != next.interfaces.first()
        });
        let offline = next.status == NetworkStatus::Unsatisfied;
        if switched {
            log::info!("{}: network is now {next:?}", self.name);
            self.paths.network_changed();
        }
        self.path = Some(next);
        // With no network nothing can answer, which is said at once instead of waiting out every way.
        if offline {
            return self.fail(ClientError::Offline);
        }
        // A connection doesn't outlive the network it was made on. The app makes another.
        if switched && self.connection.is_some() {
            return self.fail(ClientError::NotResponding);
        }
        self.follow();
    }

    /// Looks at the way the connection goes by now, which the core changes as it finds better. The connection lives on, but
    /// what its data costs may have changed.
    fn follow(&mut self) {
        if self.connection.is_none() {
            return;
        }
        let best = self.paths.best();
        let best_rank = rank(best);
        if best_rank != self.best_rank {
            log::info!("{}: the best way is now {best:?}", self.name);
        }
        // The best way was lost, and a worse one or none carries the connection: something from afar may do better.
        if self.finds_afar && best_rank > self.best_rank {
            self.paths.search(true);
        }
        self.best_rank = best_rank;
        let Some(active) = self.paths.active() else { return };
        let link = network_link(self.path.as_ref(), &active.ip, &active.label);
        if self.link == Some(link) {
            return;
        }
        log::info!("{}: now goes by {}, {:?}, {}", self.name, active.label, active.kind, active.ip);
        self.link = Some(link);
        lock(&self.shared).link = Some(link);
        self.tell(RelayNews::Link(link));
    }

    /// Puts a frame on its way to the host, behind the frames already queued. Nothing goes out before connecting.
    fn transmit(&self, frame: Frame) {
        if let Some(outbox) = &self.outbox {
            let _ = outbox.send(frame);
        }
    }

    fn deliver(&mut self, frame: Frame) {
        self.meter.received(frame.payload.len());
        match frame.channel {
            Channel::Control => self.control(frame.payload),
            Channel::Video => self.video(frame),
            Channel::Audio => {
                if self.codecs_ready {
                    self.listener.audio(frame.payload, frame.lost);
                }
            }
            Channel::Blob => self.blob(frame.payload),
            Channel::Tunnel => self.tunnel(frame.payload),
            Channel::File => self.file(frame.payload),
            Channel::Ping | Channel::Pong | Channel::Bottle | Channel::Input | Channel::Report | Channel::VideoPart => {}
        }
    }

    fn control(&mut self, payload: Vec<u8>) {
        let Some(response) = decode_response(payload) else {
            return self.fail(ClientError::ProtocolViolation { detail: "Unreadable control message".to_owned() });
        };
        match &response {
            ControlResponse::Signal(signal) => return self.exchange.answered(signal),
            ControlResponse::SessionReady { video_codec, audio_codec, .. } if !self.codecs_ready => {
                self.codecs_ready = true;
                self.listener.codecs(*video_codec, *audio_codec);
                for frame in std::mem::take(&mut self.early_video) {
                    self.deliver_video(frame.payload);
                }
            }
            ControlResponse::Quality(quality) => self.listener.hdr(quality.hdr),
            _ => {}
        }
        if let Some(control) = &self.control {
            let _ = control.send(Ok(response));
        }
    }

    fn video(&mut self, frame: Frame) {
        let Some(sent_at) = video_sent_at(&frame.payload) else {
            return self.fail(ClientError::ProtocolViolation { detail: "Unreadable video packet".to_owned() });
        };
        self.meter.observe(sent_at, frame.payload.len(), i64::from(frame.took_us), now_us());
        self.second_frames += 1;
        if !self.codecs_ready {
            if frame.payload.first() == Some(&1) {
                self.early_video.clear();
            }
            if self.early_video.len() < EARLY_VIDEO_LIMIT {
                self.early_video.push(frame);
            }
            return;
        }
        self.deliver_video(frame.payload);
    }

    fn deliver_video(&mut self, payload: Vec<u8>) {
        if payload.first() == Some(&1) {
            self.keyframes.came();
        }
        self.listener.video(payload);
    }

    fn blob(&mut self, payload: Vec<u8>) {
        let Some(blob) = decode_blob(payload) else {
            return self.fail(ClientError::ProtocolViolation { detail: "Unreadable blob".to_owned() });
        };
        if let Some(blobs) = &self.blobs {
            let _ = blobs.send(blob);
        }
    }

    fn tunnel(&mut self, payload: Vec<u8>) {
        let Some(message) = decode_tunnel(payload) else {
            return self.fail(ClientError::ProtocolViolation { detail: "Unreadable tunnel frame".to_owned() });
        };
        self.listener.tunnel(message);
    }

    /// A host only receives files from this device, so it answers with took, kept and cancel alone.
    fn file(&mut self, payload: Vec<u8>) {
        match decode_file(payload) {
            Some(message @ (FileMessage::Took { .. } | FileMessage::Kept { .. } | FileMessage::Cancel { .. })) => {
                self.tell(RelayNews::File(message))
            }
            _ => self.fail(ClientError::ProtocolViolation { detail: "Unreadable file frame".to_owned() }),
        }
    }

    fn report(&mut self) {
        let Some(connection) = self.connection.clone() else {
            return self.tell_afar_stage();
        };
        self.follow();
        let report = self.meter.report(now_us());
        self.second_ms += report.milliseconds.0;
        self.second_bytes += report.bytes.0;
        if self.second_ms >= SAMPLE_MS {
            self.sample(&connection, report.queue_delay.0);
        }
        if self.session_ready {
            self.transmit(outgoing(Channel::Report, report.encode()));
        }
    }

    /// Tells the app how far the look from afar has come, when that has changed since last told.
    fn tell_afar_stage(&mut self) {
        let Some(progress) = self.paths.afar_stage() else { return };
        if self.told_stage.as_ref() == Some(&progress) {
            return;
        }
        self.told_stage = Some(progress.clone());
        self.tell(RelayNews::Afar(progress));
    }

    fn sample(&mut self, connection: &Connection, queue_delay: i64) {
        let round_trip = connection.rtt_ms();
        let path_kind = connection.path_kind();
        if self.session_ready {
            log::info!(
                "{}: {} kB in {} ms, {} frames, queue {queue_delay} ms, round trip {round_trip} ms, {path_kind:?}",
                self.name,
                self.second_bytes / 1000,
                self.second_ms,
                self.second_frames
            );
        }
        self.tell(RelayNews::Sample(StreamSample {
            bytes: Integer(self.second_bytes),
            milliseconds: Integer(self.second_ms),
            frames: Integer(self.second_frames),
            queue_delay: Integer(queue_delay),
            // The stream carrier reports a round trip of 0, which means none.
            round_trip: (round_trip > 0).then_some(Integer(i64::from(round_trip))),
            path_kind,
            route: self.paths.route(),
        }));
        self.second_ms = 0;
        self.second_bytes = 0;
        self.second_frames = 0;
    }

    /// Ends the relay once, for the reason given: the connection and the look from afar are let go, and the app is told.
    fn fail(&mut self, error: ClientError) {
        if self.closed {
            return;
        }
        match error {
            ClientError::ConnectionClosed => {
                log::info!("{}: closed after {} ms", self.name, self.began.elapsed().as_millis());
            }
            _ => log::error!("{}: ended after {} ms: {error}", self.name, self.began.elapsed().as_millis()),
        }
        self.closed = true;
        lock(&self.shared).failure = Some(error.clone());
        if let Some(dial) = self.dial.take() {
            dial.abort();
        }
        self.afar_hold = None;
        self.outbox = None;
        if let Some(connection) = &self.connection {
            connection.close();
        }
        if let Some(control) = self.control.take() {
            let _ = control.send(Err(error.clone()));
        }
        self.blobs = None;
        self.listener.ended(error);
    }
}

/// What a frame going out carries. Its timing fields are for frames that come in.
fn outgoing(channel: Channel, payload: Vec<u8>) -> Frame {
    Frame { channel, payload, took_us: 0, lost: 0 }
}

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

fn now_us() -> i64 {
    CLOCK.elapsed().as_micros() as i64
}

/// The send time in a video packet, when the packet is laid out as the host sends it: a header, then one or more units.
fn video_sent_at(payload: &[u8]) -> Option<i64> {
    let header = VideoHeader::decode(payload.get(..VIDEO_HEADER_LEN)?)?;
    units_fill(&payload[VIDEO_HEADER_LEN..]).then_some(header.sent_at as i64)
}

/// When the host is asked for a keyframe, so a run of pictures that can't be decoded asks only once per interval.
#[derive(Default)]
struct Keyframes {
    asked: Option<Instant>,
    /// Whether one came since the last was asked for. A request after that wants another, as a new surface does, and
    /// needn't wait out the interval for retries.
    arrived: bool,
    /// When a request held back goes out, unless a keyframe comes first.
    due: Option<Instant>,
}

impl Keyframes {
    /// Whether a request made at `now` goes out at once. One too soon after the last is held back if that one's keyframe
    /// already came: on a still screen no later picture would ask again. While that keyframe is still on its way it
    /// serves this request too, and asking twice would only load a slow link with another.
    fn ask(&mut self, now: Instant) -> bool {
        let gap = if self.arrived { KEYFRAME_MIN_GAP } else { KEYFRAME_GAP };
        if let Some(next) = self.asked.map(|asked| asked + gap).filter(|next| *next > now) {
            self.due = self.arrived.then_some(next);
            return false;
        }
        *self = Self { asked: Some(now), arrived: false, due: None };
        true
    }

    fn came(&mut self) {
        self.arrived = true;
        self.due = None;
    }
}

/// What the relay measures of the video that arrives, against the quickest arrival so far. A packet sent at `sent_at` that
/// took `took` µs from its first byte to its last arrived at `arrival`, all on this relay's clock.
struct Meter {
    /// The quickest arrival against its send time so far: the baseline a queue shows against. The host's and the phone's
    /// clocks differ by a constant, which this cancels out. It falls to a quicker arrival at once but climbs back at 1 ms
    /// a second: clocks drift far slower than that, while a queue is taken for the path only after as many seconds as it
    /// is milliseconds deep.
    baseline: Option<(i64, i64)>,
    start: i64,
    bytes: i64,
    quickest: Option<i64>,
    capacity: Option<i64>,
}

impl Meter {
    fn new(now: i64) -> Self {
        Self { baseline: None, start: now, bytes: 0, quickest: None, capacity: None }
    }

    fn received(&mut self, bytes: usize) {
        self.bytes += bytes as i64;
    }

    fn observe(&mut self, sent_at: i64, size: usize, took: i64, arrival: i64) {
        // Measured from the first byte, so a large frame's own time on the wire isn't taken for a queue.
        let delay = arrival - took - sent_at;
        let climbed = self.baseline.map_or(delay, |(base, at)| base + (arrival - at).max(0) / 1000);
        self.baseline = Some((delay.min(climbed), arrival));
        self.quickest = Some(self.quickest.map_or(delay, |quickest| quickest.min(delay)));
        if size < SPEED_MIN_BYTES || took < SPEED_MIN_TOOK_US {
            return;
        }
        let bits_per_second = (size * 8) as f64 / (took as f64 / 1_000_000.0);
        self.capacity = Some(self.capacity.unwrap_or(0).max(bits_per_second as i64));
    }

    /// Closes the interval at `now` into the report the host's bitrate follows, and starts the next interval.
    fn report(&mut self, now: i64) -> ReceiverReport {
        let baseline = self.baseline.map_or(0, |(delay, _)| delay);
        let queue_delay = self.quickest.map_or(0, |quickest| (quickest - baseline).max(0) / 1000);
        let report = ReceiverReport {
            bytes: Integer(self.bytes),
            milliseconds: Integer((now - self.start) / 1000),
            queue_delay: Integer(queue_delay),
            capacity: self.capacity.map(Integer),
        };
        self.start = now;
        self.bytes = 0;
        self.quickest = None;
        self.capacity = None;
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::PathChoice;
    use crate::client::check::Silent;
    use crate::client::paths::PathSources;
    use crate::codec::{DisplaySize, decode_request};
    use crate::{Identity, Listener, SavedAddress};

    #[test]
    fn units_must_fill_the_data_exactly() {
        assert!(units_fill(&[0, 0, 0, 2, 1, 2]));
        assert!(units_fill(&[0, 0, 0, 1, 9, 0, 0, 0, 1, 8]));
        assert!(!units_fill(&[]));
        assert!(!units_fill(&[0, 0, 0, 0]));
        assert!(!units_fill(&[0, 0, 0, 3, 1, 2]));
        assert!(!units_fill(&[0, 0, 0, 1, 9, 0]));
        assert!(!units_fill(&[0, 0, 1]));
    }

    #[test]
    fn video_needs_a_header_and_units() {
        let header = VideoHeader { keyframe: true, sequence: 7, sent_at: 42 }.encode();
        let packet = [header.clone(), vec![0, 0, 0, 1, 9]].concat();
        assert_eq!(video_sent_at(&packet), Some(42));
        assert_eq!(video_sent_at(&header), None);
        let mut bad_flags = packet.clone();
        bad_flags[0] = 2;
        assert_eq!(video_sent_at(&bad_flags), None);
    }

    #[test]
    fn a_run_of_undecodable_pictures_asks_once_per_interval() {
        let start = Instant::now();
        let mut keyframes = Keyframes::default();
        assert!(keyframes.ask(start));
        assert!(!keyframes.ask(start + Duration::from_millis(16)));
        assert!(!keyframes.ask(start + Duration::from_millis(499)));
        // The keyframe asked for is still on its way and serves these too.
        assert_eq!(keyframes.due, None);
        assert!(keyframes.ask(start + KEYFRAME_GAP));
    }

    #[test]
    fn a_request_right_after_a_keyframe_goes_out_later() {
        let start = Instant::now();
        let mut keyframes = Keyframes::default();
        assert!(keyframes.ask(start));
        keyframes.came();
        assert!(!keyframes.ask(start + Duration::from_millis(40)));
        assert_eq!(keyframes.due, Some(start + KEYFRAME_MIN_GAP));
        assert!(keyframes.ask(start + KEYFRAME_MIN_GAP));
        assert_eq!(keyframes.due, None);
    }

    #[test]
    fn a_keyframe_serves_the_request_held_back() {
        let start = Instant::now();
        let mut keyframes = Keyframes::default();
        assert!(keyframes.ask(start));
        keyframes.came();
        assert!(!keyframes.ask(start + Duration::from_millis(40)));
        keyframes.came();
        assert_eq!(keyframes.due, None);
    }

    /// On a still screen nothing comes after the keyframe to ask again, so the relay has to send the request by itself.
    #[tokio::test]
    async fn a_request_held_back_reaches_the_host() {
        let host = Identity::generate().unwrap();
        let listener = Listener::bind(host.clone(), 0).await.unwrap();
        let sources = PathSources {
            addresses: vec![SavedAddress { host: "localhost".into(), port: listener.port() }],
            tailscale: None,
            mailboxes: vec![],
            servers: vec![],
            choice: PathChoice::Automatic,
        };
        let paths = HostPaths::new(Identity::generate().unwrap(), Some(host.key()), sources).unwrap();
        let relay = RelayClient::new(paths, false, Arc::new(Silent));
        let connection = listener.accept().await.unwrap();
        let ready = ControlResponse::SessionReady {
            display: DisplaySize { width: Integer(100), height: Integer(200) },
            video_codec: VideoCodec::Hevc,
            audio_codec: AudioCodec::Opus,
            fixed_display: false,
        };
        connection.send(outgoing(Channel::Control, ready.encode())).await.unwrap();
        relay.receive_control().await.unwrap();
        relay.mark_session_ready();

        let keyframe = [VideoHeader { keyframe: true, sequence: 0, sent_at: 0 }.encode(), vec![0, 0, 0, 1, 9]].concat();
        relay.request_keyframe();
        relay.tell(Command::Received(outgoing(Channel::Video, keyframe)));
        relay.request_keyframe();

        let two_requests = async {
            let mut asked = 0;
            while asked < 2 {
                let frame = connection.recv().await.unwrap();
                if frame.channel == Channel::Control {
                    assert_eq!(decode_request(frame.payload), Some(ControlRequest::RequestKeyframe {}));
                    asked += 1;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(5), two_requests).await.expect("the second request goes out");
    }

    #[test]
    fn a_queue_shows_above_the_baseline() {
        let mut meter = Meter::new(0);
        meter.observe(0, 1_000, 0, 10_000);
        assert_eq!(meter.report(250_000).queue_delay.0, 0);
        // Delay 40 ms; the baseline has climbed 0.53 ms since the first arrival, to 10.53 ms.
        meter.observe(500_000, 1_000, 0, 540_000);
        assert_eq!(meter.report(500_000).queue_delay.0, 29);
    }

    #[test]
    fn capacity_comes_from_large_frames_that_took_a_while() {
        let mut meter = Meter::new(0);
        // 16 kB in 1.5 ms is 85 333 333 bit/s; the slower frame doesn't raise it.
        meter.observe(0, 16_000, 1_500, 2_000);
        meter.observe(0, 16_000, 3_000, 3_000);
        // Too small to tell, and too quick to tell.
        meter.observe(0, 15_999, 1_500, 4_000);
        meter.observe(0, 16_000, 1_499, 5_000);
        assert_eq!(meter.report(1_000_000).capacity.map(|capacity| capacity.0), Some(85_333_333));
        assert_eq!(meter.report(1_250_000).capacity, None);
    }

    #[test]
    fn report_counts_the_bytes_received() {
        let mut meter = Meter::new(0);
        meter.received(700);
        meter.received(300);
        assert_eq!(meter.report(250_000).bytes.0, 1_000);
    }
}
