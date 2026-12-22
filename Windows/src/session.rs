//! One connected client, from the preambles to the end: the Mac host's `RelaySession`, for a PC. The core carries the
//! connection: it answers pings, judges silence, and sends the preamble and the bottle. This takes what the phone sends,
//! walks it through admission and pairing (section 6), and runs its session: the screen out, input in.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use pinnace_core::wire::Channel;
use pinnace_ffi::codec::{
    AudioCodec, AuthenticationFailure, Blob, ClientInfo, CodeRejection, ControlRequest, ControlResponse, Controller,
    DisplayMode, Failure, HostFeature, HostInfo, HostPlatform, InputEvent, Integer, MacUser, MenuSource, PasskeyRole, ROUNDS,
    RelayPhase as Phase, SessionOptions, SessionRole, UnlockFailure, UnlockTarget, VideoCodec, decode_input,
    decode_receiver_report, decode_request, device_name, passkey_bit, passkey_commitment, passkey_opens,
};
use pinnace_ffi::trust::CodeAttempt;
use pinnace_ffi::{Connection, Frame};
use rand::RngCore;
use tokio::sync::{mpsc, watch};

use crate::audio::Audio;
use crate::capture::Stage;
use crate::desk::{self, Desk};
use crate::input::Injector;
use crate::microphone::Microphone;
use crate::server::Host;
use crate::stream::{self, Streamer};
use crate::trust::Standing;
use crate::hub::{Joined, Told};

/// How long a host waits for the phone to be let in.
const ADMISSION_TIMEOUT: Duration = Duration::from_secs(300);
/// How long a refusal that closes the connection gets to go out before the host closes it anyway.
const CLOSING_TIMEOUT: Duration = Duration::from_secs(5);

/// How far the phone is in being let in. Nothing but the next step of pairing is heard before `Admitted`, and
/// `Checking` hears nothing while the host decides what comes next: a request then is a violation.
#[derive(Debug, Clone)]
enum Admission {
    Checking,
    /// `pairingRequired` went out; waiting for `requestCode`.
    PairingOffered,
    /// `enterCode` or `codeRejected` went out; waiting for the first `passkeyCommit` of an attempt.
    AwaitingCode,
    /// In `round` of an attempt at `code`, with the phone's commitment and the host's nonce once they exist.
    Passkey { code: String, round: u8, phone_commitment: Option<Vec<u8>>, host_nonce: Option<Vec<u8>> },
    /// `passwordRequired` went out after the typed code passed; waiting for `authenticate`.
    AwaitingPassword { paired: bool },
    /// The password is being checked.
    Finishing,
    Admitted,
}

/// The request's case, for the log: never its fields, as an `authenticate` carries a password, which is not even
/// formatted.
fn name(request: &ControlRequest) -> String {
    match request {
        ControlRequest::Authenticate { .. } => return "Authenticate".to_owned(),
        ControlRequest::Unlock { .. } => return "Unlock".to_owned(),
        _ => {}
    }
    let described = format!("{request:?}");
    described.split([' ', '(', '{']).next().unwrap_or_default().to_owned()
}

/// What finished off the session's own threads, back on its task.
enum Event {
    Admitted { failure: Option<AuthenticationFailure>, paired: bool },
    /// The stage every session shows, and the video codec chosen for it: `None` when the phone offers none this PC
    /// encodes.
    StageReady { joined: Result<Joined, String>, video: Option<VideoCodec>, options: SessionOptions },
    /// What the hub tells every session: the stage moved or changed shape, or another phone operates the PC.
    Hub(Told),
    Preview(Vec<u8>),
    /// What the desktop or the launcher tells the phone.
    Tell(ControlResponse),
    Blob(Blob),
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
    /// The client's address, which pairing refusals are counted by.
    source: String,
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

    let mut session = Session {
        id,
        peer_key: connection.peer_key(),
        source: connection.peer_ip(),
        host: Arc::clone(&host),
        connection,
        admission: Admission::Checking,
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
        video_codec: None,
        max_bitrate: 0,
        max_fps: 60,
        held_stage: None,
        held_controller: None,
    };
    log::info!(
        "Client {id} connected from {} over {:?}, key {}",
        session.source,
        session.connection.carrier(),
        &session.peer_key[..12.min(session.peer_key.len())]
    );

