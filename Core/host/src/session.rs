//! One connected device, from the preambles to the end, the same on every host: admission up to `hello` (section 6),
//! the phases a request may come in, who may operate the host, the limits on how long a connection may take, and the
//! order frames go out in. A platform brings what it shows and does, as a `Host` and the `Session`s it begins.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use pinnace_core::cloudflare::{self, Responder, SignalBody};
use pinnace_core::transport::{self, Connection};
use pinnace_core::wire::{Channel, Frame, UpdateStage};
use pinnace_protocol::codec::{
    AdmissionRequest, AdmissionResponse, AudioCodec, AuthenticationFailure, Blob, CameraWant, ControlRequest,
    ControlResponse, Controller, DisplaySize, Failure, FileMessage, HostInfo, HostUser, InputEvent,
    PairingAdvert, ReceiverReport, SessionOptions, SessionPhase, SessionRole, StageRequest, TunnelMessage, VideoCodec,
    VideoHeader, decode_file, decode_input, decode_receiver_report, decode_request, decode_tunnel, fits_pasteboard,
};
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::agents::{AgentHub, AgentPlatform, AgentReplySink};
use crate::{ADMISSION_TIMEOUT, Admission, CLOSING_TIMEOUT, Connections, Reply, Service, Step, Trust, request_name};

/// 100 ms of sound, which is no use later.
const AUDIO_QUEUE: usize = 10;
/// Two pictures at most wait here: the streamer holds off while the network is behind.
const VIDEO_QUEUE: usize = 2;

/// The clock a picture's `sent_at` is on (section 7).
static CLOCK: LazyLock<Instant> = LazyLock::new(Instant::now);

/// What every host has.
pub struct Common {
    /// This host's key, which the check of a pairing code is bound to.
    pub key: String,
    pub trust: Arc<Trust>,
    pub connections: Arc<Connections>,
    pub agents: Arc<AgentHub>,
}

impl Common {
    pub fn new(key: String, trust: Arc<Trust>, platform: Arc<dyn AgentPlatform>) -> Self {
        let connections = Arc::new(Connections::new());
        let agents = AgentHub::new(platform);
        agents.set_sender(connections.clone());
        Common { key, trust, connections, agents }
    }

    /// Whether a device other than the one with `except` (any device, for none) watches a coding agent's thread, which
    /// restarting the host would cut off.
    pub fn is_watched(&self, except: Option<&str>) -> bool {
        let watching = self.agents.watching_sessions();
        let connected = self.connections.connected();
        connected.iter().any(|device| watching.contains(&device.id) && device.key.as_deref() != except)
    }
}

/// A host's platform: what it says of itself, and the sessions it begins.
pub trait Host: Send + Sync + Sized + 'static {
    type Session: Session;

    fn common(&self) -> &Common;
    /// What `hello` tells the device with `key`.
    fn describe(&self, key: &str) -> impl Future<Output = HostInfo> + Send;
    /// Whose login password the host takes.
    fn user(&self) -> impl Future<Output = HostUser> + Send;
    /// Whose password unlocks the screen, while it is locked.
    fn locked(&self) -> impl Future<Output = Option<HostUser>> + Send;
    /// The host's screen as a JPEG, empty when there is none.
    fn preview(&self) -> impl Future<Output = Vec<u8>> + Send;
    /// Sends the launcher, then what of its pictures the device lacks (`missing_icons`), so that the list shows at once
    /// and fills in.
    fn launcher(&self, cached_icons: Vec<String>, reply: Reply) -> impl Future<Output = ()> + Send;
    /// Makes the display of a session and what it needs, without sending anything: `Session::started` comes after the
    /// device heard of it. When the device goes meanwhile, the session is ended as soon as it is made.
    fn begin(
        self: Arc<Self>,
        link: Link<<Self::Session as Session>::Event>,
        options: SessionOptions,
        role: SessionRole,
    ) -> impl Future<Output = Result<(Self::Session, Start), Failure>> + Send;
    /// Updates this host for the approved device with `key`, reporting each stage.
    fn update(&self, key: String, stages: mpsc::UnboundedSender<UpdateStage>) -> impl Future<Output = ()> + Send;

    /// Whether the unknown device with `key` is the owner's own, so it needs no code to pair, only the password.
    fn is_on_account(&self, _key: &str) -> impl Future<Output = bool> + Send {
        async { false }
    }
    /// Sends the icons of apps the agents name.
    fn icons(&self, _paths: Vec<String>, _reply: Reply) -> impl Future<Output = ()> + Send {
        async {}
    }
    /// Offers the host's developer tools to the device of a connection, which sent `advert`, or a newer one (section 8).
    fn bridge(&self, _bridge: Bridge, _advert: PairingAdvert) {}
    /// What a bridged device sends: never `open`.
    fn tunnel(&self, _id: u64, _message: TunnelMessage) {}
    /// The bridged connection `id` ended.
    fn unbridge(&self, _id: u64) {}
}

