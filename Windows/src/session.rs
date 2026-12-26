//! One connected client, from the preambles to the end: the Mac host's `RelaySession`, for a PC. The core carries the
//! connection: it answers pings, judges silence, and sends the preamble and the bottle. This takes what the phone sends,
//! walks it through admission and pairing (section 6), and runs its session: the screen out, input in.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use pinnace_core::wire::Channel;
use pinnace_protocol::codec::{
    AudioCodec, AuthenticationFailure, Blob, ControlRequest, ControlResponse, Controller, DisplayMode, Failure,
    HostFeature, HostInfo, HostPlatform, InputEvent, MacUser, MenuSource, RelayPhase as Phase, SessionOptions,
    SessionRole, ThreadAction, UnlockFailure, UnlockTarget, VideoCodec, decode_input, decode_receiver_report,
    decode_request,
};
use pinnace_ffi::{Connection, Frame};
use pinnace_host_common::agents::AgentReplySink;
use pinnace_host_common::{ADMISSION_TIMEOUT, Admission, CLOSING_TIMEOUT, Step, request_name, unserved};
use tokio::sync::{mpsc, watch};

struct SessionReplySink(mpsc::UnboundedSender<Frame>);

impl AgentReplySink for SessionReplySink {
    fn control(&self, response: ControlResponse) {
        let _ = self.0.send(control_frame(response));
    }
    fn blob(&self, blob: Blob) {
        let _ = self.0.send(Frame { channel: Channel::Blob, payload: blob.encode(), took_us: 0, lost: 0 });
    }
}

use crate::audio::Audio;
use crate::capture::Stage;
use crate::desk::{self, Desk};
use crate::input::Injector;
use crate::microphone::Microphone;
use crate::server::Host;
use crate::stream::{self, Streamer};
use crate::hub::{Joined, Told};

/// What finished off the session's own threads, back on its task.
enum Event {
    /// The password check admission started came back.
    Checked(Option<AuthenticationFailure>),
    /// The stage every session shows, and the video codec chosen for it: `None` when the phone offers none this PC
    /// encodes.
    StageReady { joined: Result<Joined, String>, video: Option<VideoCodec>, options: SessionOptions },
    /// What the hub tells every session: the stage moved or changed shape, or another phone operates the PC.
    Hub(Told),
    Preview(Vec<u8>),
    /// What the desktop or the launcher tells the phone.
    Tell(ControlResponse),
    Blob(Blob),
    /// The pointer's shape as PNG, whenever the screen says it changed.
    Pointer(Vec<u8>),
    /// An app started or stopped recording from the microphone, or a newer session took the microphone over.
    MicrophoneWanted(bool),
    StreamFailed(String),
    SendFailed,
}

struct Session {
    id: u64,
    host: Arc<Host>,
    connection: Arc<Connection>,
    peer_key: String,
    /// The phone's way through pairing up to `hello`, which the shared host walks it.
    admission: Admission,
    session_started: bool,
    /// Set once `sessionReady` is sent: the client reads the handshake strictly in order.
    session_ready: bool,
    /// When a refusal that closes the connection was queued: what the phone sends after it is ignored.
    closing_since: Option<Instant>,
    began: Instant,
    stopped: bool,
    /// The client sent `leave`, ending its session on purpose rather than losing its connection.
    left: bool,
    control: mpsc::UnboundedSender<Frame>,
    video: mpsc::Sender<Frame>,
    /// Video bytes queued here that the core hasn't taken yet.
    pending_video: Arc<AtomicUsize>,
    /// The next video packet's `sequence`, which counts on across the streamers a session starts one after another.
    video_sequence: Arc<AtomicU32>,
    events: mpsc::UnboundedSender<Event>,
    stage: Option<Stage>,
    observing: bool,
    /// A launcher answer is being put together; another `fetchLauncher` meanwhile gets that one.
    fetching_launcher: Arc<AtomicBool>,
    streamer: Option<Streamer>,
    injector: Option<Injector>,
    audio: Option<Audio>,
    microphone: Option<Microphone>,
    /// `hello` offered the microphone, as a loopback pair was there.
    offers_microphone: bool,
    /// `captureWanted` has asked for the microphone: before that the phone's sound is a protocol error.
    microphone_asked: bool,
    desk: Option<Desk>,
    /// The buttons the phone's pointer last held, to tell a press.
    buttons: u8,
    /// The pointer's shape as the screen last showed it, which the controller is sent (`Blob.cursor`).
    pointer: Option<Vec<u8>>,
    /// What the video was started with, to start it again on another stage.
    video_codec: Option<VideoCodec>,
    max_bitrate: i64,
    max_fps: i64,
    /// What the hub said before `sessionReady`, for the session to start with.
    held_stage: Option<(Stage, DisplayMode)>,
    held_controller: Option<Controller>,
}

