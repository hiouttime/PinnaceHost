use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use pinnace_core::wire::Channel;
use pinnace_protocol::codec::{
    AudioCodec, AuthenticationFailure, Blob, ControlRequest, ControlResponse, Controller, DisplaySize, Failure,
    HostFeature, HostInfo, HostPlatform, InputEvent, Integer, LauncherContents, MacUser, RelayPhase, SessionOptions,
    SessionRole, ThreadAction, UnlockFailure, UnlockTarget, VideoHeader, decode_input, decode_receiver_report,
    decode_request,
};
use pinnace_ffi::{Connection, Frame};
use pinnace_host_common::agents::AgentReplySink;
use pinnace_host_common::{ADMISSION_TIMEOUT, Admission, CLOSING_TIMEOUT, Step, request_name, unserved};

struct SessionReplySink(mpsc::UnboundedSender<Frame>);

impl AgentReplySink for SessionReplySink {
    fn control(&self, response: ControlResponse) {
        self.0.send(control_frame(response)).ok();
    }
    fn blob(&self, blob: Blob) {
        self.0.send(blob_frame(blob)).ok();
    }
}
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinHandle;

use crate::host::Host;
use crate::platform::{Picture, Platform, Size, TextInput};
use crate::stage::{Rate, Told, Viewer};

const VIDEO_QUEUE: usize = 2;
/// 100 ms of sound.
const AUDIO_QUEUE: usize = 10;
const CONGESTION_FLOOR: usize = 256 << 10;
/// The most text that goes between the clipboards either way, as on the other hosts.
const MAX_PASTEBOARD: usize = 128 << 10;

static EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);

enum Event {
    Checked(Option<AuthenticationFailure>),
    UnlockFailed(UnlockFailure),
    Failed(String),
    SendFailed,
    /// What the stage tells this session.
    Told(Told),
}

struct Session {
    host: Arc<Host>,
    connection: Arc<Connection>,
    id: u64,
    peer: String,
    began: Instant,
    admission: Admission,
    session_ready: bool,
    /// Whether this session's phone operates the device: only then its input, typing and unlocking count, and it hears
    /// where the text focus is.
    operating: bool,
    closing_since: Option<Instant>,
    stopped: bool,
    /// Whether the phone said it leaves, rather than its connection dropping.
    left: bool,
    control: mpsc::UnboundedSender<Frame>,
    audio: mpsc::Sender<Frame>,
    video: mpsc::Sender<Frame>,
    events: mpsc::UnboundedSender<Event>,
    picture: Option<JoinHandle<()>>,
    /// Sends the device's sound while this session's phone hears it.
    sound: Option<JoinHandle<()>>,
    /// Whether this session's phone takes Opus, the only sound this host sends.
    opus: bool,
    /// Whether this session's phone shows the display wide or tall, which the device turns to while it operates.
    wide: Option<bool>,
    fetching_launcher: Arc<AtomicBool>,
    told_text_input: TextInput,
}