/// A connection that may carry the host's developer tools to its device.
#[derive(Clone)]
pub struct Bridge {
    pub id: u64,
    pub key: String,
    pub address: String,
    queue: mpsc::Sender<Frame>,
}

impl Bridge {
    /// Sends `message` after everything else, returning once it is on its way: false once the device has gone.
    pub async fn send(&self, message: TunnelMessage) -> bool {
        match Frame::new(Channel::Tunnel, message.encode()) {
            Ok(frame) => self.queue.send(frame).await.is_ok(),
            Err(_) => true,
        }
    }
}

/// A session as it runs on a platform. Requests only the operating one may send, and its input, come only while it
/// operates.
pub trait Session: Send + 'static {
    /// What the platform tells the session through its `Tell`.
    type Event: Send + 'static;

    /// The device heard the session's start.
    fn started(&mut self);
    /// `operating`: whether this session operates the host from now on. A new session starts out watching.
    fn operate(&mut self, operating: bool);
    fn request(&mut self, request: ControlRequest);
    fn input(&mut self, event: InputEvent);
    fn report(&mut self, report: ReceiverReport);
    fn event(&mut self, event: Self::Event);
    /// A packet of the device's microphone, which the host asked for, `lost` packets after the last one.
    fn microphone(&mut self, _packet: Vec<u8>, _lost: u32) {}
    /// A packet of the device's camera, which the host asked for.
    fn camera(&mut self, _packet: Vec<u8>) {}
    /// A step of a file the device sends: never one only a receiver takes.
    fn file(&mut self, _message: FileMessage) {}
    /// The session is over; `left` when the device left on purpose rather than dropping.
    fn end(self, left: bool);
}

/// What a session begins with, for `sessionReady` and `controller`.
pub struct Start {
    pub display: DisplaySize,
    pub video_codec: VideoCodec,
    pub audio_codec: AudioCodec,
    pub fixed_display: bool,
    pub controller: Controller,
}

/// What a platform's session has of its connection.
pub struct Link<E> {
    pub id: u64,
    /// The device's key, and its name as the host shows it.
    pub key: String,
    pub name: String,
    pub reply: Reply,
    pub tell: Tell<E>,
    pub media: Media,
    /// Whether the stage shows a window for the device, as `controller` tells; the platform keeps it.
    pub shows_window: Arc<AtomicBool>,
}

/// Where a session's sound and pictures go.
#[derive(Clone)]
pub struct Media {
    /// How the path is, for the bitrate to follow.
    pub path: transport::Sender,
    audio: mpsc::Sender<Frame>,
    video: mpsc::Sender<Frame>,
    /// The next picture's number: one count for the whole session (section 7), whichever encoder made it.
    sequence: Arc<AtomicU32>,
}

impl Media {
    /// Sends a packet of the host's sound, or drops it when the network is behind.
    pub fn send_audio(&self, packet: Vec<u8>) {
        if let Ok(frame) = Frame::new(Channel::Audio, packet) {
            let _ = self.audio.try_send(frame);
        }
    }

    /// Sends an encoded picture's units, waiting for room: false once the session is gone.
    pub fn send_video(&self, keyframe: bool, units: &[u8]) -> bool {
        self.video_frame(keyframe, units).is_some_and(|frame| self.video.blocking_send(frame).is_ok())
    }

