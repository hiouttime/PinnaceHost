//! One session as it runs on the device: its pictures and sound out, input in, and what its phone hears of the device.
//! The connection, admission and who may operate are the shared host's (`pinnace_host_common`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use pinnace_host_common::agents::AgentReplySink;
use pinnace_host_common::{Link, Media, Reply, Start, Tell};
use pinnace_protocol::codec::{
    AudioCodec, Blob, ControlRequest, ControlResponse, DisplayMode, DisplayRequest, DisplaySize, Failure, InputEvent,
    Integer, MenuItem, MenuRequest, MenuSource, ReceiverReport, SessionOptions, SessionRole, StageRequest,
    StageWindow, UnlockFailure, UnlockTarget, fits_pasteboard,
};
use pinnace_protocol::rate::RateControl;
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc::error::TrySendError;
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;

use crate::host::Host;
use crate::platform::{Fit, Picture, Platform, Size, TextInput, lock};
use crate::stage::{Joined, Rate};
use crate::vibration::Player;

/// What may be on the way beyond `Sender::video_room` before pictures are dropped: a keyframe, and what the encoder had
/// begun.
const KEYFRAME_ROOM: usize = 256 << 10;
/// How often a phone whose pictures were held back is looked at.
const LOOK_AFTER: Duration = Duration::from_millis(10);
/// How long a keyframe asked for may take before it is asked for again.
const KEYFRAME_WAIT: Duration = Duration::from_secs(1);
/// How long a new size of a phone's view stays before the device follows it: a window sends each one it is dragged through.
const SETTLING: Duration = Duration::from_millis(250);
/// How soon a vibration is looked at again: one the system had yet to write down is found, and the end of one that went on.
const VIBRATION_LOOK: Duration = Duration::from_millis(250);

/// The pointer clients draw (`Blob.cursor`), an arrow as Android's own is: the system draws none for the input the host
/// sends it, and never says what one would look like.
const POINTER: &[u8] = include_bytes!("pointer.png");