pub async fn run(host: Arc<Host>, connection: Arc<Connection>, id: u64, mut kill: watch::Receiver<bool>) {
    let (frames_tx, mut frames) = mpsc::unbounded_channel();
    let (control, control_rx) = mpsc::unbounded_channel();
    // Two pictures at most wait here: the streamer holds off while the network is behind.
    let (video, video_rx) = mpsc::channel(2);
    let (events, mut events_rx) = mpsc::unbounded_channel();
    let pending_video = Arc::new(AtomicUsize::new(0));

    // Frames from the core, one at a time, in order. It ends the connection when the phone goes silent or breaks the
    // protocol, and `recv` then fails.
    let receiving = {
        let connection = Arc::clone(&connection);
        tokio::spawn(async move {
            loop {
                match connection.recv().await {
                    Ok(frame) => {
                        if frames_tx.send(frame).is_err() {
                            break;
                        }
                    }
                    Err(error) => {
                        log::info!("Client {id} ended: {error}");
                        break;
                    }
                }
            }
        })
    };
    let sending = tokio::spawn(send_frames(
        Arc::clone(&connection),
        control_rx,
        video_rx,
        Arc::clone(&pending_video),
        events.clone(),
    ));

    let peer_key = connection.peer_key();
    log::info!(
        "Client {id} connected from {} over {:?}, key {}",
        connection.peer_ip(),
        connection.carrier(),
        &peer_key[..12.min(peer_key.len())]
    );
    let mut pairing_open = host.trust.subscribe_open();
    let (admission, step) =
        Admission::begin(Arc::clone(&host.trust), id, host.key.clone(), peer_key.clone(), connection.peer_ip());
    let mut session = Session {
        id,
        peer_key,
        host: Arc::clone(&host),
        connection,
        admission,
        session_started: false,
        session_ready: false,
        closing_since: None,
        began: Instant::now(),
        stopped: false,
        left: false,
        control,
        video,
        pending_video,
        video_sequence: Arc::new(AtomicU32::new(0)),
        events,
        stage: None,
        observing: false,
        fetching_launcher: Arc::new(AtomicBool::new(false)),
        streamer: None,
        injector: None,
        audio: None,
        microphone: None,
        offers_microphone: false,
        microphone_asked: false,
        desk: None,
        buttons: 0,
        pointer: None,
        video_codec: None,
        max_bitrate: 0,
        max_fps: 60,
        held_stage: None,
        held_controller: None,
    };

    let mut deadlines = tokio::time::interval(Duration::from_secs(1));
    session.take(step);
    while !session.stopped {
        tokio::select! {
            frame = frames.recv() => match frame {
                Some(frame) => session.handle(frame),
                None => session.stopped = true,
            },
            Some(event) = events_rx.recv() => session.on_event(event),
            changed = pairing_open.changed() => {
                if changed.is_ok() && !*pairing_open.borrow_and_update() {
                    session.pairing_window_closed();
                }
            }
            _ = deadlines.tick() => session.check_deadlines(),
            _ = kill.changed() => {
                log::info!("Client {id} closed to make room for newer ones");
                session.stopped = true;
            }
        }
    }
    session.stop();
    receiving.abort();
    sending.abort();
    host.connections.finished(id);
}

/// Hands queued frames to the core one at a time, replies and pictures before video, so a reply never waits behind the
/// video backlog. The core takes each on as it is sent.
async fn send_frames(
    connection: Arc<Connection>,
    mut control: mpsc::UnboundedReceiver<Frame>,
    mut video: mpsc::Receiver<Frame>,
    pending_video: Arc<AtomicUsize>,
    events: mpsc::UnboundedSender<Event>,
) {
    loop {
        let (frame, is_video) = tokio::select! {
            biased;
            Some(frame) = control.recv() => (frame, false),
            Some(frame) = video.recv() => (frame, true),
            else => return,
        };
        let length = frame.payload.len();
        if let Err(error) = connection.send(frame).await {
            log::info!("Send failed: {error}");
            let _ = events.send(Event::SendFailed);
            return;
        }
        if is_video {
            pending_video.fetch_sub(length, Ordering::Relaxed);
        }
    }
}

impl Session {
    /// The phase the connection is in (section 6).
    fn phase(&self) -> Phase {
        match (self.admission.admitted(), self.session_ready, self.session_started) {
            (false, _, _) => Phase::Admission,
            (true, true, _) => Phase::Session,
            (true, false, true) => Phase::Starting,
            (true, false, false) => Phase::Admitted,
        }
    }