    /// As `send_video`, unless two pictures wait already.
    pub fn try_send_video(&self, keyframe: bool, units: &[u8]) -> Result<(), TrySendError<()>> {
        let room = self.video.try_reserve()?;
        if let Some(frame) = self.video_frame(keyframe, units) {
            room.send(frame);
        }
        Ok(())
    }

    /// `None` for a picture past what the wire takes.
    fn video_frame(&self, keyframe: bool, units: &[u8]) -> Option<Frame> {
        let sequence = self.sequence.fetch_add(1, Ordering::Relaxed);
        let mut payload = VideoHeader { keyframe, sequence, sent_at: CLOCK.elapsed().as_micros() as u64 }.encode();
        payload.extend_from_slice(units);
        Frame::new(Channel::Video, payload).inspect_err(|error| log::error!("A picture isn't sent: {error}")).ok()
    }
}

/// What reaches a session from elsewhere on the host, in order, held until the device heard the session's start.
pub enum Told<E> {
    Event(E),
    Response(ControlResponse),
    Blob(Blob),
    Controller(Controller),
    Camera(Option<CameraWant>),
    Microphone(bool),
    Failed(Failure),
}

pub struct Tell<E>(mpsc::UnboundedSender<Told<E>>);

impl<E> Clone for Tell<E> {
    fn clone(&self) -> Self {
        Tell(self.0.clone())
    }
}

impl<E> Tell<E> {
    pub fn channel() -> (Self, mpsc::UnboundedReceiver<Told<E>>) {
        let (tell, told) = mpsc::unbounded_channel();
        (Tell(tell), told)
    }

    pub fn event(&self, event: E) {
        let _ = self.0.send(Told::Event(event));
    }

    /// Sends `response` to the device.
    pub fn response(&self, response: ControlResponse) {
        let _ = self.0.send(Told::Response(response));
    }

    pub fn blob(&self, blob: Blob) {
        let _ = self.0.send(Told::Blob(blob));
    }

    /// Asks the device for its camera's pictures, or no more of them.
    pub fn want_camera(&self, camera: Option<CameraWant>) {
        let _ = self.0.send(Told::Camera(camera));
    }

    /// Asks the device for its microphone's sound, or no more of it.
    pub fn want_microphone(&self, wanted: bool) {
        let _ = self.0.send(Told::Microphone(wanted));
    }

    pub fn controller(&self, controller: Controller) {
        let _ = self.0.send(Told::Controller(controller));
    }

    /// Ends the session, telling the device why.
    pub fn failed(&self, failure: Failure) {
        let _ = self.0.send(Told::Failed(failure));
    }
}

/// The coding agents' answers and news come this way, so that none gets between the messages of a session's start.
impl<E: Send> AgentReplySink for Tell<E> {
    fn control(&self, response: ControlResponse) {
        self.response(response);
    }

    fn blob(&self, blob: Blob) {
        Tell::blob(self, blob);
    }
}

type EventOf<H> = <<H as Host>::Session as Session>::Event;
type Begun<H> = JoinHandle<Result<(<H as Host>::Session, Start), Failure>>;
type Checking = Pin<Box<dyn Future<Output = Option<AuthenticationFailure>> + Send>>;

/// The platform's side of the connection.
enum Stage<H: Host> {
    /// Before `beginSession`.
    None,
    Starting { begun: Begun<H>, held: Vec<Told<EventOf<H>>> },
    Running { session: H::Session, operating: bool, captures: Captures },
}

/// What a session has of its device's own camera and microphone. What it sends of either before being asked is a protocol
/// error; once asked, some may still be on its way after the host stops wanting it.
#[derive(Default)]
struct Captures {
    camera: Option<CameraWant>,
    microphone: bool,
    asked_camera: bool,
    asked_microphone: bool,
}

impl Captures {
    fn wanted(&self) -> ControlResponse {
        ControlResponse::CaptureWanted { camera: self.camera.clone(), microphone: self.microphone }
    }
}