pub async fn run(host: Arc<Host>, connection: Arc<Connection>, id: u64, mut kill: watch::Receiver<bool>) {
    let (frames_tx, mut frames) = mpsc::unbounded_channel();
    let (events_tx, mut events) = mpsc::unbounded_channel();
    let (control, control_queue) = mpsc::unbounded_channel();
    let (audio, audio_queue) = mpsc::channel(AUDIO_QUEUE);
    let (video, video_queue) = mpsc::channel(VIDEO_QUEUE);
    let receiving = tokio::spawn(receive_frames(Arc::clone(&connection), frames_tx));
    let sending = tokio::spawn(send_frames(
        Arc::clone(&connection),
        control_queue,
        audio_queue,
        video_queue,
        events_tx.clone(),
    ));
    let mut pairing = host.trust.subscribe_open();
    let mut locked = host.platform.subscribe_locked();
    let mut text_input = host.platform.subscribe_text_input();
    let mut display = host.platform.subscribe_display();
    let mut copied = host.platform.subscribe_copied();
    let mut ticks = tokio::time::interval(Duration::from_secs(1));
    let peer = connection.peer_key();
    let (admission, step) =
        Admission::begin(Arc::clone(&host.trust), id, host.key.clone(), peer.clone(), connection.peer_ip());
    let mut session = Session {
        host: Arc::clone(&host),
        connection,
        id,
        peer,
        began: Instant::now(),
        admission,
        session_ready: false,
        operating: false,
        closing_since: None,
        stopped: false,
        left: false,
        control,
        audio,
        video,
        events: events_tx,
        picture: None,
        sound: None,
        opus: false,
        wide: None,
        fetching_launcher: Arc::default(),
        told_text_input: TextInput::default(),
    };
    session.take(step);
    while !session.stopped {
        tokio::select! {
            frame = frames.recv() => match frame {
                Some(frame) => session.handle(frame),
                None => session.stopped = true,
            },
            Some(event) = events.recv() => session.on_event(event),
            _ = pairing.changed() => {
                let open = *pairing.borrow_and_update();
                if !open && let Some(step) = session.admission.window_closed() {
                    session.take(step);
                }
            }
            _ = locked.changed() => session.lock_changed(),
            _ = text_input.changed() => session.text_input_changed(*text_input.borrow_and_update()),
            _ = display.changed() => session.display_changed(*display.borrow_and_update()),
            Ok(text) = copied.recv() => session.copied(text),
            _ = ticks.tick() => session.check_deadlines(),
            _ = kill.changed() => session.stopped = true,
        }
    }
    session.stop();
    receiving.abort();
    sending.abort();
    host.connections.finished(id);
}

async fn receive_frames(connection: Arc<Connection>, frames: mpsc::UnboundedSender<Frame>) {
    while let Ok(frame) = connection.recv().await {
        if frames.send(frame).is_err() {
            return;
        }
    }
}

/// Control goes first, so a video backlog never delays an answer, then sound, which is no use late.
async fn send_frames(
    connection: Arc<Connection>,
    mut control: mpsc::UnboundedReceiver<Frame>,
    mut audio: mpsc::Receiver<Frame>,
    mut video: mpsc::Receiver<Frame>,
    events: mpsc::UnboundedSender<Event>,
) {
    loop {
        let frame = tokio::select! {
            biased;
            Some(frame) = control.recv() => frame,
            Some(frame) = audio.recv() => frame,
            Some(frame) = video.recv() => frame,
            else => return,
        };
        if connection.send(frame).await.is_err() {
            events.send(Event::SendFailed).ok();
            return;
        }
    }
}

/// Sends each picture the platform encodes, from a keyframe on. A picture that would queue behind too much is dropped,
/// and the next keyframe resyncs the phone.
async fn send_pictures(
    mut pictures: broadcast::Receiver<Arc<Picture>>,
    platform: Arc<Platform>,
    video: mpsc::Sender<Frame>,
    connection: Arc<Connection>,
    events: mpsc::UnboundedSender<Event>,
    bitrate: u32,
) {
    let congestion = CONGESTION_FLOOR.max(bitrate as usize / 32);
    let mut synced = false;
    let mut sequence = 0u32;
    loop {
        let picture = match pictures.recv().await {
            Ok(picture) => picture,
            Err(RecvError::Lagged(_)) => {
                synced = false;
                platform.keyframe();
                continue;
            }
            Err(RecvError::Closed) => {
                events.send(Event::Failed("the screen stopped".into())).ok();
                return;
            }
        };
        if !picture.keyframe && !synced {
            continue;
        }
        if !picture.keyframe && connection.video_backlog() as usize >= congestion {
            synced = false;
            platform.keyframe();
            continue;
        }
        synced = true;
        let mut payload =
            VideoHeader { keyframe: picture.keyframe, sequence, sent_at: EPOCH.elapsed().as_micros() as u64 }.encode();
        payload.extend_from_slice(&picture.packed);
        sequence = sequence.wrapping_add(1);
        match video.try_send(Frame { channel: Channel::Video, payload, took_us: 0, lost: 0 }) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                synced = false;
                platform.keyframe();
            }
            Err(TrySendError::Closed(_)) => return,
        }
    }
}