    fn handle(&mut self, frame: Frame) {
        match frame.channel {
            Channel::Control => match decode_request(frame.payload) {
                Some(request) => self.handle_control(request),
                None => self.unreadable("an unreadable control message"),
            },
            Channel::Input => {
                // Before `sessionReady` there is no screen to act on, so it is a protocol error (section 4).
                if !self.session_ready {
                    return self.unreadable("input before the session");
                }
                let Some(event) = decode_input(frame.payload) else { return self.unreadable("unreadable input") };
                match event {
                    InputEvent::Pointer { buttons, .. } => {
                        if buttons != 0 && self.buttons == 0 {
                            self.tell_desk(desk::Request::Clicked);
                        }
                        self.buttons = buttons;
                    }
                    InputEvent::Key { down: true, .. } => self.tell_desk(desk::Request::Acted),
                    _ => {}
                }
                if let Some(injector) = &self.injector {
                    injector.event(event);
                }
            }
            Channel::Report => {
                if !self.session_ready {
                    return self.unreadable("a report before the session");
                }
                let Some(report) = decode_receiver_report(frame.payload) else {
                    return self.unreadable("an unreadable report");
                };
                if let Some(streamer) = &self.streamer {
                    streamer.report(&report);
                }
            }
            // This host never asks for the camera, so the phone's video is a protocol error.
            Channel::Video => self.unreadable("camera video that wasn't asked for"),
            Channel::Audio => {
                if !self.microphone_asked {
                    return self.unreadable("microphone sound that wasn't asked for");
                }
                // Sound still on its way after a newer session took the microphone over is dropped.
                if let Some(microphone) = &self.microphone {
                    microphone.play(frame.payload, frame.lost);
                }
            }
            Channel::Pong | Channel::Bottle => {}
            other => self.unreadable(&format!("a {other:?} frame, which a phone never sends")),
        }
    }

    fn unreadable(&mut self, what: &str) {
        log::error!("Client {}: {what}; closing", self.id);
        self.stopped = true;
    }

    /// A request the phase or the order of the exchange doesn't allow: the connection ends. Only the case's name is
    /// logged, since an `authenticate` carries a password.
    fn violation(&mut self, request: &ControlRequest) {
        log::error!("Protocol violation from client {}: {} in {:?}", self.id, request_name(request), self.phase());
        self.stopped = true;
    }