struct Driver<H: Host> {
    host: Arc<H>,
    id: u64,
    key: String,
    /// Where it connected from, without the port, which changes with every connection.
    address: String,
    admission: Admission,
    checking: Option<Checking>,
    stage: Stage<H>,
    path: transport::Sender,
    /// Whether it came over the owner's own Tailnet.
    on_tailnet: bool,
    reply: Reply,
    /// Answers the offers that come by the connection itself.
    responder: Arc<Responder>,
    media: Media,
    /// The queue behind every other, for the host's developer tools, and whether the device asked for them.
    tunnel: mpsc::Sender<Frame>,
    bridged: bool,
    tell: Tell<EventOf<H>>,
    shows_window: Arc<AtomicBool>,
    /// One launcher at a time: another asked for meanwhile gets that one.
    listing: Arc<AtomicBool>,
    began: Instant,
    /// When a refusal that closes the connection was queued: what the device sends after it is ignored, so a request
    /// already on its way doesn't cut it off.
    closing: Option<Instant>,
    stopped: bool,
    left: bool,
}

/// Runs connection `id` until it ends, or `kill` closes it to make room for a newer one.
pub async fn run<H: Host>(
    host: Arc<H>,
    responder: Arc<Responder>,
    mut connection: Connection,
    id: u64,
    mut kill: watch::Receiver<bool>,
) {
    let Common { key: host_key, trust, .. } = host.common();
    let (reply, control_queue) = Reply::channel();
    let (audio, audio_queue) = mpsc::channel(AUDIO_QUEUE);
    let (video, video_queue) = mpsc::channel(VIDEO_QUEUE);
    let (tunnel, tunnel_queue) = mpsc::channel(1);
    let path = connection.sender();
    let mut sending = tokio::spawn(send_frames(path.clone(), control_queue, audio_queue, video_queue, tunnel_queue));
    let (tell, mut told) = Tell::channel();
    let mut pairing = trust.subscribe_window();
    let mut ticks = tokio::time::interval(Duration::from_secs(1));

    let key = connection.peer_key().to_owned();
    let address = connection.address().ip().to_string();
    log::info!("Client {id} connected from {address} over {:?}, key {:.12}", connection.carrier(), key);
    let on_tailnet = connection.is_same_tailnet_user();
    let on_account = on_tailnet || !trust.is_approved(&key) && host.is_on_account(&key).await;
    let (admission, step) = Admission::begin(
        Arc::clone(trust),
        id,
        host_key.clone(),
        key.clone(),
        address.clone(),
        on_account,
    );
    let mut driver = Driver {
        id,
        key,
        address,
        admission,
        checking: None,
        stage: Stage::None,
        media: Media { path: path.clone(), audio, video, sequence: Arc::default() },
        path,
        on_tailnet,
        reply,
        responder,
        tunnel,
        bridged: false,
        tell,
        shows_window: Arc::default(),
        listing: Arc::default(),
        began: Instant::now(),
        closing: None,
        stopped: false,
        left: false,
        host,
    };
    driver.take(step).await;
    while !driver.stopped {
        tokio::select! {
            received = connection.recv_timed() => match received {
                Ok((frame, _, lost)) => driver.receive(frame, lost).await,
                Err(error) => {
                    log::info!("Client {id} ended: {error}");
                    driver.stopped = true;
                }
            },
            failure = async { driver.checking.as_mut().expect("checked by the guard").await },
                if driver.checking.is_some() => {
                driver.checking = None;
                let step = driver.admission.checked(failure);
                driver.take(step).await;
            }
            begun = async { driver.stage.begun().expect("checked by the guard").await },
                if driver.stage.begun().is_some() => {
                // A panic there has been logged by its thread already.
                let begun = begun.unwrap_or_else(|error| Err(Failure::Other { detail: error.to_string() }));
                driver.start(begun).await;
            }
            Some(told) = told.recv() => driver.told(told),
            _ = pairing.changed() => {
                if pairing.borrow_and_update().is_none() && let Some(step) = driver.admission.window_closed() {
                    driver.take(step).await;
                }
            }
            _ = ticks.tick() => driver.check_deadlines(),
            _ = &mut sending => driver.stopped = true,
            _ = kill.changed() => {
                log::info!("Client {id} closed to make room for newer ones");
                driver.stopped = true;
            }
        }
    }
    driver.stop().await;
    sending.abort();
}