    let mut pairing_open = host.trust.subscribe_open();
    let mut deadlines = tokio::time::interval(Duration::from_secs(1));
    session.greet();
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
    host.finished(id);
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
        match self.admission {
            Admission::Admitted if self.session_ready => Phase::Session,
            Admission::Admitted if self.session_started => Phase::Starting,
            Admission::Admitted => Phase::Admitted,
            _ => Phase::Admission,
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
        log::error!("Protocol violation from client {}: {} in {:?}", self.id, name(request), self.phase());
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
        match self.admission.clone() {
            Admission::Checking | Admission::Finishing => return self.violation(&request),
            Admission::PairingOffered => {
                return match request {
                    ControlRequest::RequestCode { client } if device_name(client.name.clone()) == client.name => {
                        self.offer_code(&client)
                    }
                    other => self.violation(&other),
                };
            }
            Admission::AwaitingCode => {
                return match request {
                    ControlRequest::PasskeyCommit { round: Integer(0), commitment } => {
                        self.begin_code_attempt(commitment)
                    }
                    other => self.violation(&other),
                };
            }
            Admission::Passkey { code, round, phone_commitment, host_nonce } => {
                return self.passkey_round(request, code, round, phone_commitment, host_nonce);
            }
            Admission::AwaitingPassword { paired } => {
                return match request {
                    ControlRequest::Authenticate { password, client }
                        if device_name(client.name.clone()) == client.name =>
                    {
                        self.admit(password, client, paired)
                    }
                    ControlRequest::RequestPairing {} if !paired => self.pair_anyway(),
                    other => self.violation(&other),
                };
            }
            Admission::Admitted => {}
        }
        match request {
            ControlRequest::RequestPairing {} => self.pair_anyway(),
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
            ControlRequest::CaptureFailed { source, reason } => log::info!("Client {} can't send its {source:?}: {reason:?}", self.id),
            // A host with no relay for a phone's developer tools ignores it (section 8).
            ControlRequest::BridgeDevice(_) => {}
            other => self.unsupported(other),
        }
    }

    /// A request for something this host doesn't serve yet. A client doesn't ask for what `hello` doesn't list, but
    /// one that does still hears an answer rather than waiting for one.
    fn unsupported(&mut self, request: ControlRequest) {
        log::info!("Client {} asked for {}, which this host doesn't serve yet", self.id, name(&request));
        let not_here = || Failure::Other { detail: "not on Windows".into() };
        let reply = match request {
            // A PC has no Touch Bar.
            ControlRequest::FetchTouchBar {} => Some(ControlResponse::TouchBar { pid: 0, items: vec![] }),
            ControlRequest::TouchBarItem { .. } => Some(ControlResponse::TouchBarFailed { failure: not_here() }),
            // The taskbar's jump lists aren't read yet.
            ControlRequest::FetchMenu { source: MenuSource::Dock { .. } }
            | ControlRequest::PressMenuItem { source: MenuSource::Dock { .. }, .. } => {
                Some(ControlResponse::MenuFailed { failure: Failure::NotInDock {} })
            }
            // No agent provider runs on Windows yet, and none is offered in `hello`.
            ControlRequest::FetchThreads { .. } => Some(ControlResponse::Threads { threads: vec![] }),
            ControlRequest::Thread { provider, id, .. } => Some(ControlResponse::ThreadError {
                failure: Failure::UnknownProvider { provider: provider.clone() },
                provider,
                id: Some(id),
            }),
            ControlRequest::StartThread { provider, .. } | ControlRequest::FetchModels { provider } => {
                Some(ControlResponse::ThreadError {
                    failure: Failure::UnknownProvider { provider: provider.clone() },
                    provider,
                    id: None,
                })
            }
            _ => None,
        };
        if let Some(reply) = reply {
            self.send_control(reply, false);
        }
    }

    // MARK: Admission

    fn greet(&mut self) {
        match self.host.trust.standing(&self.peer_key) {
            Standing::Approved => self.let_in(),
            // Turned away before pairing starts, so nothing shows at the PC and no password is heard.
            Standing::Unknown if !self.host.trust.is_pairing_open() => {
                self.refuse(ControlResponse::AuthenticationFailed { reason: AuthenticationFailure::PairingClosed })
            }
            Standing::Unknown => self.offer_pairing(),
        }
    }

    /// Says `hello`: from here on the phone may send the longer requests of a session, and no longer counts as a
    /// connection the host hasn't let in.
    fn let_in(&mut self) {
        self.admission = Admission::Admitted;
        self.connection.admit();
        self.host.admitted(self.id, &self.peer_key);
        self.offers_microphone = crate::microphone::available();
        let info = HostInfo {
            computer_name: self.host.computer_name.clone(),
            platform: HostPlatform::Windows,
            version: env!("CARGO_PKG_VERSION").to_owned(),
            features: features(self.offers_microphone),
            agent_providers: vec![],
            controller: self.host.hub.operating_name(&self.peer_key),
            locked: crate::system::screen_locked().then(|| self.user()),
            update: self.host.updater.available(),
        };
        self.send_control(ControlResponse::Hello { host: info }, false);
    }