/// Sends the device's sound as it comes. A packet that finds the queue full is dropped, sound that late being no use.
async fn send_sounds(mut sounds: broadcast::Receiver<Vec<u8>>, audio: mpsc::Sender<Frame>) {
    loop {
        let payload = match sounds.recv().await {
            Ok(payload) => payload,
            Err(RecvError::Lagged(_)) => continue,
            Err(RecvError::Closed) => return,
        };
        if let Err(TrySendError::Closed(_)) = audio.try_send(Frame { channel: Channel::Audio, payload, took_us: 0, lost: 0 })
        {
            return;
        }
    }
}

/// Sends the launcher, then the icon of each app in it the phone hasn't kept, then a picture of each window, so the
/// list shows at once and fills in.
async fn send_launcher(platform: &Platform, control: &mpsc::UnboundedSender<Frame>, cached_icons: Vec<String>) {
    let contents = platform.launcher().await.unwrap_or_else(|| LauncherContents {
        windows: Vec::new(),
        dock: Vec::new(),
        apps: Vec::new(),
        notice: Some(Failure::Other { detail: "the device's apps couldn't be read".into() }),
    });
    let mut seen: HashSet<String> = cached_icons.into_iter().collect();
    let paths: Vec<String> = (contents.windows.iter().filter_map(|window| window.app_path.clone()))
        .chain(contents.dock.iter().map(|app| app.path.clone()))
        .chain(contents.apps.iter().map(|app| app.path.clone()))
        .filter(|path| seen.insert(path.clone()))
        .collect();
    let windows: Vec<u32> = contents.windows.iter().map(|window| window.id).collect();
    if control.send(control_frame(ControlResponse::Launcher { contents })).is_err() {
        return;
    }
    for path in paths {
        let Some(png) = platform.icon(&path).await else { continue };
        if control.send(blob_frame(Blob::AppIcon { path, png })).is_err() {
            return;
        }
    }
    for id in windows {
        let Some(jpeg) = platform.thumbnail(id).await else { continue };
        if control.send(blob_frame(Blob::WindowThumbnail { id, jpeg })).is_err() {
            return;
        }
    }
}

impl Session {
    fn phase(&self) -> RelayPhase {
        match (self.admission.admitted(), self.session_ready) {
            (true, true) => RelayPhase::Session,
            (true, false) => RelayPhase::Admitted,
            (false, _) => RelayPhase::Admission,
        }
    }

    fn handle(&mut self, frame: Frame) {
        if self.closing_since.is_some() {
            return;
        }
        match frame.channel {
            Channel::Control => self.handle_control(frame.payload),
            Channel::Input => self.handle_input(frame.payload),
            Channel::Report => self.handle_report(frame.payload),
            Channel::Pong | Channel::Bottle => {}
            other => self.violation(&format!("sent a {other:?} frame")),
        }
    }