/// Control goes first, so a video backlog never delays an answer, then sound, which is no use late; the picture goes ahead
/// of what is relayed for developer tools.
async fn send_frames(
    path: transport::Sender,
    mut control: mpsc::UnboundedReceiver<Frame>,
    mut audio: mpsc::Receiver<Frame>,
    mut video: mpsc::Receiver<Frame>,
    mut tunnel: mpsc::Receiver<Frame>,
) {
    loop {
        let frame = tokio::select! {
            biased;
            Some(frame) = control.recv() => frame,
            Some(frame) = audio.recv() => frame,
            Some(frame) = video.recv() => frame,
            Some(frame) = tunnel.recv() => frame,
            else => return,
        };
        if let Err(error) = path.send(frame).await {
            return log::info!("Send failed: {error}");
        }
    }
}

impl<H: Host> Stage<H> {
    fn begun(&mut self) -> Option<&mut Begun<H>> {
        match self {
            Stage::Starting { begun, .. } => Some(begun),
            _ => None,
        }
    }
}

impl<H: Host> Driver<H> {
    fn phase(&self) -> SessionPhase {
        match self.stage {
            _ if !self.admission.admitted() => SessionPhase::Admission,
            Stage::None => SessionPhase::Admitted,
            Stage::Starting { .. } => SessionPhase::Starting,
            Stage::Running { .. } => SessionPhase::Session,
        }
    }

    async fn receive(&mut self, frame: Frame, lost: u32) {
        if self.closing.is_some() {
            return;
        }
        let channel = frame.channel;
        let payload = Vec::from(frame.payload);
        match (channel, &mut self.stage) {
            (Channel::Control, _) => match decode_request(payload) {
                Some(request) => self.request(request).await,
                None => self.violation("an unreadable control message"),
            },
            (Channel::Pong | Channel::Bottle, _) => {}
            (Channel::Input, Stage::Running { session, operating, .. }) => match decode_input(payload) {
                Some(event) if *operating => session.input(event),
                Some(_) => {}
                None => self.violation("unreadable input"),
            },
            (Channel::Report, Stage::Running { session, .. }) => match decode_receiver_report(payload) {
                Some(report) => session.report(report),
                None => self.violation("an unreadable report"),
            },
            (Channel::Audio, Stage::Running { session, captures, .. }) if captures.asked_microphone && !payload.is_empty() => {
                session.microphone(payload, lost);
            }
            (Channel::Video, Stage::Running { session, captures, .. }) if captures.asked_camera => {
                session.camera(payload);
            }
            (Channel::File, Stage::Running { session, .. }) => match decode_file(payload) {
                None | Some(FileMessage::Took { .. } | FileMessage::Kept { .. }) => self.violation("an unreadable file step"),
                Some(message) => session.file(message),
            },
            // Only the host opens streams (section 8).
            (Channel::Tunnel, _) if self.bridged => match decode_tunnel(payload) {
                None | Some(TunnelMessage::Open { .. }) => self.violation("an unreadable tunnel message"),
                Some(message) => self.host.tunnel(self.id, message),
            },
            (other, _) => self.violation(&format!("a {other:?} frame in {:?}", self.phase())),
        }
    }

    fn violation(&mut self, what: &str) {
        log::error!("Protocol violation from client {}: {what}; closing", self.id);
        self.stopped = true;
    }