    fn handle_control(&mut self, request: ControlRequest) {
        // Heard after a refusal went out: ignored, so a request already on its way doesn't cut the refusal off.
        if self.closing_since.is_some() {
            return;
        }
        if !request.phases().contains(&self.phase()) {
            return self.violation(&request);
        }
        // Pairing up to `hello`, and a phone that no longer knows this PC's key asking to pair again.
        if !self.admission.admitted() || matches!(request, ControlRequest::RequestPairing {}) {
            let step = self.admission.handle(request);
            return self.take(step);
        }
        match request {
            ControlRequest::BeginSession { options, role } => self.begin_session(options, role),
            ControlRequest::FetchPreview {} => {
                let events = self.events.clone();
                tokio::task::spawn_blocking(move || {
                    let _ = events.send(Event::Preview(crate::preview::jpeg().unwrap_or_default()));
                });
            }
            ControlRequest::ResizeDisplay(request) => {
                // Only the operating phone reshapes the stage, and every phone hears the new one. The PC's own monitor
                // keeps its size: the phone hears it as it is.
                let fps = self.max_fps.clamp(30, 240) as u32;
                if let Some(stage) = self.host.hub.resize(self.id, request, fps) {
                    self.send_control(ControlResponse::Display(stage.points()), false);
                }
            }
            ControlRequest::RequestKeyframe {} => {
                if let Some(streamer) = &self.streamer {
                    streamer.request_keyframe();
                }
            }
            // `frameSpread` paces a frame's packets across frame intervals, and `fitsContent` holds the bitrate back once
            // the picture looks right; this host sends each frame as it comes, at the bitrate the network allows.
            ControlRequest::SetStream(options) => {
                self.max_bitrate = options.max_bitrate.0;
                if let Some(streamer) = &self.streamer {
                    streamer.set_max_bitrate(options.max_bitrate.0);
                }
                if let Some(audio) = &self.audio {
                    audio.set_on(options.audio);
                }
                // A new frame rate needs a new encoder, so the stream starts over at it.
                if let Some(fps) = options.max_fps.map(|fps| fps.0).filter(|fps| *fps != self.max_fps) {
                    self.max_fps = fps;
                    if let (Some(streamer), Some(stage)) = (self.streamer.take(), self.stage) {
                        streamer.stop();
                        self.start_streaming(stage);
                    }
                }
            }
            ControlRequest::Text(text) => {
                if let (Some(injector), false) = (&self.injector, self.observing) {
                    injector.text(text);
                    self.tell_desk(desk::Request::Acted);
                }
            }
            // Every session hears who operates now, this one through `Told::Controller`.
            ControlRequest::TakeControl {} => self.host.hub.take_control(self.id),
            // The phone ends its session on purpose: no display is kept for it to come back to.
            ControlRequest::Leave {} => {
                log::info!("Client {} left", self.id);
                self.left = true;
                self.stopped = true;
            }
            ControlRequest::FetchLauncher { cached_icons } => self.fetch_launcher(cached_icons),
            ControlRequest::FetchMenuBar {} => self.tell_desk(desk::Request::FetchMenuBar),
            ControlRequest::FetchMenu { source: MenuSource::Bar { pid, index } } => {
                self.tell_desk(desk::Request::FetchMenu { pid, index: index.0.max(0) as usize })
            }
            // The item's path starts in its top-level menu; the desk's starts at the menu bar.
            ControlRequest::PressMenuItem { source: MenuSource::Bar { pid, index }, item } => {
                let path = std::iter::once(index).chain(item).map(|index| index.0.max(0) as usize).collect();
                self.tell_desk(desk::Request::PressMenuItem { pid, path })
            }
            ControlRequest::LeaveTextInput {} => self.tell_desk(desk::Request::LeaveTextInput),
            ControlRequest::OpenApp { path } => self.tell_desk(desk::Request::OpenApp(path)),
            ControlRequest::ShowWindow { id } => self.tell_desk(desk::Request::ShowWindow(id)),
            ControlRequest::CloseWindow { id } => self.tell_desk(desk::Request::CloseWindow(id)),
            ControlRequest::SetPasteboard { text } => {
                if !self.observing && text.len() <= crate::clipboard::MAX_TEXT {
                    tokio::task::spawn_blocking(move || {
                        if !crate::clipboard::set_text(&text) {
                            log::info!("The clipboard was busy: the phone's text isn't on it");
                        }
                    });
                }
            }
            // The lock screen takes the password only from the system service's process (`service`), which `hello`
            // offers `unlock` from; a UAC prompt shows on the phone as the rest of the screen does, to be answered there.
            // Otherwise the phone hears that nothing was typed: no prompt, or the screen as it is.
            ControlRequest::Unlock { target, password } => {
                if self.observing {
                    return;
                }
                let reply = match target {
                    UnlockTarget::Prompt => ControlResponse::UnlockFailed { reason: UnlockFailure::PromptGone },
                    UnlockTarget::Screen if crate::system::screen_locked() && crate::system::is_agent() => {
                        return self.unlock(password);
                    }
                    UnlockTarget::Screen if crate::system::screen_locked() => {
                        ControlResponse::ScreenLock { user: Some(self.user()) }
                    }
                    UnlockTarget::Screen => ControlResponse::ScreenLock { user: None },
                };
                self.send_control(reply, false);
            }
            ControlRequest::FetchThreads { provider } => {
                let (agents, reply) = (Arc::clone(&self.host.agents), Arc::new(SessionReplySink(self.control.clone())));
                tokio::spawn(async move {
                    agents.fetch_threads(provider.as_deref(), reply.as_ref()).await;
                });
            }
            ControlRequest::StartThread { provider, cwd } => {
                let (agents, reply) = (Arc::clone(&self.host.agents), Arc::new(SessionReplySink(self.control.clone())));
                tokio::spawn(async move {
                    agents.start_thread(&provider, cwd, reply.as_ref()).await;
                });
            }
            ControlRequest::FetchModels { provider } => {
                let (agents, reply) = (Arc::clone(&self.host.agents), Arc::new(SessionReplySink(self.control.clone())));
                tokio::spawn(async move {
                    agents.fetch_models(&provider, reply.as_ref()).await;
                });
            }
            ControlRequest::Thread { provider, id, action } => {
                let reply: Arc<dyn AgentReplySink> = Arc::new(SessionReplySink(self.control.clone()));
                let session_id = self.id.to_string();
                if matches!(action, ThreadAction::Watch {}) {
                    self.host.agents.watch(session_id, provider, id, reply);
                } else {
                    let agents = Arc::clone(&self.host.agents);
                    tokio::spawn(async move {
                        agents.thread_action(&session_id, &provider, &id, action, reply).await;
                    });
                }
            }
            ControlRequest::CaptureFailed { source, reason } => log::info!("Client {} can't send its {source:?}: {reason:?}", self.id),
            // A host with no relay for a phone's developer tools ignores it (section 8).
            ControlRequest::BridgeDevice(_) => {}
            // No Touch Bar or taskbar jump lists yet: a client doesn't ask for what `hello` doesn't list,
            // but one that does still hears an answer rather than waiting for one.
            other => {
                log::info!("Client {} asked for {}, which this host doesn't serve yet", self.id, request_name(&other));
                if let Some(reply) = unserved(other) {
                    self.send_control(reply, false);
                }
            }
        }
    }

