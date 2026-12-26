use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use pinnace_core::wire::Channel;
use pinnace_protocol::codec::{
    AdmissionRequest, AdmissionResponse, AudioCodec, AuthenticationFailure, Blob, ControlRequest, ControlResponse,
    Controller, DisplaySize, Failure, HostFeature, HostInfo, HostPlatform, HostUser, InputEvent, Integer,
    LauncherContents, SessionOptions, SessionPhase, SessionRole, StageRequest, StageWindow, UnlockFailure,
    UnlockTarget, VideoHeader, decode_input, decode_receiver_report, decode_request,
};
use pinnace_protocol::rate::RateControl;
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
use tokio::time::MissedTickBehavior;

use crate::host::Host;
use crate::platform::{Picture, Platform, Size, TextInput};
use crate::stage::{Rate, Told, Viewer};

const VIDEO_QUEUE: usize = 2;
/// 100 ms of sound.
const AUDIO_QUEUE: usize = 10;
/// How long pictures may queue on their way to the phone before the encoder waits.
const QUEUE_MS: usize = 100;
/// The least that may be on the way whatever the bitrate: a picture or two of a moving screen.
const ROOM_FLOOR: usize = 48 << 10;
/// What may be on the way beyond that before pictures are dropped: a keyframe, and what the encoder had begun.
const KEYFRAME_ROOM: usize = 256 << 10;
/// How often a phone whose pictures were held back is looked at.
const LOOK_AFTER: Duration = Duration::from_millis(10);
/// How long a keyframe asked for may take before it is asked for again.
const KEYFRAME_WAIT: Duration = Duration::from_secs(1);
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

/// How the pictures to one phone go.
enum Flow {
    Synced,
    /// A keyframe was asked for then, and nothing else is of use before it.
    Syncing(Instant),
    /// Too much waits to go out, and nothing is added to it.
    Behind,
}

/// The pictures on their way to a phone once they are too many, to time how fast its link carries them.
struct Queue {
    /// How many bytes there were when they began `moving`, with those sent since.
    left: usize,
    /// When the first of them arrived. Before that the link may have stood still, as Wi-Fi does for a tenth of a second,
    /// which a lower bitrate doesn't help.
    moving: Option<Instant>,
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

/// Sends each picture the platform encodes, from a keyframe on. Once as much is on its way as the link carries in time,
/// the encoder waits until half of it has arrived (`Stage::crowded`), so what the phone sees stays current, and goes on
/// at what the link carried meanwhile. Where that isn't enough, as for a phone that only watches, nothing is sent, a
/// keyframe neither, until then; then one keyframe resyncs the phone. A keyframe asked for at once would be the largest
/// picture on the longest queue, and each takes the place of the one before it, so on a slow link none would ever arrive
/// whole.
async fn send_pictures(
    mut pictures: broadcast::Receiver<Arc<Picture>>,
    host: Arc<Host>,
    id: u64,
    video: mpsc::Sender<Frame>,
    connection: Arc<Connection>,
    events: mpsc::UnboundedSender<Event>,
    bitrate: Arc<RateControl>,
) {
    let mut flow = Flow::Syncing(Instant::now());
    let mut queue: Option<Queue> = None;
    let mut sequence = 0u32;
    let mut sent = (Instant::now(), 0usize, 0u32);
    let mut looks = tokio::time::interval(LOOK_AFTER);
    looks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        let received = tokio::select! {
            received = pictures.recv() => received,
            // A still screen or a waiting encoder brings no picture to look by.
            _ = looks.tick(), if queue.is_some() || !matches!(flow, Flow::Synced) => {
                let on_the_way = connection.video_in_flight() as usize;
                let cleared = on_the_way <= room(&connection, &bitrate) / 2;
                if let Some(waiting) = &mut queue {
                    if waiting.moving.is_none() && on_the_way < waiting.left {
                        *waiting = Queue { left: on_the_way, moving: Some(Instant::now()) };
                    }
                    if cleared {
                        let took = waiting.moving.map_or(Duration::ZERO, |since| since.elapsed());
                        host.stage.cleared(id, waiting.left.saturating_sub(on_the_way), took);
                        queue = None;
                    }
                }
                let due = match flow {
                    Flow::Synced => false,
                    Flow::Syncing(asked) => asked.elapsed() >= KEYFRAME_WAIT,
                    Flow::Behind => cleared,
                };
                if due {
                    host.platform.keyframe();
                    flow = Flow::Syncing(Instant::now());
                }
                continue;
            }
        };
        let picture = match received {
            Ok(picture) => picture,
            Err(RecvError::Lagged(_)) => {
                flow = Flow::Behind;
                continue;
            }
            Err(RecvError::Closed) => {
                events.send(Event::Failed("the screen stopped".into())).ok();
                return;
            }
        };
        if matches!(flow, Flow::Behind) || !picture.keyframe && matches!(flow, Flow::Syncing(_)) {
            continue;
        }
        let on_the_way = connection.video_in_flight() as usize;
        let room = room(&connection, &bitrate);
        if queue.is_none() && on_the_way + picture.packed.len() >= room {
            queue = Some(Queue { left: on_the_way, moving: None });
            host.stage.crowded(id);
        }
        if on_the_way >= room + KEYFRAME_ROOM {
            flow = Flow::Behind;
            continue;
        }
        let mut payload =
            VideoHeader { keyframe: picture.keyframe, sequence, sent_at: EPOCH.elapsed().as_micros() as u64 }.encode();
        payload.extend_from_slice(&picture.packed);
        let length = payload.len();
        match video.try_send(Frame { channel: Channel::Video, payload, took_us: 0, lost: 0 }) {
            Ok(()) => flow = Flow::Synced,
            Err(TrySendError::Full(_)) => {
                flow = Flow::Behind;
                continue;
            }
            Err(TrySendError::Closed(_)) => return,
        }
        // The encoder may have begun a picture or two before it was told to wait.
        if let Some(waiting) = &mut queue {
            waiting.left += length;
        }
        sequence = sequence.wrapping_add(1);
        bitrate.sent(length as i64);
        sent.1 += length;
        sent.2 += 1;
        if sent.0.elapsed() >= Duration::from_secs(10) {
            let seconds = sent.0.elapsed().as_secs_f64();
            log::info!(
                "Sent {:.0} kbps in {:.1} fps",
                sent.1 as f64 * 8.0 / seconds / 1000.0,
                f64::from(sent.2) / seconds
            );
            sent = (Instant::now(), 0, 0);
        }
    }
}