    async fn request(&mut self, request: ControlRequest) {
        if !request.phases().contains(&self.phase()) {
            return self.violation(&format!("{} in {:?}", request_name(&request), self.phase()));
        }
        // Pairing up to `hello`, and a client that no longer knows this host's key asking to pair again.
        if !self.admission.admitted() || matches!(request, ControlRequest::Admission(AdmissionRequest::RequestPairing {})) {
            let step = self.admission.handle(request);
            return self.take(step).await;
        }
        if request.operates() && matches!(self.stage, Stage::Running { operating: false, .. }) {
            return;
        }
        match request {
            ControlRequest::BeginSession { options, role } => self.begin(options, role),
            ControlRequest::FetchPreview {} => {
                let (host, reply) = (Arc::clone(&self.host), self.reply.clone());
                tokio::spawn(async move { reply.blob(Blob::Preview { jpeg: host.preview().await }) });
            }
            ControlRequest::Signal(signal) => self.signal(&signal),
            ControlRequest::Leave {} => {
                log::info!("Client {} left", self.id);
                self.left = true;
                self.stopped = true;
            }
            ControlRequest::Agent(command) => {
                let agents = Arc::clone(&self.host.common().agents);
                let (id, tell, reply) = (self.id, Arc::new(self.tell.clone()), self.reply.clone());
                let host = Arc::clone(&self.host);
                tokio::spawn(async move {
                    let icons = agents.handle(id, command, tell).await;
                    if !icons.is_empty() {
                        host.icons(icons, reply).await;
                    }
                });
            }
            ControlRequest::Stage(StageRequest::Launcher { cached_icons }) => self.launcher(cached_icons),
            ControlRequest::CaptureFailed { source, reason } => {
                log::info!("Client {} can't send its {source:?}: {reason:?}", self.id);
            }
            ControlRequest::SetPasteboard { text } if !fits_pasteboard(&text) => {}
            ControlRequest::BridgeDevice(advert) => {
                self.bridged = true;
                let bridge = Bridge {
                    id: self.id,
                    key: self.key.clone(),
                    address: self.address.clone(),
                    queue: self.tunnel.clone(),
                };
                self.host.bridge(bridge, advert);
            }
            request => {
                if let Stage::Running { session, .. } = &mut self.stage {
                    session.request(request);
                }
            }
        }
    }

    /// Answers an offer that came by the connection itself, as one from a mailbox.
    fn signal(&mut self, signal: &str) {
        let Ok(SignalBody::Offer(offer)) = serde_json::from_str(signal) else {
            return self.violation("an unreadable offer");
        };
        let reply = self.reply.clone();
        self.responder.answer(offer, self.key.clone(), "the connection".into(), move |answer| async move {
            let answer = serde_json::to_string(&SignalBody::Answer(answer));
            reply.control(ControlResponse::Signal(answer.map_err(|error| cloudflare::Error::Malformed(error.to_string()))?));
            Ok(())
        });
    }

    fn launcher(&self, cached_icons: Vec<String>) {
        if self.listing.swap(true, Ordering::Relaxed) {
            return;
        }
        let (host, reply, listing) = (Arc::clone(&self.host), self.reply.clone(), Arc::clone(&self.listing));
        tokio::spawn(async move {
            host.launcher(cached_icons, reply).await;
            listing.store(false, Ordering::Relaxed);
        });
    }

    /// Does what admission says to.
    async fn take(&mut self, step: Step) {
        match step {
            Step::Send(response) => self.reply.control(ControlResponse::Admission(response)),
            Step::AskPassword(confirmation) => {
                if let Some(confirmation) = confirmation {
                    self.reply.control(ControlResponse::Admission(confirmation));
                }
                let user = self.host.user().await;
                self.reply.control(ControlResponse::Admission(AdmissionResponse::PasswordRequired { user }));
            }
            Step::Check(checking) => self.checking = Some(checking),
            Step::Refuse(reason) => self.refuse(ControlResponse::Admission(AdmissionResponse::Failed { reason })),
            Step::LetIn => {
                self.path.admit();
                let common = self.host.common();
                common.connections.admitted(self.id, &self.key, self.tell.clone());
                if self.on_tailnet {
                    common.trust.seen_on(&self.key, Service::Tailscale);
                }
                self.reply.control(ControlResponse::Hello { host: self.host.describe(&self.key).await });
            }
            Step::Violation => self.stopped = true,
        }
    }

    fn begin(&mut self, options: SessionOptions, role: SessionRole) {
        log::info!("Client {} begins a session, {role:?}: {options:?}", self.id);
        let link = Link {
            id: self.id,
            key: self.key.clone(),
            name: self.host.common().trust.shown_name(&self.key),
            reply: self.reply.clone(),
            tell: self.tell.clone(),
            media: self.media.clone(),
            shows_window: Arc::clone(&self.shows_window),
        };
        let begun = tokio::spawn(Arc::clone(&self.host).begin(link, options, role));
        self.stage = Stage::Starting { begun, held: Vec::new() };
    }