    // MARK: Admission

    /// Does what admission says to.
    fn take(&mut self, step: Step) {
        match step {
            Step::Send(response) => self.send_control(response, false),
            Step::AskPassword(confirmation) => {
                self.send_control(confirmation, false);
                let user = self.user();
                self.send_control(ControlResponse::PasswordRequired { user }, false);
            }
            Step::Check(checking) => {
                let events = self.events.clone();
                tokio::spawn(async move {
                    let _ = events.send(Event::Checked(checking.await));
                });
            }
            Step::Refuse(reason) => self.refuse(ControlResponse::AuthenticationFailed { reason }),
            Step::LetIn => self.let_in(),
            Step::Violation => self.stopped = true,
        }
    }

    /// Says `hello`: from here on the phone may send the longer requests of a session, and no longer counts as a
    /// connection the host hasn't let in.
    fn let_in(&mut self) {
        self.connection.admit();
        self.host.connections.admitted(self.id, &self.peer_key);
        self.host.register_session(self.id, self.control.clone());
        self.offers_microphone = crate::microphone::available();
        let info = HostInfo {
            computer_name: self.host.computer_name.clone(),
            platform: HostPlatform::Windows,
            version: env!("CARGO_PKG_VERSION").to_owned(),
            features: features(self.offers_microphone),
            agent_providers: self.host.agents.installed_providers(),
            controller: self.host.hub.operating_name(&self.peer_key),
            locked: crate::system::screen_locked().then(|| self.user()),
            update: self.host.updater.available(),
            portholes: vec![],
        };
        self.send_control(ControlResponse::Hello { host: info }, false);
    }

    /// Ends a pairing still going in this connection, since its window closed. A phone whose password is being checked
    /// already finishes.
    fn pairing_window_closed(&mut self) {
        if let Some(step) = self.admission.window_closed() {
            self.take(step);
        }
    }

    /// Whose login password the PC takes.
    fn user(&self) -> MacUser {
        // The system service's host serves whoever is signed in at the console, which changes as people sign in and out.
        let name = if crate::system::is_agent() { crate::system::user_name() } else { self.host.user_name.clone() };
        MacUser { name, picture: None, computer_name: self.host.computer_name.clone() }
    }

    /// Checks `password` as the login password, then types it into the lock screen. The screen unlocking is the answer,
    /// which the desktop tells; a wrong or refused password is answered here.
    fn unlock(&mut self, password: String) {
        let (trust, key, events) = (Arc::clone(&self.host.trust), self.peer_key.clone(), self.events.clone());
        tokio::spawn(async move {
            match trust.check_unlock(&key, password).await {
                Ok(password) => {
                    log::info!("Unlocking the screen for {key}");
                    crate::input::type_into_lock_screen(password);
                }
                Err(reason) => {
                    let _ = events.send(Event::Tell(ControlResponse::UnlockFailed { reason }));
                }
            }
        });
    }

    // MARK: Session

    fn begin_session(&mut self, options: SessionOptions, role: SessionRole) {
        self.session_started = true;
        log::info!(
            "Client {} begins a session: {}x{} {:?} at {}, max {} bps, {} fps, video {:?}, audio {:?}, {:?}",
            self.id,
            options.display.size.width.0,
            options.display.size.height.0,
            options.display.mode,
            options.display.scale,
            options.stream.max_bitrate.0,
            options.stream.max_fps.map_or(60, |fps| fps.0),
            options.video_codecs,
            options.audio_codecs,
            role
        );
        // The video: HEVC or H.264 from the GPU, or H.264 from OpenH264 (`encode::choose_codec`, which tries the GPU's
        // encoders, so it runs off this task).
        let audio_known = options.audio_codecs.iter().any(|codec| matches!(codec, AudioCodec::Opus | AudioCodec::AacEld));
        let video_known = options.video_codecs.iter().any(|codec| matches!(codec, VideoCodec::Hevc | VideoCodec::H264));
        if !video_known || !audio_known {
            log::error!("Client {} decodes nothing this host encodes", self.id);
            return self.refuse(ControlResponse::SessionFailed { failure: Failure::UnsupportedCodecs {} });
        }
        let events = self.events.clone();
        let id = self.id;
        let hub = Arc::clone(&self.host.hub);
        let key = self.peer_key.clone();
        let name = self
            .host
            .trust
            .approved()
            .into_iter()
            .find(|device| device.key == self.peer_key)
            .map_or_else(|| "Another device".to_owned(), |device| device.shown_name().to_owned());
        let fps = options.stream.max_fps.map_or(60, |fps| fps.0).clamp(30, 240) as u32;
        let operate = role == SessionRole::Control;
        let tell_events = self.events.clone();
        tokio::spawn(async move {
            let tell = Box::new(move |told| {
                let _ = tell_events.send(Event::Hub(told));
            });
            let joined = hub.join(id, &key, &name, options.display, fps, operate, tell).await;
            let codecs = options.video_codecs.clone();
            let video = tokio::task::spawn_blocking(move || {
                let started = std::time::Instant::now();
                let video = crate::encode::choose_codec(&codecs);
                match &video {
                    Some((codec, encoder)) => log::info!(
                        "Client {id} gets {codec:?} from {encoder} (chosen in {} ms)",
                        started.elapsed().as_millis()
                    ),
                    None => log::error!("Client {id} offers no video codec this PC encodes: {codecs:?}"),
                }
                video.map(|(codec, _)| codec)
            })
            .await
            .ok()
            .flatten();
            let _ = events.send(Event::StageReady { joined, video, options });
        });
    }