/// What the session hears from the rest of the host.
pub enum Event {
    /// The device was locked or unlocked.
    Lock,
    /// Another app came to the front, or the home screen did.
    Front,
    /// A prompt for the password came up or went.
    Prompt,
    TextInput(TextInput),
    /// Text was copied on the device.
    Copied(String),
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

/// Work that ends with what holds it.
struct Task(JoinHandle<()>);

impl Task {
    fn spawn(work: impl Future<Output = ()> + Send + 'static) -> Self {
        Task(tokio::spawn(work))
    }
}

impl Drop for Task {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub struct Session {
    host: Arc<Host>,
    link: Link<Event>,
    operating: bool,
    /// What the phone sees and hears of the device whoever operates it.
    following: Vec<Task>,
    /// Sends the device's sound while this session's phone hears it.
    sound: Option<Task>,
    /// Sends how the device vibrates while this session's phone operates it.
    vibration: Option<Task>,
    /// Whether this session's phone takes Opus, the only sound this host sends.
    opus: bool,
    /// What fits this session's phone's view, which the device shows while the phone operates it.
    fit: Option<Fit>,
    /// Gives the device a new `fit` once it has stayed for a moment.
    fitting: Option<Task>,
    /// The ids of the shortcuts this session's phone was last sent for each menu; it opens them by index.
    shortcuts: Arc<Mutex<HashMap<MenuSource, Vec<String>>>>,
    told_text_input: TextInput,
}

/// Sends each picture the platform encodes, from a keyframe on. Once as much is on its way as the link carries in time,
/// the encoder waits until half of it has arrived (`Stage::crowded`), so what the phone sees stays current, and goes on,
/// at what the link carried if it fills up again right after. Where that isn't enough, as for a phone that only watches,
/// nothing is sent, a keyframe neither, until then; then one keyframe resyncs the phone. A keyframe asked for at once
/// would be the largest picture on the longest queue, and each takes the place of the one before it, so on a slow link
/// none would ever arrive whole.
async fn send_pictures(
    mut pictures: broadcast::Receiver<Arc<Picture>>,
    host: Arc<Host>,
    id: u64,
    media: Media,
    tell: Tell<Event>,
    bitrate: Arc<RateControl>,
) {
    let mut flow = Flow::Syncing(Instant::now());
    let mut queue: Option<Queue> = None;
    let mut sent = (Instant::now(), 0usize, 0u32);
    let mut looks = tokio::time::interval(LOOK_AFTER);
    looks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        let received = tokio::select! {
            received = pictures.recv() => received,
            // A still screen or a waiting encoder brings no picture to look by.
            _ = looks.tick(), if queue.is_some() || !matches!(flow, Flow::Synced) => {
                let on_the_way = media.path.video_in_flight();
                let cleared = on_the_way <= media.path.video_room(bitrate.bitrate().unsigned_abs()) / 2;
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
                return tell.failed(Failure::Other { detail: "the screen stopped".into() });
            }
        };
        if matches!(flow, Flow::Behind) || !picture.keyframe && matches!(flow, Flow::Syncing(_)) {
            continue;
        }
        let on_the_way = media.path.video_in_flight();
        let room = media.path.video_room(bitrate.bitrate().unsigned_abs());
        if queue.is_none() && on_the_way + picture.packed.len() >= room {
            queue = Some(Queue { left: on_the_way, moving: None });
            host.stage.crowded(id);
        }
        if on_the_way >= room + KEYFRAME_ROOM {
            flow = Flow::Behind;
            continue;
        }
        let length = picture.packed.len();
        match media.try_send_video(picture.keyframe, &picture.packed) {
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

/// Sends the device's sound as it comes.
async fn send_sounds(mut sounds: broadcast::Receiver<Vec<u8>>, media: Media) {
    loop {
        match sounds.recv().await {
            Ok(packet) => media.send_audio(packet),
            Err(RecvError::Lagged(_)) => {}
            Err(RecvError::Closed) => return,
        }
    }
}

/// Sends how the device vibrates, looking at each start and stop of its motor and for a while after.
async fn send_vibrations(platform: Arc<Platform>, reply: Reply) {
    let mut vibrating = platform.subscribe_vibrating();
    let mut player = Player::default();
    loop {
        let on = *vibrating.borrow_and_update();
        let dump = platform.vibrations().await.unwrap_or_default();
        if let Some(pattern) = player.look(&dump, on, Instant::now()) {
            reply.control(ControlResponse::Vibration { pattern });
        }
        let again = tokio::time::timeout(VIBRATION_LOOK, vibrating.changed()).await;
        if again.is_err() && !on && !player.is_playing() && vibrating.changed().await.is_err() {
            return;
        }
    }
}

/// Tells the session what changes on the device.
async fn follow(host: Arc<Host>, tell: Tell<Event>) {
    let mut locked = host.platform.subscribe_locked();
    let mut text_input = host.platform.subscribe_text_input();
    let mut front = host.platform.subscribe_front();
    let mut prompt = host.platform.subscribe_prompt();
    let mut display = host.platform.subscribe_display();
    let mut copied = host.platform.subscribe_copied();
    loop {
        tokio::select! {
            Ok(()) = locked.changed() => tell.event(Event::Lock),
            Ok(()) = text_input.changed() => tell.event(Event::TextInput(*text_input.borrow_and_update())),
            Ok(()) = front.changed() => tell.event(Event::Front),
            Ok(()) = prompt.changed() => tell.event(Event::Prompt),
            Ok(()) = display.changed() => {
                // The platform starts the encoder again for it. The video's size goes first, by which the client knows
                // the first picture of the new size.
                if let Some(size) = *display.borrow_and_update() {
                    host.stage.restarted();
                    tell.response(ControlResponse::Display(display_size(size)));
                }
            }
            Ok(text) = copied.recv() => tell.event(Event::Copied(text)),
            else => return,
        }
    }
}

impl Session {
    /// Puts this session on the stage's one stream, which every phone watches (`Stage::join`). The sound goes out as Opus
    /// only: a phone that takes just AAC-ELD hears none.
    pub fn begin(
        host: Arc<Host>,
        link: Link<Event>,
        options: SessionOptions,
        role: SessionRole,
    ) -> Result<(Self, Start), Failure> {
        let opus = options.audio_codecs.contains(&AudioCodec::Opus);
        if !opus && !options.audio_codecs.contains(&AudioCodec::AacEld) {
            return Err(Failure::UnsupportedCodecs {});
        }
        let not_ready = || Failure::Other { detail: "the screen is not ready yet".into() };
        let size = host.platform.display().ok_or_else(not_ready)?;
        let mut session = Session {
            link,
            operating: false,
            following: Vec::new(),
            sound: None,
            vibration: None,
            opus,
            fit: fit(&options.display),
            fitting: None,
            shortcuts: Arc::default(),
            told_text_input: TextInput::default(),
            host: Arc::clone(&host),
        };
        // Subscribed before joining, so the keyframe a join asks for is among this session's pictures, and the sound
        // it starts among its sound.
        let pictures = host.platform.subscribe_pictures();
        let hears = session.hear(options.stream.audio);
        let link = &session.link;
        let Joined { codec, controller, bitrate } =
            host.stage.join(link, &options, hears, role == SessionRole::Control).ok_or(Failure::UnsupportedCodecs {})?;
        log::info!("Client {}'s pictures go by {:?}", link.id, link.media.path.path_kind());
        let sending = send_pictures(pictures, Arc::clone(&host), link.id, link.media.clone(), link.tell.clone(), bitrate);
        session.following = vec![Task::spawn(sending), Task::spawn(follow(host, link.tell.clone()))];
        let start = Start {
            display: display_size(size),
            video_codec: codec,
            audio_codec: if opus { AudioCodec::Opus } else { AudioCodec::AacEld },
            fixed_display: false,
            controller,
        };
        Ok((session, start))
    }

    fn platform(&self) -> Arc<Platform> {
        Arc::clone(&self.host.platform)
    }

    /// Takes the new size of the phone's view, which the device follows once it has stayed for a moment. A watching
    /// phone's counts once it operates. Every phone hears a new size as the display takes it; this one hears the size
    /// again, changed or not, once the apps there are drawn for it.
    fn resize(&mut self, request: &DisplayRequest) {
        self.fit = fit(request).or(self.fit);
        let (platform, reply, fit) = (self.platform(), self.link.reply.clone(), self.fit);
        self.fitting = Some(Task::spawn(async move {
            tokio::time::sleep(SETTLING).await;
            if let Some(fit) = fit {
                platform.fit(fit);
            }
            platform.settled().await;
            if let Some(size) = platform.display() {
                reply.control(ControlResponse::Display(display_size(size)));
            }
        }));
    }

    /// Starts or stops sending the device's sound to this phone, which hears it only as Opus: whether it hears it now.
    fn hear(&mut self, on: bool) -> bool {
        let hears = on && self.opus;
        if !hears {
            self.sound = None;
        } else if self.sound.is_none() {
            let sounds = self.host.platform.subscribe_sounds();
            self.sound = Some(Task::spawn(send_sounds(sounds, self.link.media.clone())));
        }
        hears
    }

    /// Sends the shortcuts of the app `source` is a menu of as its items.
    fn fetch_shortcuts(&self, source: MenuSource) {
        let (platform, sent) = (self.platform(), Arc::clone(&self.shortcuts));
        self.reply_later(async move {
            let Some(shortcuts) = platform.shortcuts(&source).await else {
                return Some(ControlResponse::Menu { source, items: vec![], failure: Some(Failure::Changed {}) });
            };
            lock(&sent).insert(source.clone(), shortcuts.iter().map(|shortcut| shortcut.id.clone()).collect());
            let items = shortcuts
                .into_iter()
                .map(|shortcut| MenuItem {
                    title: shortcut.title,
                    is_enabled: true,
                    mark: None,
                    shortcut: None,
                    submenu: None,
                    icon: shortcut.icon.and_then(|png| BASE64.decode(png).ok()),
                })
                .collect();
            Some(ControlResponse::Menu { source, items, failure: None })
        });
    }

    /// Opens the shortcut the phone was sent at `item` of the menu `source`, whichever app is in front by now.
    fn open_shortcut(&self, source: &MenuSource, item: &[Integer]) {
        let id = match item {
            [Integer(index)] => usize::try_from(*index)
                .ok()
                .and_then(|index| lock(&self.shortcuts).get(source)?.get(index).cloned()),
            _ => None,
        };
        let Some(id) = id else { return self.link.reply.failed(Failure::Changed {}) };
        let platform = self.platform();
        self.reply_later(async move { failed(platform.open_shortcut(&id).await) });
    }

    /// Sends what `response` comes to once it does, while the session goes on.
    fn reply_later(&self, response: impl Future<Output = Option<ControlResponse>> + Send + 'static) {
        let reply = self.link.reply.clone();
        tokio::spawn(async move {
            if let Some(response) = response.await {
                reply.control(response);
            }
        });
    }

    fn unlock(&self, password: String, target: UnlockTarget) {
        match target {
            UnlockTarget::Prompt if self.host.platform.prompt().is_none() => {
                return self.link.reply.control(ControlResponse::UnlockFailed { reason: UnlockFailure::PromptGone });
            }
            UnlockTarget::Screen if !self.host.platform.locked() => {
                return self.link.reply.control(ControlResponse::ScreenLock { user: None });
            }
            _ => {}
        }
        let (trust, platform, key) = (Arc::clone(&self.host.common.trust), self.platform(), self.link.key.clone());
        self.reply_later(async move {
            let reason = match (trust.check_unlock(&key, password).await, target) {
                (Err(reason), _) => reason,
                (Ok(password), UnlockTarget::Screen) => {
                    platform.unlock(&password);
                    return None;
                }
                (Ok(password), UnlockTarget::Prompt) => {
                    if platform.answer_prompt(&password).await {
                        return None;
                    }
                    UnlockFailure::PromptGone
                }
            };
            Some(ControlResponse::UnlockFailed { reason })
        });
    }

    /// Tells the operating phone of the prompt it can answer, or that it is gone.
    fn tell_prompt(&self) {
        if self.operating {
            let prompt = self.host.platform.prompt();
            let pattern = prompt.as_ref().is_some_and(|prompt| prompt.pattern);
            let text = prompt.map(|prompt| prompt.text);
            self.link.reply.control(ControlResponse::AuthPrompt { text, pattern });
        }
    }

    /// Tells the operating phone when focus moves into an editor, out of every one, or the same editor's caret moves.
    fn tell_text_input(&mut self, input: TextInput) {
        if !self.operating {
            return;
        }
        let told = std::mem::replace(&mut self.told_text_input, input);
        if input == told || (input.state.is_none() && told.state.is_none()) {
            return;
        }
        let focused = input.state.is_some() && !(told.state.is_some() && input.focuses == told.focuses);
        self.link.reply.control(ControlResponse::TextInput { state: input.state, focused });
    }
}

impl pinnace_host_common::Session for Session {
    type Event = Event;

    fn started(&mut self) {
        self.link.reply.control(ControlResponse::MenuBar(self.host.platform.front()));
    }

    /// A phone that starts operating is sent the pointer to draw, gives the device its shape and hears where the text
    /// focus is, of the prompt that is up and how the device vibrates; one that stops hears no more of them.
    fn operate(&mut self, operating: bool) {
        self.operating = operating;
        self.fitting = None;
        self.vibration = None;
        self.told_text_input = TextInput::default();
        if !operating {
            return self.host.platform.lift();
        }
        self.link.reply.blob(Blob::Cursor { png: POINTER.to_vec() });
        self.vibration = Some(Task::spawn(send_vibrations(self.platform(), self.link.reply.clone())));
        if let Some(fit) = self.fit {
            self.host.platform.fit(fit);
        }
        self.tell_text_input(self.host.platform.text_input());
        self.tell_prompt();
    }

    fn request(&mut self, request: ControlRequest) {
        let platform = self.platform();
        match request {
            ControlRequest::TakeControl {} => self.host.stage.take_control(self.link.id),
            ControlRequest::ResizeDisplay(request) => {
                self.host.stage.show_as(self.link.id, request.mode);
                self.resize(&request);
            }
            // One encoder serves every phone, at the operating one's rate; each hears the sound or not.
            ControlRequest::SetStream(options) => {
                let hears = self.hear(options.audio);
                self.host.stage.set_stream(self.link.id, Rate::of(&options), hears);
            }
            // A keyframe for one phone is one for every phone: they share the encoder.
            ControlRequest::RequestKeyframe {} => platform.keyframe(),
            ControlRequest::Text(text) => platform.text(&text),
            ControlRequest::LeaveTextInput {} => platform.leave_text_input(),
            ControlRequest::Unlock { password, target } => self.unlock(password, target),
            ControlRequest::SetPasteboard { text } => platform.put_clipboard(&text),
            ControlRequest::Stage(StageRequest::OpenApp { path }) => {
                self.reply_later(async move { Some(shown(platform.open(&path).await)) });
            }
            ControlRequest::Stage(StageRequest::ShowWindow { id }) => {
                self.reply_later(async move { Some(shown(platform.show(id).await)) });
            }
            // A window closed by its id is answered with the launcher as it is without it.
            ControlRequest::Stage(StageRequest::CloseWindow { id }) => self.reply_later(async move {
                if !platform.close(id).await {
                    return Some(ControlResponse::ActionFailed { failure: Failure::StillOpen {} });
                }
                id?;
                Some(ControlResponse::Launcher(platform.launcher().await?))
            }),
            ControlRequest::Stage(StageRequest::AppInfo {}) => {
                self.reply_later(async move { failed(platform.app_info().await) });
            }
            ControlRequest::Menu(MenuRequest::Fetch { source }) => self.fetch_shortcuts(source),
            ControlRequest::Menu(MenuRequest::Press { source, item }) => self.open_shortcut(&source, &item),
            request => self.link.reply.unserved(request),
        }
    }

    fn input(&mut self, event: InputEvent) {
        let platform = &self.host.platform;
        match event {
            InputEvent::Pointer { x, y, buttons } => platform.pointer(x as f32, y as f32, buttons),
            InputEvent::Scroll { x, y, dx, dy, phase } => {
                platform.scroll(x as f32, y as f32, dx as f32, dy as f32, phase as u8);
            }
            InputEvent::Magnify { x, y, amount, phase } => {
                platform.magnify(x as f32, y as f32, amount as f32, phase as u8);
            }
            InputEvent::Key { keysym, down } => platform.key(keysym, down),
            InputEvent::Touch { x, y, finger, phase } => platform.touch(x as f32, y as f32, finger, phase as u8),
        }
    }

    fn report(&mut self, report: ReceiverReport) {
        self.host.stage.report(self.link.id, report, self.link.media.path.path_queue_ms());
    }

    fn event(&mut self, event: Event) {
        let reply = &self.link.reply;
        match event {
            Event::Lock => reply.control(ControlResponse::ScreenLock { user: self.host.locked_user() }),
            Event::Front => reply.control(ControlResponse::MenuBar(self.host.platform.front())),
            Event::Prompt => self.tell_prompt(),
            Event::TextInput(input) => self.tell_text_input(input),
            Event::Copied(text) => {
                if self.operating && fits_pasteboard(&text) {
                    reply.control(ControlResponse::Pasteboard { text });
                }
            }
        }
    }

    fn end(self, left: bool) {
        if self.operating {
            self.host.platform.lift();
        }
        self.host.stage.leave(self.link.id, !left);
    }
}

/// What a phone is shown: the device's own display as it is, if it asked for that; else what fits its view, a tablet's
/// display where there is room for one, or its shape for the device's own, no longer than leaves a phone's apps the width
/// they are laid out for. `None` for a small one near square, which leaves the device as it is, as they have no layout
/// for that.
fn fit(request: &DisplayRequest) -> Option<Fit> {
    if request.mode == DisplayMode::FullScreen {
        return Some(Fit::Own);
    }
    let (width, height) = (request.size.width.0 as f32, request.size.height.0 as f32);
    if request.size.is_large() {
        return Some(Fit::Tablet { width, height, scale: request.scale as f32 });
    }
    let aspect = width / height;
    (aspect >= 1.2 || aspect <= 1.0 / 1.2).then_some(Fit::Shape(aspect.clamp(0.4, 2.5)))
}

/// How opening an app or a task went, told once it is on screen.
fn shown(opened: Result<(), Failure>) -> ControlResponse {
    let event = opened.map_or_else(|failure| StageWindow::LaunchFailed { failure }, |()| StageWindow::Shown {});
    ControlResponse::StageWindow(event)
}

/// What is said of an action that went wrong; one that didn't shows by itself.
fn failed(done: Result<(), Failure>) -> Option<ControlResponse> {
    done.err().map(|failure| ControlResponse::ActionFailed { failure })
}

fn display_size(size: Size) -> DisplaySize {
    DisplaySize { width: Integer(i64::from(size.width)), height: Integer(i64::from(size.height)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_view_fits_a_tablets_display_the_devices_own_shape_or_nothing() {
        let asked = |width: i64, height: i64, mode| {
            fit(&DisplayRequest { size: DisplaySize { width: Integer(width), height: Integer(height) }, mode, scale: 3.0 })
        };
        assert_eq!(asked(393, 786, DisplayMode::Windowed), Some(Fit::Shape(0.5)));
        assert_eq!(asked(620, 600, DisplayMode::Windowed), Some(Fit::Tablet { width: 620.0, height: 600.0, scale: 3.0 }));
        assert_eq!(asked(500, 490, DisplayMode::Windowed), None);
        assert_eq!(asked(620, 600, DisplayMode::FullScreen), Some(Fit::Own));
        assert_eq!(asked(500, 490, DisplayMode::FullScreen), Some(Fit::Own));
    }
}