    /// The platform made the session, or says why not. The device reads the handshake strictly in order, so what came
    /// for the session meanwhile waited for it.
    async fn start(&mut self, begun: Result<(H::Session, Start), Failure>) {
        let Stage::Starting { held, .. } = std::mem::replace(&mut self.stage, Stage::None) else { return };
        let (session, start) = match begun {
            Ok(begun) => begun,
            Err(failure) => return self.fail(failure),
        };
        let Start { display, video_codec, audio_codec, fixed_display, controller } = start;
        self.path.enter_session();
        self.stage = Stage::Running { session, operating: false, captures: Captures::default() };
        self.reply.control(ControlResponse::SessionReady { display, video_codec, audio_codec, fixed_display });
        self.reply.control(ControlResponse::Controller {
            controller: controller.clone(),
            shows_window: self.shows_window.load(Ordering::Relaxed),
        });
        self.reply.control(ControlResponse::ScreenLock { user: self.host.locked().await });
        if let Stage::Running { session, .. } = &mut self.stage {
            session.started();
        }
        self.operate(controller == Controller::You {});
        held.into_iter().for_each(|told| self.told(told));
    }

    fn told(&mut self, told: Told<EventOf<H>>) {
        match (&mut self.stage, told) {
            (Stage::Starting { held, .. }, told) => held.push(told),
            (Stage::Running { session, .. }, Told::Event(event)) => session.event(event),
            // A session that failed to start has sent its last message.
            (Stage::None, _) if self.closing.is_some() => {}
            (_, Told::Response(response)) => self.reply.control(response),
            (_, Told::Blob(blob)) => self.reply.blob(blob),
            (Stage::Running { captures, .. }, Told::Camera(camera)) => {
                captures.asked_camera |= camera.is_some();
                captures.camera = camera;
                self.reply.control(captures.wanted());
            }
            (Stage::Running { captures, .. }, Told::Microphone(wanted)) => {
                captures.asked_microphone |= wanted;
                captures.microphone = wanted;
                self.reply.control(captures.wanted());
            }
            (Stage::Running { .. }, Told::Controller(controller)) => self.controller(controller),
            (Stage::Running { .. }, Told::Failed(failure)) => self.fail(failure),
            (Stage::None, _) => {}
        }
    }

    fn controller(&mut self, controller: Controller) {
        let operates = controller == Controller::You {};
        let shows_window = self.shows_window.load(Ordering::Relaxed);
        self.reply.control(ControlResponse::Controller { controller, shows_window });
        self.operate(operates);
    }

    fn operate(&mut self, operates: bool) {
        if let Stage::Running { session, operating, .. } = &mut self.stage
            && std::mem::replace(operating, operates) != operates
        {
            session.operate(operates);
        }
    }

    fn fail(&mut self, failure: Failure) {
        log::error!("Client {}'s session failed: {failure:?}", self.id);
        self.refuse(ControlResponse::SessionFailed { failure });
    }

    /// Sends a message that ends the connection, which stays open for the device to take it, or until
    /// `CLOSING_TIMEOUT`: the core may drop frames it hasn't written when it is closed.
    fn refuse(&mut self, response: ControlResponse) {
        self.closing.get_or_insert_with(Instant::now);
        self.reply.control(response);
    }

    /// Ends a connection that outstays its closing limit, or that isn't let in within the admission limit. Silence is
    /// the core's to judge.
    fn check_deadlines(&mut self) {
        let outstayed = self.closing.is_some_and(|since| since.elapsed() >= CLOSING_TIMEOUT);
        let unadmitted = !self.admission.admitted() && self.began.elapsed() >= ADMISSION_TIMEOUT;
        self.stopped |= outstayed || unadmitted;
    }

    async fn stop(self) {
        self.admission.gone();
        let common = self.host.common();
        common.connections.finished(self.id);
        if self.bridged {
            self.host.unbridge(self.id);
        }
        common.agents.end_session(self.id).await;
        match self.stage {
            Stage::None => {}
            Stage::Starting { begun, .. } => {
                tokio::spawn(async move {
                    if let Ok(Ok((session, _))) = begun.await {
                        session.end(self.left);
                    }
                });
            }
            Stage::Running { session, .. } => session.end(self.left),
        }
        log::info!("Client {} closed", self.id);
    }
}