    fn offer_pairing(&mut self) {
        self.admission = Admission::PairingOffered;
        self.send_control(ControlResponse::PairingRequired {}, false);
    }

    /// A phone that doesn't know this PC's key yet asks to pair though the PC knows it, which needs the window too.
    fn pair_anyway(&mut self) {
        if self.host.trust.is_pairing_open() {
            self.offer_pairing();
        } else {
            self.refuse(ControlResponse::AuthenticationFailed { reason: AuthenticationFailure::PairingClosed });
        }
    }

    /// Ends a pairing still going in this connection, since its window closed. A phone whose password is being checked
    /// already finishes.
    fn pairing_window_closed(&mut self) {
        match self.admission {
            Admission::PairingOffered
            | Admission::AwaitingCode
            | Admission::Passkey { .. }
            | Admission::AwaitingPassword { paired: true } => {
                self.admission = Admission::Checking;
                self.refuse(ControlResponse::AuthenticationFailed { reason: AuthenticationFailure::PairingClosed });
            }
            _ => {}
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

    /// Asks for the login password, naming whose it is.
    fn ask_password(&mut self, paired: bool) {
        self.admission = Admission::AwaitingPassword { paired };
        let user = self.user();
        self.send_control(ControlResponse::PasswordRequired { user }, false);
    }

    /// The client asked to pair: the host shows the code to type.
    fn offer_code(&mut self, client: &ClientInfo) {
        log::info!("Client {} typing a code as {} from {}", self.id, client.name, self.source);
        match self.host.trust.request_code(client) {
            Some(failure) => self.refuse(ControlResponse::AuthenticationFailed { reason: failure }),
            None => {
                self.admission = Admission::AwaitingCode;
                self.send_control(ControlResponse::EnterCode {}, false);
            }
        }
    }

    /// Round 0 of an attempt: the host picks the code to check, which the attempt uses up, and commits to its first
    /// bit.
    fn begin_code_attempt(&mut self, phone_commitment: Vec<u8>) {
        match self.host.trust.begin_code_attempt(self.id) {
            CodeAttempt::Check { code } => self.commit(code, 0, phone_commitment),
            CodeAttempt::TooSoon => {
                self.admission = Admission::AwaitingCode;
                self.send_control(ControlResponse::CodeRejected { reason: CodeRejection::TooSoon }, false);
            }
            CodeAttempt::Closed => {
                self.admission = Admission::Checking;
                self.refuse(ControlResponse::AuthenticationFailed { reason: AuthenticationFailure::PairingClosed });
            }
            CodeAttempt::Exhausted => {
                self.admission = Admission::Checking;
                self.refuse(ControlResponse::AuthenticationFailed { reason: AuthenticationFailure::CodesUsedUp });
            }
        }
    }

    fn commit(&mut self, code: String, round: u8, phone_commitment: Vec<u8>) {
        let Some(bit) = passkey_bit(round, code.clone()) else {
            return self.fail_code_attempt(&format!("no bit for round {round}"));
        };
        let mut nonce = vec![0u8; pinnace_ffi::codec::NONCE_LEN];
        rand::rng().fill_bytes(&mut nonce);
        let commitment = passkey_commitment(
            PasskeyRole::Host,
            self.host.key.clone(),
            self.peer_key.clone(),
            round,
            nonce.clone(),
            bit,
        );
        self.admission = Admission::Passkey {
            code,
            round,
            phone_commitment: Some(phone_commitment),
            host_nonce: Some(nonce),
        };
        self.send_control(ControlResponse::PasskeyCommit { round: Integer(round.into()), commitment }, false);
    }

    /// One step of the passkey rounds: the phone's commitment for `round`, or its reveal, which the host checks before
    /// it reveals its own. A reveal that doesn't open its commitment is a wrong code; anything out of order is a
    /// violation.
    fn passkey_round(
        &mut self,
        request: ControlRequest,
        code: String,
        round: u8,
        phone_commitment: Option<Vec<u8>>,
        host_nonce: Option<Vec<u8>>,
    ) {
        match request {
            ControlRequest::PasskeyCommit { round: Integer(asked), commitment }
                if asked == i64::from(round) && phone_commitment.is_none() =>
            {
                self.commit(code, round, commitment)
            }
            ControlRequest::PasskeyReveal { round: Integer(asked), nonce }
                if asked == i64::from(round) && phone_commitment.is_some() =>
            {
                let (Some(phone_commitment), Some(host_nonce), Some(bit)) =
                    (phone_commitment, host_nonce, passkey_bit(round, code.clone()))
                else {
                    return self.fail_code_attempt("a round without its commitments");
                };
                let opens = passkey_opens(
                    phone_commitment,
                    PasskeyRole::Phone,
                    self.host.key.clone(),
                    self.peer_key.clone(),
                    round,
                    nonce,
                    bit,
                );
                if !opens {
                    return self.fail_code_attempt(&format!("the phone's commitment for round {round} didn't open"));
                }
                let reveal = ControlResponse::PasskeyReveal { round: Integer(round.into()), nonce: host_nonce };
                if round + 1 < ROUNDS {
                    self.send_control(reveal, false);
                    self.admission =
                        Admission::Passkey { code, round: round + 1, phone_commitment: None, host_nonce: None };
                    return;
                }
                // The last reveal goes out only if this is still the attempt the host is running: one that ran out of
                // time was counted as failed, and its code may not let anyone in.
                if !self.host.trust.code_attempt_passed(self.id) {
                    self.admission = Admission::Checking;
                    return self.refuse(ControlResponse::AuthenticationFailed { reason: AuthenticationFailure::Denied });
                }
                log::info!("Client {} typed the right code", self.id);
                self.send_control(reveal, false);
                self.ask_password(true);
            }
            other => self.violation(&other),
        }
    }

    /// The attempt didn't pass: its code is used up, and the phone may try the next one, unless that was the last.
    fn fail_code_attempt(&mut self, why: &str) {
        log::info!("Client {} failed its code attempt: {why}", self.id);
        if self.host.trust.code_attempt_failed(self.id) {
            self.admission = Admission::Checking;
            return self.refuse(ControlResponse::AuthenticationFailed { reason: AuthenticationFailure::CodesUsedUp });
        }
        self.admission = Admission::AwaitingCode;
        self.send_control(ControlResponse::CodeRejected { reason: CodeRejection::Wrong }, false);
    }

    /// Checks the password the client gave, and lets it in, asks again after a wrong one, or closes the connection.
    fn admit(&mut self, password: String, client: ClientInfo, paired: bool) {
        self.admission = Admission::Finishing;
        log::info!("Client {} gave the password as {} from {}", self.id, client.name, self.source);
        let (trust, key, events) = (Arc::clone(&self.host.trust), self.peer_key.clone(), self.events.clone());
        tokio::spawn(async move {
            let failure = trust.admit(&key, &client, password, paired).await;
            let _ = events.send(Event::Admitted { failure, paired });
        });
    }

    fn on_admitted(&mut self, failure: Option<AuthenticationFailure>, paired: bool) {
        match failure {
            None => {
                log::info!("Client {} is paired", self.id);
                self.let_in();
            }
            Some(AuthenticationFailure::WrongPassword) => {
                self.admission = Admission::AwaitingPassword { paired };
                self.send_control(ControlResponse::PasswordRejected {}, false);
            }
            Some(failure) => {
                if paired {
                    self.host.trust.password_abandoned();
                }
                self.admission = Admission::Checking;
                self.refuse(ControlResponse::AuthenticationFailed { reason: failure });
            }
        }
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
            Event::Admitted { failure, paired } => self.on_admitted(failure, paired),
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

    /// A message that ends the connection: the core may drop frames it hasn't written when it is closed, so the
    /// connection stays open for the phone to take it, or until `CLOSING_TIMEOUT`.
    fn refuse(&mut self, response: ControlResponse) {
        self.send_control(response, true);
    }

    fn stop(&mut self) {
        self.stopped = true;
        // An attempt at the code given up halfway uses its code up like a wrong one.
        if let Admission::Passkey { round, .. } = self.admission {
            log::info!("Client {} went away in round {round} of its code attempt", self.id);
            self.host.trust.code_attempt_failed(self.id);
        }
        if let Admission::AwaitingPassword { paired: true } = self.admission {
            self.host.trust.password_abandoned();
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_leave_out_the_fields() {
        let request = ControlRequest::Authenticate {
            password: "hunter2".into(),
            client: ClientInfo { name: "iPhone".into(), kind: pinnace_ffi::codec::DeviceKind::Iphone },
        };
        assert_eq!(name(&request), "Authenticate");
        assert_eq!(name(&ControlRequest::TakeControl {}), "TakeControl");
    }
}