    fn handle_control(&mut self, payload: Vec<u8>) {
        let Some(request) = decode_request(payload) else {
            return self.violation("unreadable control request");
        };
        if !request.phases().contains(&self.phase()) {
            return self.violation(&format!("{} outside its phase", request_name(&request)));
        }
        if !self.admission.admitted() || matches!(request, ControlRequest::RequestPairing {}) {
            let step = self.admission.handle(request);
            return self.take(step);
        }
        match request {
            ControlRequest::BeginSession { options, role } => self.begin_session(options, role),
            ControlRequest::FetchPreview {} => {
                let platform = Arc::clone(&self.host.platform);
                self.reply_later(async move { Some(blob_frame(Blob::Preview { jpeg: platform.preview().await })) });
            }
            // Every phone hears who operates now, this one through the stage too.
            ControlRequest::TakeControl {} => self.host.stage.take_control(self.id),
            ControlRequest::ResizeDisplay(request) => {
                self.host.stage.show_as(self.id, request.mode);
                self.resize(request.size);
            }
            // One encoder serves every phone, at the rate the operating one asks for; each hears the sound or not.
            ControlRequest::SetStream(options) => {
                let hears = self.hear(options.audio);
                self.host.stage.set_stream(self.id, Rate::of(&options), hears);
            }
            ControlRequest::Text(text) if self.operating => self.host.platform.text(&text),
            ControlRequest::LeaveTextInput {} if self.operating => self.host.platform.leave_text_input(),
            ControlRequest::Unlock { password, target } if self.operating => self.unlock(password, target),
            ControlRequest::SetPasteboard { text } if self.operating && text.len() <= MAX_PASTEBOARD => {
                self.host.platform.put_clipboard(&text);
            }
            ControlRequest::OpenApp { path } if self.operating => {
                let platform = Arc::clone(&self.host.platform);
                self.reply_later(async move {
                    let response = match platform.open(&path).await {
                        Ok(()) => ControlResponse::Launched {},
                        Err(failure) => ControlResponse::LaunchFailed { failure },
                    };
                    Some(control_frame(response))
                });
            }
            ControlRequest::ShowWindow { id } if self.operating => {
                let platform = Arc::clone(&self.host.platform);
                self.reply_later(async move {
                    let response = match platform.show(id).await {
                        true => ControlResponse::Launched {},
                        false => ControlResponse::LaunchFailed { failure: Failure::WindowGone {} },
                    };
                    Some(control_frame(response))
                });
            }
            // A window closed by its id is answered with the launcher as it is without it.
            ControlRequest::CloseWindow { id } if self.operating => {
                let platform = Arc::clone(&self.host.platform);
                self.reply_later(async move {
                    let closed = platform.close(id).await;
                    id?;
                    if !closed {
                        return Some(control_frame(ControlResponse::CloseFailed { failure: Failure::StillOpen {} }));
                    }
                    Some(control_frame(ControlResponse::Launcher { contents: platform.launcher().await? }))
                });
            }
            // An observing phone's typing, unlocking, clipboard and windows are ignored until it takes control.
            ControlRequest::Text(_)
            | ControlRequest::LeaveTextInput {}
            | ControlRequest::Unlock { .. }
            | ControlRequest::SetPasteboard { .. }
            | ControlRequest::OpenApp { .. }
            | ControlRequest::ShowWindow { .. }
            | ControlRequest::CloseWindow { .. } => {}
            ControlRequest::FetchLauncher { cached_icons } => self.fetch_launcher(cached_icons),
            // A keyframe for one phone is one for every phone: they share the encoder.
            ControlRequest::RequestKeyframe {} => self.host.platform.keyframe(),
            ControlRequest::Leave {} => {
                self.left = true;
                self.stopped = true;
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
            // The phone asks every host; this one has no developer tools to relay to it.
            ControlRequest::BridgeDevice(_) => {}
            request => {
                log::info!("Client {} asked for {}, which this host doesn't serve", self.id, request_name(&request));
                if let Some(reply) = unserved(request) {
                    self.send_control(reply, false);
                }
            }
        }
    }

    /// Does what admission says to.
    fn take(&mut self, step: Step) {
        match step {
            Step::Send(response) => self.send_control(response, false),
            Step::AskPassword(confirmation) => {
                self.send_control(confirmation, false);
                self.send_control(ControlResponse::PasswordRequired { user: self.user() }, false);
            }
            Step::Check(checking) => {
                let events = self.events.clone();
                tokio::spawn(async move { events.send(Event::Checked(checking.await)).ok() });
            }
            Step::Refuse(reason) => self.refuse(ControlResponse::AuthenticationFailed { reason }),
            Step::LetIn => self.let_in(),
            Step::Violation => self.stopped = true,
        }
    }

    fn let_in(&mut self) {
        self.connection.admit();
        self.host.connections.admitted(self.id, &self.peer);
        self.host.register_session(self.id, self.control.clone());
        let info = HostInfo {
            computer_name: self.host.computer_name.clone(),
            platform: HostPlatform::Android,
            version: env!("CARGO_PKG_VERSION").into(),
            features: vec![HostFeature::Launcher, HostFeature::TextInput, HostFeature::Unlock, HostFeature::Audio],
            agent_providers: self.host.agents.installed_providers(),
            controller: self.host.stage.operating_name(&self.peer),
            locked: self.lock_user(),
            update: None,
            portholes: vec![],
        };
        self.send_control(ControlResponse::Hello { host: info }, false);
    }

    /// Puts this session on the stage's one stream, which every phone watches (`Stage::join`); a phone asking to control
    /// takes it from whichever operated. The sound goes out as Opus only: a phone that takes just AAC-ELD hears none.
    fn begin_session(&mut self, options: SessionOptions, role: SessionRole) {
        if !options.audio_codecs.iter().any(|codec| matches!(codec, AudioCodec::Opus | AudioCodec::AacEld)) {
            return self.refuse(ControlResponse::SessionFailed { failure: Failure::UnsupportedCodecs {} });
        }
        let Some(size) = self.host.platform.display() else {
            return self.refuse(ControlResponse::SessionFailed {
                failure: Failure::Other { detail: "the screen is not ready yet".into() },
            });
        };
        let name = self
            .host
            .trust
            .approved()
            .into_iter()
            .find(|device| device.key == self.peer)
            .map_or_else(|| "Another device".to_owned(), |device| device.shown_name().to_owned());
        let rate = Rate::of(&options.stream);
        self.opus = options.audio_codecs.contains(&AudioCodec::Opus);
        self.wide = shape(options.display.size);
        // Subscribed before joining, so the keyframe a join asks for is among this session's pictures, and the sound
        // it starts among its sound.
        let pictures = self.host.platform.subscribe_pictures();
        let hears = self.hear(options.stream.audio);
        let events = self.events.clone();
        let tell = Box::new(move |told| {
            events.send(Event::Told(told)).ok();
        });
        let viewer = Viewer { key: self.peer.clone(), name, rate, hears, tell };
        let operate = role == SessionRole::Control;
        let Some(joined) = self.host.stage.join(self.id, viewer, &options.video_codecs, operate, options.display.mode)
        else {
            return self.refuse(ControlResponse::SessionFailed { failure: Failure::UnsupportedCodecs {} });
        };
        self.connection.enter_session();
        self.session_ready = true;
        let audio_codec = if self.opus { AudioCodec::Opus } else { AudioCodec::AacEld };
        let ready = ControlResponse::SessionReady { display: display_size(size), video_codec: joined.codec, audio_codec };
        self.send_control(ready, false);
        self.controller_changed(joined.controller);
        self.send_control(ControlResponse::ScreenLock { user: self.lock_user() }, false);
        self.picture = Some(tokio::spawn(send_pictures(
            pictures,
            Arc::clone(&self.host.platform),
            self.video.clone(),
            Arc::clone(&self.connection),
            self.events.clone(),
            rate.bitrate(),
        )));
    }

    /// Tells the phone who operates the device now. One that starts operating turns the device to its shape and hears
    /// where the text focus is; one that stops hears no more of it.
    fn controller_changed(&mut self, controller: Controller) {
        let operating = controller == Controller::You {};
        self.send_control(ControlResponse::Controller { controller, shows_window: false }, false);
        if operating == self.operating {
            return;
        }
        self.operating = operating;
        self.told_text_input = TextInput::default();
        if !operating {
            return;
        }
        if let Some(wide) = self.wide {
            self.host.platform.orient(wide);
        }
        self.text_input_changed(self.host.platform.text_input());
    }

    /// Turns the device to the shape of the operating phone's display, after which every phone hears the new size with
    /// `display`; already in that shape, the phone hears the size as it is. A watching phone's shape counts once it
    /// operates.
    fn resize(&mut self, size: DisplaySize) {
        self.wide = shape(size).or(self.wide);
        if !self.operating {
            return;
        }
        let Some(current) = self.host.platform.display() else { return };
        match self.wide {
            Some(wide) if wide != (current.width > current.height) => self.host.platform.orient(wide),
            _ => self.send_control(ControlResponse::Display(display_size(current)), false),
        }
    }

    /// Starts or stops sending the device's sound to this phone, which hears it only as Opus: whether it hears it now.
    fn hear(&mut self, on: bool) -> bool {
        if !on || !self.opus {
            if let Some(sound) = self.sound.take() {
                sound.abort();
            }
            return false;
        }
        if self.sound.is_none() {
            let sounds = self.host.platform.subscribe_sounds();
            self.sound = Some(tokio::spawn(send_sounds(sounds, self.audio.clone())));
        }
        true
    }

    /// Sends the launcher, unless it is on its way already.
    fn fetch_launcher(&self, cached_icons: Vec<String>) {
        if self.fetching_launcher.swap(true, Ordering::Relaxed) {
            return;
        }
        let (platform, control) = (Arc::clone(&self.host.platform), self.control.clone());
        let fetching = Arc::clone(&self.fetching_launcher);
        tokio::spawn(async move {
            send_launcher(&platform, &control, cached_icons).await;
            fetching.store(false, Ordering::Relaxed);
        });
    }

    /// Sends what `reply` comes to once it does, while the session goes on.
    fn reply_later(&self, reply: impl Future<Output = Option<Frame>> + Send + 'static) {
        let control = self.control.clone();
        tokio::spawn(async move {
            if let Some(frame) = reply.await {
                control.send(frame).ok();
            }
        });
    }

    fn unlock(&mut self, password: String, target: UnlockTarget) {
        match target {
            UnlockTarget::Prompt => {
                self.send_control(ControlResponse::UnlockFailed { reason: UnlockFailure::PromptGone }, false);
            }
            UnlockTarget::Screen if !self.host.platform.locked() => {
                self.send_control(ControlResponse::ScreenLock { user: None }, false);
            }
            UnlockTarget::Screen => {
                let (trust, platform) = (Arc::clone(&self.host.trust), Arc::clone(&self.host.platform));
                let (events, peer) = (self.events.clone(), self.peer.clone());
                tokio::spawn(async move {
                    match trust.check_unlock(&peer, password).await {
                        Ok(password) => platform.unlock(&password),
                        Err(reason) => {
                            events.send(Event::UnlockFailed(reason)).ok();
                        }
                    }
                });
            }
        }
    }

    fn handle_input(&mut self, payload: Vec<u8>) {
        if !self.session_ready {
            return self.violation("input before the session started");
        }
        let Some(event) = decode_input(payload) else {
            return self.violation("unreadable input");
        };
        if !self.operating {
            return;
        }
        match event {
            InputEvent::Pointer { x, y, buttons } => self.host.platform.pointer(x as f32, y as f32, buttons),
            InputEvent::Scroll { x, y, dx, dy, phase } => {
                self.host.platform.scroll(x as f32, y as f32, dx as f32, dy as f32, phase as u8);
            }
            InputEvent::Magnify { x, y, amount, phase } => {
                self.host.platform.magnify(x as f32, y as f32, amount as f32, phase as u8);
            }
            InputEvent::Key { keysym, down } => self.host.platform.key(keysym, down),
            // Touch isn't turned into input on Android yet. It is dropped, not a reason to close the client.
            InputEvent::Touch { .. } => {}
        }
    }

    /// Receiver reports would drive bitrate control, which is not written yet. They are checked and dropped.
    fn handle_report(&mut self, payload: Vec<u8>) {
        if !self.session_ready {
            return self.violation("report before the session started");
        }
        if decode_receiver_report(payload).is_none() {
            self.violation("unreadable report");
        }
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
            Event::UnlockFailed(reason) => self.send_control(ControlResponse::UnlockFailed { reason }, false),
            Event::Failed(detail) => self.refuse(ControlResponse::SessionFailed { failure: Failure::Other { detail } }),
            Event::SendFailed => self.stopped = true,
            Event::Told(Told::Controller(controller)) => self.controller_changed(controller),
            Event::Told(Told::Ended) => self.refuse(ControlResponse::SessionFailed { failure: Failure::EndedAtHost {} }),
        }
    }