    fn start_session(&mut self, joined: Joined, video_codec: VideoCodec, options: SessionOptions) {
        self.connection.enter_session();
        self.session_ready = true;
        // What changed since the hub answered came as `Told`s, which were held off until now.
        let (stage, mode) = self.held_stage.take().unwrap_or((joined.stage, joined.mode));
        let controller = self.held_controller.take().unwrap_or(joined.controller);
        self.stage = Some(stage);
        self.observing = controller != Controller::You {};
        let audio_codec =
            if options.audio_codecs.contains(&AudioCodec::Opus) { AudioCodec::Opus } else { AudioCodec::AacEld };
        self.send_control(
            ControlResponse::SessionReady { display: stage.points(), video_codec, audio_codec },
            false,
        );
        self.send_control(ControlResponse::Controller { controller, shows_window: false }, false);
        // Whether the screen is locked now; the desktop tells each change from here on.
        let user = crate::system::screen_locked().then(|| self.user());
        self.send_control(ControlResponse::ScreenLock { user }, false);
        if !self.observing {
            self.injector = Some(Injector::start(stage));
        }
        // The PC's sound, in Opus: AAC-ELD has no encoder on Windows, so a phone that takes only that gets none.
        if audio_codec == AudioCodec::Opus {
            self.audio = Some(Audio::start(options.stream.audio, self.control.clone()));
        }
        if self.offers_microphone {
            let events = self.events.clone();
            self.microphone = Some(Microphone::claim(move |wanted| {
                let _ = events.send(Event::MicrophoneWanted(wanted));
            }));
        }
        let events = self.events.clone();
        self.desk = Some(Desk::start(
            stage,
            mode,
            !self.observing,
            self.user(),
            Box::new(move |response| {
                let _ = events.send(Event::Tell(response));
            }),
        ));
        self.video_codec = Some(video_codec);
        self.max_bitrate = options.stream.max_bitrate.0;
        self.max_fps = options.stream.max_fps.map_or(60, |fps| fps.0);
        self.start_streaming(stage);
    }

    /// Streams `stage`'s pictures, as `sessionReady` said.
    fn start_streaming(&mut self, stage: Stage) {
        let Some(codec) = self.video_codec else { return };
        let events = self.events.clone();
        let control = self.control.clone();
        let shapes = self.events.clone();
        self.streamer = Some(stream::start(stream::Config {
            stage,
            codec,
            max_bitrate: self.max_bitrate,
            max_fps: self.max_fps,
            video: self.video.clone(),
            pending_video: Arc::clone(&self.pending_video),
            sequence: Arc::clone(&self.video_sequence),
            connection: Arc::clone(&self.connection),
            on_quality: Box::new(move |quality| {
                let _ = control.send(control_frame(ControlResponse::Quality(quality)));
            }),
            on_pointer: Box::new(move |png| {
                let _ = shapes.send(Event::Pointer(png));
            }),
            on_failure: Box::new(move |error| {
                let _ = events.send(Event::StreamFailed(error));
            }),
        }));
    }