/// How many bytes of pictures may be on their way to the phone: what the link carries in a round trip with nothing
/// queued, and in `QUEUE_MS`.
fn room(connection: &Connection, bitrate: &RateControl) -> usize {
    let round_trip = connection.rtt_ms().saturating_sub(connection.path_queue_ms().unwrap_or(0));
    ROOM_FLOOR.max((round_trip as usize + QUEUE_MS) * bitrate.bitrate() as usize / 8000)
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
    if control.send(control_frame(ControlResponse::Launcher(contents))).is_err() {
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
    fn phase(&self) -> SessionPhase {
        match (self.admission.admitted(), self.session_ready) {
            (true, true) => SessionPhase::Session,
            (true, false) => SessionPhase::Admitted,
            (false, _) => SessionPhase::Admission,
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
        if !self.admission.admitted()
            || matches!(request, ControlRequest::Admission(AdmissionRequest::RequestPairing {}))
        {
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
            // One encoder serves every phone, at the operating one's rate; each hears the sound or not.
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
            ControlRequest::Stage(StageRequest::Launcher { cached_icons }) => self.fetch_launcher(cached_icons),
            ControlRequest::Stage(StageRequest::OpenApp { path }) if self.operating => {
                let platform = Arc::clone(&self.host.platform);
                self.reply_later(async move {
                    let event = match platform.open(&path).await {
                        Ok(()) => StageWindow::Shown {},
                        Err(failure) => StageWindow::LaunchFailed { failure },
                    };
                    Some(control_frame(ControlResponse::StageWindow(event)))
                });
            }
            ControlRequest::Stage(StageRequest::ShowWindow { id }) if self.operating => {
                let platform = Arc::clone(&self.host.platform);
                self.reply_later(async move {
                    let event = match platform.show(id).await {
                        true => StageWindow::Shown {},
                        false => StageWindow::LaunchFailed { failure: Failure::WindowGone {} },
                    };
                    Some(control_frame(ControlResponse::StageWindow(event)))
                });
            }
            // A window closed by its id is answered with the launcher as it is without it.
            ControlRequest::Stage(StageRequest::CloseWindow { id }) if self.operating => {
                let platform = Arc::clone(&self.host.platform);
                self.reply_later(async move {
                    let closed = platform.close(id).await;
                    id?;
                    if !closed {
                        return Some(control_frame(ControlResponse::ActionFailed { failure: Failure::StillOpen {} }));
                    }
                    Some(control_frame(ControlResponse::Launcher(platform.launcher().await?)))
                });
            }
            // An observing client's typing, unlocking, clipboard and windows are ignored until it takes control.
            ControlRequest::Text(_)
            | ControlRequest::LeaveTextInput {}
            | ControlRequest::Unlock { .. }
            | ControlRequest::SetPasteboard { .. }
            | ControlRequest::Stage(_) => {}
            // A keyframe for one client is one for every client: they share the encoder.
            ControlRequest::RequestKeyframe {} => self.host.platform.keyframe(),
            ControlRequest::Leave {} => {
                self.left = true;
                self.stopped = true;
            }
            ControlRequest::Agent(command) => {
                let agents = Arc::clone(&self.host.agents);
                let reply: Arc<dyn AgentReplySink> = Arc::new(SessionReplySink(self.control.clone()));
                let session_id = self.id.to_string();
                tokio::spawn(async move {
                    agents.handle(&session_id, command, reply).await;
                });
            }
            // The client asks every host; this one has no developer tools to relay to it.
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
                self.send_control(
                    ControlResponse::Admission(AdmissionResponse::PasswordRequired { user: self.user() }),
                    false,
                );
            }
            Step::Check(checking) => {
                let events = self.events.clone();
                tokio::spawn(async move { events.send(Event::Checked(checking.await)).ok() });
            }
            Step::Refuse(reason) => self.refuse(ControlResponse::Admission(AdmissionResponse::Failed { reason })),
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
        let viewer = Viewer::new(self.peer.clone(), name, Rate::of(&options.stream), hears, tell);
        let bitrate = viewer.bitrate();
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
            Arc::clone(&self.host),
            self.id,
            self.video.clone(),
            Arc::clone(&self.connection),
            self.events.clone(),
            bitrate,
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
            self.host.platform.lift();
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
            InputEvent::Touch { x, y, finger, phase } => {
                self.host.platform.touch(x as f32, y as f32, finger, phase as u8);
            }
        }
    }

    /// The phone's report of how the pictures arrived, every quarter second, which the encoder's bitrate follows.
    fn handle_report(&mut self, payload: Vec<u8>) {
        if !self.session_ready {
            return self.violation("report before the session started");
        }
        let Some(report) = decode_receiver_report(payload) else {
            return self.violation("unreadable report");
        };
        self.host.stage.report(self.id, report, self.connection.path_queue_ms());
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

    /// Tells the client the display's size after it turned, for which the platform starts the encoder again.
    fn display_changed(&mut self, size: Option<Size>) {
        if let Some(size) = size
            && self.phase() == SessionPhase::Session
        {
            self.host.stage.restarted();
            self.send_control(ControlResponse::Display(display_size(size)), false);
        }
    }

    /// Gives the operating client what was copied on the device, for its own pasteboard.
    fn copied(&mut self, text: String) {
        if self.phase() == SessionPhase::Session && self.operating && !text.is_empty() && text.len() <= MAX_PASTEBOARD {
            self.send_control(ControlResponse::Pasteboard { text }, false);
        }
    }

    fn lock_changed(&mut self) {
        if self.phase() == SessionPhase::Session {
            self.send_control(ControlResponse::ScreenLock { user: self.lock_user() }, false);
        }
    }

    /// Tells the operating client when focus moves into an editor, out of every one, or the same editor's caret moves.
    fn text_input_changed(&mut self, input: TextInput) {
        if self.phase() != SessionPhase::Session || !self.operating {
            return;
        }
        let told = std::mem::replace(&mut self.told_text_input, input);
        if input == told || (input.state.is_none() && told.state.is_none()) {
            return;
        }
        let focused = input.state.is_some() && !(told.state.is_some() && input.focuses == told.focuses);
        self.send_control(ControlResponse::TextInput { state: input.state, focused }, false);
    }

    fn check_deadlines(&mut self) {
        if self.closing_since.is_some_and(|since| since.elapsed() >= CLOSING_TIMEOUT) {
            self.stopped = true;
        }
        if self.phase() == SessionPhase::Admission && self.began.elapsed() >= ADMISSION_TIMEOUT {
            self.stopped = true;
        }
    }

    /// Whose password the host takes: the device's lock screen's, which has no user name of its own to show.
    fn user(&self) -> HostUser {
        HostUser { name: self.host.computer_name.clone(), picture: None, computer_name: self.host.computer_name.clone() }
    }

    fn lock_user(&self) -> Option<HostUser> {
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
        if self.operating {
            self.host.platform.lift();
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