    /// Tells the phone the display's size after it turned.
    fn display_changed(&mut self, size: Option<Size>) {
        if let Some(size) = size
            && self.phase() == RelayPhase::Session
        {
            self.send_control(ControlResponse::Display(display_size(size)), false);
        }
    }

    /// Gives the operating phone what was copied on the device, for its own pasteboard.
    fn copied(&mut self, text: String) {
        if self.phase() == RelayPhase::Session && self.operating && !text.is_empty() && text.len() <= MAX_PASTEBOARD {
            self.send_control(ControlResponse::Pasteboard { text }, false);
        }
    }

    fn lock_changed(&mut self) {
        if self.phase() == RelayPhase::Session {
            self.send_control(ControlResponse::ScreenLock { user: self.lock_user() }, false);
        }
    }

    /// Tells the operating phone when focus moves into an editor, out of every one, or the same editor's caret moves.
    fn text_input_changed(&mut self, input: TextInput) {
        if self.phase() != RelayPhase::Session || !self.operating {
            return;
        }
        let told = std::mem::replace(&mut self.told_text_input, input);
        if input == told || (input.state.is_none() && told.state.is_none()) {
            return;
        }
        let response = match (input.state, told.state) {
            (Some(state), Some(_)) if input.focuses == told.focuses => ControlResponse::TextInputMoved { state },
            (state, _) => ControlResponse::TextInputFocus { state },
        };
        self.send_control(response, false);
    }