    fn on_event(&mut self, event: Event) {
        if self.stopped {
            return;
        }
        match event {
            Event::Checked(failure) => {
                let step = self.admission.checked(failure);
                self.take(step);
            }
            Event::StageReady { joined: Ok(joined), video: Some(codec), options } => {
                self.start_session(joined, codec, options)
            }
            Event::Hub(told) => self.told(told),
            Event::StageReady { joined: Ok(_), video: None, .. } => {
                self.refuse(ControlResponse::SessionFailed { failure: Failure::UnsupportedCodecs {} });
            }
            Event::StageReady { joined: Err(error), .. } => {
                log::error!("No screen to stream for client {}: {error}", self.id);
                self.refuse(ControlResponse::SessionFailed { failure: Failure::Other { detail: error } });
            }
            Event::Preview(jpeg) => {
                if matches!(self.phase(), Phase::Admitted | Phase::Session) {
                    let payload = Blob::Preview { jpeg }.encode();
                    let _ = self.control.send(Frame { channel: Channel::Blob, payload, took_us: 0, lost: 0 });
                }
            }
            Event::Tell(response) => {
                if self.phase() == Phase::Session {
                    self.send_control(response, false);
                }
            }
            Event::Pointer(png) => {
                if self.pointer.as_ref() != Some(&png) {
                    self.pointer = Some(png);
                    self.send_pointer();
                }
            }
            Event::Blob(blob) => {
                if self.phase() == Phase::Session {
                    let _ = self.control.send(Frame { channel: Channel::Blob, payload: blob.encode(), took_us: 0, lost: 0 });
                }
            }
            Event::MicrophoneWanted(wanted) => {
                log::info!("Client {}'s microphone wanted: {wanted}", self.id);
                self.microphone_asked |= wanted;
                self.send_control(ControlResponse::CaptureWanted { camera: None, microphone: wanted }, false);
            }
            Event::StreamFailed(error) => {
                log::error!("Streaming to client {} failed: {error}", self.id);
                self.refuse(ControlResponse::SessionFailed { failure: Failure::Other { detail: error } });
            }
            Event::SendFailed => self.stopped = true,
        }
    }

    /// Ends a connection that outstays its closing limit, or that isn't let in within the admission limit. Silence is
    /// the core's to judge.
    fn check_deadlines(&mut self) {
        let now = Instant::now();
        if self.closing_since.is_some_and(|since| now.duration_since(since) >= CLOSING_TIMEOUT) {
            self.stopped = true;
        } else if self.phase() == Phase::Admission && now.duration_since(self.began) >= ADMISSION_TIMEOUT {
            log::info!("Client {} wasn't let in in time; closing", self.id);
            self.stopped = true;
        }
    }

    fn tell_desk(&self, request: desk::Request) {
        if let Some(desk) = &self.desk {
            desk.request(request);
        }
    }

    /// Streams, injects and places windows on `stage` from now on.
    fn move_stage(&mut self, stage: Stage) {
        self.stage = Some(stage);
        if let Some(streamer) = self.streamer.take() {
            streamer.stop();
        }
        if let Some(injector) = self.injector.take() {
            injector.stop();
            self.injector = Some(Injector::start(stage));
        }
        self.start_streaming(stage);
    }

    /// What the hub says: the stage moved or changed shape, or who operates the PC changed.
    fn told(&mut self, told: Told) {
        if self.phase() != Phase::Session {
            // Before `sessionReady`, kept for it: the phone reads the handshake strictly in order.
            match told {
                Told::Stage { stage, mode, .. } => self.held_stage = Some((stage, mode)),
                Told::Controller(controller) => self.held_controller = Some(controller),
                // Copied before the session was ready: the phone pastes what it has.
                Told::Pasteboard(_) => {}
            }
            return;
        }
        match told {
            Told::Stage { stage, mode, resized } => {
                if self.stage != Some(stage) {
                    self.move_stage(stage);
                }
                self.tell_desk(desk::Request::Restage(stage, mode));
                if resized {
                    self.send_control(ControlResponse::Display(stage.points()), false);
                }
            }
            Told::Controller(controller) => {
                let operating = controller == Controller::You {};
                if operating != !self.observing {
                    self.observing = !operating;
                    match (operating, self.injector.take(), self.stage) {
                        (true, _, Some(stage)) => self.injector = Some(Injector::start(stage)),
                        // Whatever it held is let go, so it isn't held under the new one's fingers.
                        (false, Some(injector), _) => injector.stop(),
                        _ => {}
                    }
                    self.tell_desk(desk::Request::Controlling(operating));
                    // One taking control hears the pointer's shape, which it was not sent while observing.
                    self.send_pointer();
                }
                let shows_window = self.desk.as_ref().is_some_and(Desk::shows_window);
                self.send_control(ControlResponse::Controller { controller, shows_window }, false);
            }
            Told::Pasteboard(text) => {
                if !self.observing {
                    self.send_control(ControlResponse::Pasteboard { text }, false);
                }
            }
        }
    }

    /// Answers `fetchLauncher`, on a thread of its own: the lists first, then the icons the phone doesn't have, then the
    /// windows' previews, which take longest.
    fn fetch_launcher(&self, cached_icons: Vec<String>) {
        if self.fetching_launcher.swap(true, Ordering::AcqRel) {
            return;
        }
        let fetching = Arc::clone(&self.fetching_launcher);
        let events = self.events.clone();
        let scale = self.stage.map_or(1.0, |stage| stage.scale);
        let id = self.id;
        let spawned = std::thread::Builder::new()
            .name("pinnace-launcher".into())
            .spawn(move || {
                use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
                // SAFETY: COM for this thread, undone at its end, after every object of it is gone.
                let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
                // In a closure of its own, so that leaving early still gets to undoing COM below.
                (|| {
                    let start = Instant::now();
                    let contents = crate::launcher::contents(scale);
                    log::info!(
                        "Launcher for client {id}: {} windows, {} pins, {} apps in {:?}",
                        contents.windows.len(),
                        contents.dock.len(),
                        contents.apps.len(),
                        start.elapsed()
                    );
                    let mut seen: std::collections::HashSet<String> = cached_icons.into_iter().collect();
                    let paths: Vec<String> = contents
                        .windows
                        .iter()
                        .filter_map(|window| window.app_path.clone())
                        .chain(contents.dock.iter().map(|app| app.path.clone()))
                        .chain(contents.apps.iter().map(|app| app.path.clone()))
                        .filter(|path| seen.insert(path.clone()))
                        .collect();
                    let windows: Vec<u32> = contents.windows.iter().map(|window| window.id).collect();
                    if events.send(Event::Tell(ControlResponse::Launcher { contents })).is_err() {
                        return;
                    }
                    let icons = paths.len();
                    for path in paths {
                        if let Some(png) = crate::launcher::icon_png(&path) {
                            if events.send(Event::Blob(Blob::AppIcon { path, png })).is_err() {
                                return;
                            }
                        }
                    }
                    log::info!("Launcher for client {id}: {icons} icons by {:?}", start.elapsed());
                    for window in windows {
                        if let Some(jpeg) = crate::launcher::thumbnail_jpeg(window) {
                            if events.send(Event::Blob(Blob::WindowThumbnail { id: window, jpeg })).is_err() {
                                return;
                            }
                        }
                    }
                    log::info!("Launcher for client {id}: previews by {:?}", start.elapsed());
                })();
                if com {
                    // SAFETY: as above.
                    unsafe { CoUninitialize() };
                }
                fetching.store(false, Ordering::Release);
            });
        if let Err(error) = spawned {
            log::error!("No thread for the launcher: {error}");
            self.fetching_launcher.store(false, Ordering::Release);
        }
    }

    // MARK: Sending

    fn send_control(&mut self, response: ControlResponse, closes_after: bool) {
        if closes_after && self.closing_since.is_none() {
            self.closing_since = Some(Instant::now());
        }
        let _ = self.control.send(control_frame(response));
    }

    /// The pointer's shape to the one operating: an observer is sent it when it takes control.
    fn send_pointer(&self) {
        if self.observing {
            return;
        }
        let Some(png) = &self.pointer else { return };
        let payload = Blob::Cursor { png: png.clone() }.encode();
        let _ = self.control.send(Frame { channel: Channel::Blob, payload, took_us: 0, lost: 0 });
    }

    /// A message that ends the connection: the core may drop frames it hasn't written when it is closed, so the
    /// connection stays open for the phone to take it, or until `CLOSING_TIMEOUT`.
    fn refuse(&mut self, response: ControlResponse) {
        self.send_control(response, true);
    }

    fn stop(&mut self) {
        self.stopped = true;
        self.admission.gone();
        self.host.unregister_session(self.id);
        let agents = Arc::clone(&self.host.agents);
        let session_id = self.id.to_string();
        tokio::spawn(async move {
            agents.end_session(&session_id).await;
        });
        if let Some(streamer) = self.streamer.take() {
            streamer.stop();
        }
        if let Some(injector) = self.injector.take() {
            injector.stop();
        }
        self.audio = None;
        self.microphone = None;
        // The desktop puts the windows it moved back as its thread ends; the stage stays a while as the spare, unless the
        // phone left on purpose.
        self.desk = None;
        if self.session_started {
            self.host.hub.leave(self.id, !self.left);
        }
        self.connection.close();
        log::info!("Client {} closed", self.id);
    }
}

fn control_frame(response: ControlResponse) -> Frame {
    Frame { channel: Channel::Control, payload: response.encode(), took_us: 0, lost: 0 }
}

/// What this host offers in `hello`: unlocking the screen only from the system service's process, which alone reaches
/// the lock screen, and the microphone only while a loopback pair is there to play it into.
fn features(microphone: bool) -> Vec<HostFeature> {
    let mut features = vec![HostFeature::Launcher, HostFeature::MenuBar, HostFeature::TextInput, HostFeature::Audio];
    if crate::system::is_agent() {
        features.push(HostFeature::Unlock);
    }
    if microphone {
        features.push(HostFeature::Microphone);
    }
    features
}