    fn check_deadlines(&mut self) {
        if self.closing_since.is_some_and(|since| since.elapsed() >= CLOSING_TIMEOUT) {
            self.stopped = true;
        }
        if self.phase() == RelayPhase::Admission && self.began.elapsed() >= ADMISSION_TIMEOUT {
            self.stopped = true;
        }
    }

    /// Whose password the host takes: the device's lock screen's, which has no user name of its own to show.
    fn user(&self) -> MacUser {
        MacUser { name: self.host.computer_name.clone(), picture: None, computer_name: self.host.computer_name.clone() }
    }

    fn lock_user(&self) -> Option<MacUser> {
        self.host.platform.locked().then(|| self.user())
    }

    fn refuse(&mut self, response: ControlResponse) {
        self.send_control(response, true);
    }

    fn send_control(&mut self, response: ControlResponse, closes_after: bool) {
        if closes_after {
            self.closing_since.get_or_insert_with(Instant::now);
        }
        self.control.send(control_frame(response)).ok();
    }

    fn violation(&mut self, why: &str) {
        log::warn!("Closing client {}: {why}", self.id);
        self.stopped = true;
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
        for task in [self.picture.take(), self.sound.take()].into_iter().flatten() {
            task.abort();
        }
        self.host.stage.leave(self.id, !self.left);
        self.connection.close();
    }
}

/// Whether a display of `size` is wide, or tall; `None` near square, as a phone's stage can be with its keyboard up,
/// which leaves the device as it is.
fn shape(size: DisplaySize) -> Option<bool> {
    let (width, height) = (size.width.0, size.height.0);
    if width * 5 >= height * 6 {
        return Some(true);
    }
    (height * 5 >= width * 6).then_some(false)
}

fn control_frame(response: ControlResponse) -> Frame {
    Frame { channel: Channel::Control, payload: response.encode(), took_us: 0, lost: 0 }
}

fn blob_frame(blob: Blob) -> Frame {
    Frame { channel: Channel::Blob, payload: blob.encode(), took_us: 0, lost: 0 }
}

fn display_size(size: Size) -> DisplaySize {
    DisplaySize { width: Integer(i64::from(size.width)), height: Integer(i64::from(size.height)) }
}
