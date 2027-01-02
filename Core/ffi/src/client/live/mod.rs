//! A session with one host, from the first look for it to the person leaving: connecting, connecting again when the
//! network drops it, pairing, who operates the host, the display and the stream asked for, and what the host says of its
//! windows and its lock screen. The app shows what changes, draws the pictures and plays the sound its relay hands it, and
//! passes on what its person does.

pub mod apps;
pub mod files;
pub mod script;
pub mod unlock;

use std::convert::Infallible;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use pinnace_protocol::files::Transfer;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use self::apps::{Apps, AppsState, Stage, WindowSwitch, Windows};
use self::files::{FileTransfer, Files, OutgoingFile};
use self::unlock::{Unlock, UnlockState};
use super::display::{StreamArea, display_request, has_room_for_more};
use super::keys::{BY_COMMAND, COMMAND, Shortcut, host_key};
use super::paths::{AfarProgress, HostPaths, HostUpdateOutcome};
use super::relay::{RelayClient, RelayNews};
use super::session::{Admitter, PairingAnswer, PairingPrompt, SessionStart};
use super::stream::StreamChoice;
use super::traits::{HostTraits, host_traits};
use super::{ClientError, NetworkLink, Route, StreamSample};
use crate::codec::{
    AudioCodec, Blob, CaptureSource, ClientInfo, ControlRequest, ControlResponse, Controller, DeviceKind, DisplayMode,
    DisplayRequest, DisplaySize, DragItem, DragRequest, Failure, FileMessage, HostFeature, HostInfo, InputEvent, Integer,
    LauncherWindow, MenuItem, MenuRequest, MenuSource, SessionOptions, SessionRole, StageRequest, StageWindow,
    StreamOptions, StreamQuality, TextInputState, TouchPhase, UnlockTarget, VideoCodec,
};
use crate::{Carrier, PathKind, RUNTIME, UpdateStage, on_runtime};

/// A dropped session is looked for again at once, then this long after each try, until `LOOKED_FOR` after it was lost.
const PAUSE: Duration = Duration::from_secs(2);
const LOOKED_FOR: Duration = Duration::from_secs(120);
/// A host waits up to 30 s for a cold-launched app's first window, so an answer later than this isn't coming.
const LAUNCH_LIMIT: Duration = Duration::from_secs(40);
const MENU_LIMIT: Duration = Duration::from_secs(5);
/// How long the files that finished stay listed.
const FILES_SHOWN: Duration = Duration::from_secs(3);
/// Closing the connection can drop a request still on its way, so a session left on purpose stays open this long.
const LEAVING: Duration = Duration::from_millis(300);
/// How long after a click the host's focus can still come of it, and how far beside the input, in the client's points.
const CLICK_LASTS: Duration = Duration::from_millis(1500);
const CLICK_SLACK: f64 = 16.0;
const LEFT_BUTTON: u8 = 1;

/// A connection to the host under way, with what lets this device in and what it takes.
#[derive(uniffi::Record)]
pub struct SessionDial {
    pub relay: Arc<RelayClient>,
    /// The keys the host may present and be trusted without pairing.
    pub known_keys: Vec<String>,
    /// The host's login password, once the person gave it. It goes only to a host known by its key, or one that proved in
    /// this connection that it is the one whose screen the person sees.
    pub password: Option<String>,
    /// This device decodes 4:4:4 video in hardware.
    pub full_chroma: bool,
    pub hdr: bool,
    /// What the host may ask this device to capture for it.
    pub captures: Vec<CaptureSource>,
}

/// The app's part in a session.
#[uniffi::export(with_foreign)]
#[async_trait::async_trait]
pub trait SessionApp: Send + Sync {
    /// Dials the host; `None` when this device has no key to connect with.
    async fn dial(&self) -> Option<SessionDial>;
}

/// How far connecting has come, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, uniffi::Enum)]
pub enum ConnectionStage {
    ChoosingRoute,
    Authenticating,
    PreparingDisplay,
}

/// Where a session stands.
#[derive(Debug, Clone, uniffi::Enum)]
pub enum SessionPhase {
    Idle,
    Connecting { stage: ConnectionStage },
    /// Pairing asks the person, who answers with `answer_pairing`.
    Pairing { prompt: PairingPrompt },
    /// The host is checking what the person answered.
    Verifying,
    /// Another device, named `controller`, operates the host: the person chooses with `answer_role`.
    ChoosingRole { controller: String },
    Live,
    /// The network let go of a live session, and the host is looked for again.
    Reconnecting,
    Ended { error: ClientError },
    /// An outdated host is updating itself, to be connected to once it did.
    Updating { stage: UpdateStage },
    /// The host didn't update, so there is still no connecting to it.
    NotUpdated { outcome: HostUpdateOutcome },
}

/// What the session goes by.
#[derive(Debug, Clone, uniffi::Record)]
pub struct SessionWay {
    pub route: Option<Route>,
    pub link: Option<NetworkLink>,
}

/// The transport and the stream as they are now.
#[derive(Debug, Clone, PartialEq, Default, uniffi::Record)]
pub struct StreamStats {
    #[uniffi(default)]
    pub path_kind: Option<PathKind>,
    #[uniffi(default)]
    pub carrier: Option<Carrier>,
    #[uniffi(default)]
    pub video_codec: Option<VideoCodec>,
    #[uniffi(default)]
    pub quality: Option<StreamQuality>,
    /// Bits a second that came in lately.
    #[uniffi(default)]
    pub throughput: Option<Integer>,
    /// Pictures a second that came in lately: the host sends one only when the screen changed.
    pub frame_rate: Integer,
    /// Milliseconds.
    #[uniffi(default)]
    pub queue_delay: Option<Integer>,
    #[uniffi(default)]
    pub round_trip: Option<Integer>,
    /// How late a picture is when it arrives: the wait in the host's queue plus half the round trip.
    #[uniffi(default)]
    pub frame_latency: Option<Integer>,
    #[uniffi(default)]
    pub received_bytes: i64,
    /// Seconds from connecting to the first picture.
    #[uniffi(default)]
    pub connect_elapsed: Option<f64>,
}

impl StreamStats {
    fn add(&mut self, sample: &StreamSample) {
        let span = sample.milliseconds.0.max(1);
        self.throughput = Some(Integer(sample.bytes.0 * 8000 / span));
        self.frame_rate = Integer((sample.frames.0 * 1000 + span / 2) / span);
        self.queue_delay = Some(sample.queue_delay);
        self.round_trip = sample.round_trip;
        self.frame_latency = sample.round_trip.map(|trip| Integer(sample.queue_delay.0 + trip.0 / 2));
        self.path_kind = Some(sample.path_kind);
        self.received_bytes += sample.bytes.0;
    }
}

/// What changed in a session.
#[derive(Debug, Clone, uniffi::Enum)]
pub enum SessionChange {
    Phase { phase: SessionPhase },
    /// The host with `key` let this device in, saying `host` of itself.
    Admitted { host: HostInfo, key: String },
    /// The host took a password the person typed. The app keeps it if they allow that, and says so with `set_password`.
    PasswordTaken { password: String },
    /// The kept password didn't let this device in, so it is out of date.
    PasswordRefused { password: String },
    Way { way: SessionWay },
    /// How far the look from afar has come, while connecting.
    Afar { progress: AfarProgress },
    Stats { stats: StreamStats },
    /// What the last second brought, over a way that may cost.
    Traffic { bytes: Integer, link: NetworkLink },
    /// The session's display. A `fixed` one is the host's own monitor, which stays as it is: there is no mode, size or
    /// More Content to ask for.
    Display { size: DisplaySize, fixed: bool },
    /// The display is changing size or mode: the last picture is best held over the stream until `Reshaped`, and for
    /// `limit_ms` at most.
    Reshaping { limit_ms: u32 },
    /// The display is as it was asked for. `resized` when a picture of its new size is still to come.
    Reshaped { resized: bool },
    /// Which device operates the host. Only that one sends it input, opens apps, unlocks it or sizes the display.
    Operating { controller: Controller },
    /// The host's focused text input. `keyboard` says whether the on-screen keyboard follows: up when the person's own
    /// click focused it, down when focus left every one.
    TextInput { state: Option<TextInputState>, keyboard: Option<bool> },
    Apps { state: AppsState },
    Windows { windows: Option<Windows> },
    Unlock { state: UnlockState },
    Files { files: Vec<FileTransfer> },
    Picture { blob: Blob },
    /// What the host said that is the app's alone: its pasteboard, vibration, Touch Bar, portholes, the files dragged on
    /// it, and what it wants captured.
    Heard { response: ControlResponse },
}

/// Why a menu read from the host didn't come.
#[derive(Debug, Clone, PartialEq, thiserror::Error, uniffi::Error)]
pub enum MenuError {
    /// Another read of the same menu took its place.
    #[error("cancelled")]
    Cancelled,
    #[error("the session ended")]
    Disconnected,
    #[error("the host isn't responding")]
    NotResponding,
    #[error("{failure:?}")]
    Failed { failure: Failure },
}

/// What an Android device does by its own buttons and gestures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum AndroidControl {
    Back,
    Home,
    RecentApps,
    Notifications,
    QuickSettings,
    Screenshot,
}

impl AndroidControl {
    /// The X11 keysym the host takes for it: mostly a media key's, as X keyboards have no phone's.
    fn keysym(self) -> u32 {
        match self {
            AndroidControl::Back => 0x1008_FF26,
            AndroidControl::Home => 0x1008_FF18,
            AndroidControl::RecentApps => 0x1008_FF7F,
            AndroidControl::Notifications => 0x1008_11BC,
            AndroidControl::QuickSettings => 0x1008_1243,
            AndroidControl::Screenshot => 0xFF61,
        }
    }
}

pub(crate) const ESCAPE: u32 = 0xFF1B;

/// What the app shows the stream in.
#[derive(Debug, Clone, Copy, PartialEq, uniffi::Record)]
pub struct SessionView {
    pub area: StreamArea,
    pub mode: DisplayMode,
    pub more_content: bool,
}

/// A session with one host.
#[derive(uniffi::Object)]
pub struct LiveSession {
    core: Arc<Core>,
    changes: tokio::sync::Mutex<UnboundedReceiver<SessionChange>>,
}

struct Core {
    app: Arc<dyn SessionApp>,
    client: ClientInfo,
    /// Where the host's app icons are kept, one PNG for each app.
    icons: PathBuf,
    live: Mutex<Live>,
}

struct Live {
    core: Weak<Core>,
    changes: UnboundedSender<SessionChange>,
    run: Option<Running>,
    relay: Option<Arc<RelayClient>>,
    phase: SessionPhase,
    /// The host lets this device's session run; not while it is looked for again.
    ready: bool,
    /// When a dropped session stops being looked for.
    until: Option<Instant>,
    began: Option<Instant>,
    traits: HostTraits,
    takes_files: bool,
    unlocks: bool,
    pairing: Option<oneshot::Sender<PairingAnswer>>,
    role: Option<oneshot::Sender<Option<SessionRole>>>,
    controller: Controller,
    view: SessionView,
    display: Option<DisplaySize>,
    fixed: bool,
    /// The display last asked for.
    asked: Option<DisplayRequest>,
    /// That display is still to come.
    awaited: bool,
    choice: StreamChoice,
    /// The stream last asked for.
    streamed: Option<StreamOptions>,
    link: Option<NetworkLink>,
    stats: StreamStats,
    held: u8,
    /// The person holds ⌘ down on the host.
    command: bool,
    /// Where on the display, and when, this device last let go of the left button or a finger.
    click: Option<(f64, f64, Instant)>,
    menus: Vec<(MenuSource, oneshot::Sender<Result<Vec<MenuItem>, MenuError>>)>,
    behind_porthole: bool,
    apps: Apps,
    unlock: Unlock,
    files: Files,
    told: Told,
}

/// What the app was last told, for it to hear only of changes.
#[derive(Default)]
struct Told {
    apps: AppsState,
    windows: Option<Windows>,
    unlock: UnlockState,
    files: Vec<FileTransfer>,
    stats: StreamStats,
}

struct Running(JoinHandle<()>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Closes the connection however its end comes, as the app may hold it too.
struct Dialed(SessionDial);

impl Drop for Dialed {
    fn drop(&mut self) {
        self.0.relay.close();
    }
}

#[uniffi::export]
impl LiveSession {
    /// A session not begun. `client` is how this device introduces itself, `kind` what the host was last known to be, and
    /// `icons` the folder its app icons are kept in.
    #[uniffi::constructor]
    pub fn new(
        app: Arc<dyn SessionApp>,
        client: ClientInfo,
        kind: Option<DeviceKind>,
        icons: String,
        view: SessionView,
        choice: StreamChoice,
    ) -> Arc<Self> {
        let (changes, inbox) = mpsc::unbounded_channel();
        let live = |core: &Weak<Core>| Live {
            core: core.clone(),
            changes,
            run: None,
            relay: None,
            phase: SessionPhase::Idle,
            ready: false,
            until: None,
            began: None,
            traits: host_traits(kind),
            takes_files: false,
            unlocks: false,
            pairing: None,
            role: None,
            controller: Controller::Nobody {},
            view,
            display: None,
            fixed: false,
            asked: None,
            awaited: false,
            choice,
            streamed: None,
            link: None,
            stats: StreamStats::default(),
            held: 0,
            command: false,
            click: None,
            menus: Vec::new(),
            behind_porthole: false,
            apps: Apps::default(),
            unlock: Unlock::default(),
            files: Files::default(),
            told: Told::default(),
        };
        let core = Arc::new_cyclic(|core| Core { app, client, icons: icons.into(), live: Mutex::new(live(core)) });
        RUNTIME.spawn_blocking({
            let core = core.clone();
            move || core.read_icons()
        });
        Arc::new(LiveSession { core, changes: tokio::sync::Mutex::new(inbox) })
    }

    /// The next change, in the order they came; `None` once the session was left and all of it is told.
    pub async fn next_change(&self) -> Option<SessionChange> {
        self.changes.lock().await.recv().await
    }

    /// Connects, afresh if there is a session already.
    pub fn connect(&self) {
        self.core.connect();
    }

    /// Has an outdated host update itself over `paths`, then connects.
    pub fn update_and_connect(&self, paths: Arc<HostPaths>) {
        let core = self.core.clone();
        self.core.with(|live| {
            live.reset();
            live.enter(SessionPhase::Updating { stage: UpdateStage::Checking });
            live.run = Some(Running(RUNTIME.spawn(async move {
                let on_stage = |stage| core.with(|live| live.enter(SessionPhase::Updating { stage }));
                match paths.update_and_wait(on_stage).await {
                    HostUpdateOutcome::Restarted => core.connect(),
                    outcome => core.with(|live| live.enter(SessionPhase::NotUpdated { outcome })),
                }
            })));
        });
    }

    /// Drops the connection without a word to the host, which holds the session a while for a device that lost it.
    pub fn disconnect(&self) {
        self.core.with(|live| {
            live.reset();
            live.give_up_files();
            live.enter(SessionPhase::Idle);
        });
    }

    /// Tells the host this session is left on purpose, so it puts itself back at once, then disconnects for good: nothing
    /// more changes.
    pub async fn leave(&self) {
        self.send(ControlRequest::Leave {});
        on_runtime(async { tokio::time::sleep(LEAVING).await }).await;
        self.disconnect();
        self.core.live().changes = mpsc::unbounded_channel().0;
    }

    /// Answers what pairing asks.
    pub fn answer_pairing(&self, answer: PairingAnswer) {
        self.core.with(|live| {
            let Some(asked) = live.pairing.take() else { return };
            if answer != PairingAnswer::Cancel {
                live.enter(SessionPhase::Verifying);
            }
            let _ = asked.send(answer);
        });
    }

    /// Whether to watch or take over from the device operating the host; `None` leaves it alone and ends connecting.
    pub fn answer_role(&self, role: Option<SessionRole>) {
        self.core.with(|live| {
            if let Some(asked) = live.role.take() {
                let _ = asked.send(role);
            }
        });
    }

    /// Sends a request that needs nothing kept here.
    pub fn send(&self, request: ControlRequest) {
        self.core.with(|live| live.send(request));
    }

    /// Makes this device the one operating the host; the one that did watches from then on.
    pub fn take_control(&self) {
        self.send(ControlRequest::TakeControl {});
    }

    /// The area, mode or density the stream is shown in, which the host's display follows while this device operates it.
    pub fn set_view(&self, view: SessionView) {
        self.core.with(|live| {
            live.view = view;
            live.fit_display();
        });
    }

    /// What the stream is chosen by, which goes to the host whenever it comes to something else.
    pub fn set_stream(&self, choice: StreamChoice) {
        self.core.with(|live| {
            live.choice = choice;
            live.fit_stream();
        });
    }

    /// Whether the app shows a porthole in place of the host's display.
    pub fn set_behind_porthole(&self, behind: bool) {
        self.core.with(|live| live.behind_porthole = behind);
    }

    /// Asks for a keyframe, for a view that was just put up and has no picture yet.
    pub fn refresh_picture(&self) {
        self.send(ControlRequest::RequestKeyframe {});
    }

    /// A picture is on screen; the first tells how long connecting took.
    pub fn pictured(&self) {
        self.core.with(|live| {
            if let Some(began) = live.began.take() {
                live.stats.connect_elapsed = Some(began.elapsed().as_secs_f64());
            }
        });
    }

    // Input

    // The keys are this device's, and become the host's as they come in.

    /// Sends an input event, dropped unless this device operates the host.
    pub fn input(&self, event: InputEvent) {
        self.core.with(|live| match event {
            InputEvent::Key { keysym, down } => live.key(live.host_key(keysym), down),
            event => live.input(event),
        });
    }

    /// Taps `keysym` with `modifiers` held.
    pub fn tap_key(&self, keysym: u32, modifiers: Vec<u32>) {
        self.core.with(|live| live.tap_key(keysym, &live.host_keys(&modifiers)));
    }

    pub fn tap_shortcut(&self, shortcut: Shortcut) {
        self.core.with(|live| {
            let (keysym, modifiers) = shortcut.keys(live.traits.has_command_key);
            live.tap_key(keysym, modifiers);
        });
    }

    /// Types `text` with `modifiers` held. The text and the input events share one stream, so they stay in order.
    pub fn type_text(&self, text: String, modifiers: Vec<u32>) {
        self.core.with(|live| {
            if !live.is_operating() {
                return;
            }
            let modifiers = live.host_keys(&modifiers);
            modifiers.iter().for_each(|keysym| live.key(*keysym, true));
            live.send(ControlRequest::Text(text));
            modifiers.iter().rev().for_each(|keysym| live.key(*keysym, false));
        });
    }

    pub fn press(&self, control: AndroidControl) {
        self.core.with(|live| {
            live.tap_key(control.keysym(), &[]);
            match control {
                AndroidControl::Notifications | AndroidControl::QuickSettings => live.apps.shade_open = true,
                // The window opened last may not be in front after these.
                AndroidControl::Back | AndroidControl::Home | AndroidControl::RecentApps => {
                    live.apps.shade_open = false;
                    live.apps.state.shows_window = false;
                }
                AndroidControl::Screenshot => {}
            }
        });
    }

    // Windows, apps and menus

    /// Asks for the windows and apps again; the old ones stay until the answer arrives.
    pub fn load_launcher(&self) {
        self.core.load_launcher();
    }

    /// Opens an app, full screen on the session's display.
    pub fn open_app(&self, path: String, name: String) {
        self.core.launch(StageRequest::OpenApp { path: path.clone() }, |apps| apps.open(path, name));
    }

    /// Brings a window to the session's display, full screen.
    pub fn show_window(&self, window: LauncherWindow) {
        self.core.launch(StageRequest::ShowWindow { id: window.id }, |apps| apps.show(&window));
    }

    /// Stops waiting for the window being put there, uncovering the stream.
    pub fn stop_waiting(&self) {
        self.core.with(|live| live.apps.stop_waiting());
    }

    /// Stops waiting for the window, and takes the one still opening for none this device picked.
    pub fn drop_pick(&self) {
        self.core.with(|live| live.apps.drop_pick());
    }

    /// Takes a step through the window switcher; the window to bring up, when the step picks another than the one shown.
    pub fn switch_window(&self, step: WindowSwitch) -> Option<LauncherWindow> {
        self.core.with(|live| live.apps.switch(step))
    }

    /// Points the window switcher at the window in place `index` of `Windows.shown_first`.
    pub fn point_switcher(&self, index: u32) {
        self.core.with(|live| live.apps.state.switching = Some(index));
    }

    /// The launcher covers the notifications this device opened.
    pub fn close_shade(&self) {
        self.core.with(|live| live.apps.shade_open = false);
    }

    /// Shows a failure nothing else on screen can.
    pub fn show_failure(&self, failure: Failure) {
        self.core.with(|live| live.apps.fail(failure));
    }

    pub fn dismiss_failure(&self) {
        self.core.with(|live| live.apps.state.failure = None);
    }

    /// Reads a menu's current items, a title of the menu bar or the one the Dock shows for an app. Each open asks again,
    /// so enabled and checked states are never stale.
    pub async fn load_menu(&self, source: MenuSource) -> Result<Vec<MenuItem>, MenuError> {
        let read = self.core.with(|live| {
            if let Some(index) = live.menus.iter().position(|(loading, _)| *loading == source) {
                let _ = live.menus.swap_remove(index).1.send(Err(MenuError::Cancelled));
            }
            let (answer, read) = oneshot::channel();
            if live.ready {
                live.menus.push((source.clone(), answer));
                live.send(ControlRequest::Menu(MenuRequest::Fetch { source }));
            }
            read
        });
        match on_runtime(async { tokio::time::timeout(MENU_LIMIT, read).await }).await {
            Ok(answer) => answer.unwrap_or(Err(MenuError::Disconnected)),
            Err(_) => Err(MenuError::NotResponding),
        }
    }

    // The lock screen and authentication prompts

    /// The password kept for the host, or that none is.
    pub fn set_password(&self, password: Option<String>) {
        self.core.with(|live| live.unlock.set_password(password));
    }

    /// Unlocks the host with the password the person typed, or the kept one. Asked only of a host that lists `unlock`:
    /// another would say again that it is locked, which is nothing new.
    pub fn unlock(&self, typed: Option<String>) {
        self.core.with(|live| {
            if live.unlocks && let Some(password) = live.unlock.unlock(typed) {
                live.send(ControlRequest::Unlock { password, target: UnlockTarget::Screen });
            }
        });
    }

    /// Answers the host's authentication prompt with the password the person typed, or the kept one.
    pub fn answer_prompt(&self, typed: Option<String>) {
        self.core.with(|live| {
            if let Some(password) = live.unlock.answer(typed) {
                live.send(ControlRequest::Unlock { password, target: UnlockTarget::Prompt });
            }
        });
    }

    /// Says yes to the host's prompt that asks for no more than that.
    pub fn approve_prompt(&self) {
        self.core.with(|live| {
            if live.unlock.approve() {
                live.send(ControlRequest::ApprovePrompt {});
            }
        });
    }

    /// Escape closes the host's authentication prompt, as its own Cancel does.
    pub fn cancel_prompt(&self) {
        self.core.with(|live| live.tap_key(ESCAPE, &[]));
    }

    // Files

    /// Sends files to the host's Downloads folder, one at a time. They wait while a dropped session is looked for again.
    pub fn send_files(&self, files: Vec<OutgoingFile>) {
        self.core.with(|live| {
            live.files.add(files);
            live.send_files();
        });
    }

    /// Pastes the files copied on this device into the app in front on the host: they are sent, go onto its pasteboard once
    /// it has them all, and ⌘V is pressed there unless the person did something else on the host meanwhile. `copy` is this
    /// device's number for its last copy. False when the host is to paste what it has: it has these, or a newer copy of
    /// its own, or there are no files, or it takes none.
    pub fn paste_files(&self, copy: Integer, files: Vec<OutgoingFile>) -> bool {
        self.core.with(|live| {
            let takes = live.is_operating() && live.takes_files && live.traits.places_files;
            let waits = takes && live.files.paste(copy, files);
            live.send_files();
            waits
        })
    }

    /// The host said that something was copied there, `copy` being this device's number for its last copy by then.
    pub fn host_copied(&self, copy: Integer) {
        self.core.with(|live| live.files.host_copied(copy));
    }

    /// The person drags `files` of this device's over the picture, none when the drag is of the host's own. Answers them as
    /// a `drag.enter` tells the host of them, which asks for none before `drop_files`.
    pub fn carry_files(&self, files: Vec<OutgoingFile>) -> Vec<DragItem> {
        self.core.with(|live| live.files.carry(files))
    }

    /// The person let go of the drag over the host, at fractions `x`, `y` of the picture: it asks for those of the files
    /// carried there that are taken.
    pub fn drop_files(&self, x: f64, y: f64) {
        self.core.with(|live| {
            live.files.drop();
            live.send(ControlRequest::Drag(DragRequest::Drop { x, y }));
        });
    }

    /// Takes a file the host said was dragged there, by its number, to `path`, where nothing is yet. Whether all of it came.
    pub async fn fetch(&self, transfer: u32, path: String) -> bool {
        let fetched = self.core.with(|live| live.fetch(transfer, path.into()));
        fetched.await.unwrap_or(false)
    }

    /// Gives up the files going and every one waiting.
    pub fn stop_files(&self) {
        self.core.with(Live::give_up_files);
    }
}

impl Drop for LiveSession {
    fn drop(&mut self) {
        self.core.with(Live::reset);
    }
}

/// The person, as pairing asks them.
struct Person {
    core: Arc<Core>,
    known_keys: Vec<String>,
}

#[async_trait::async_trait]
impl Admitter for Person {
    fn knows_host(&self, key: String) -> bool {
        self.known_keys.contains(&key)
    }

    async fn ask(&self, prompt: PairingPrompt) -> PairingAnswer {
        let answer = self.core.with(|live| {
            if let PairingPrompt::Password { wrong: true, .. } = prompt {
                if let Some(password) = live.unlock.turned_down() {
                    live.tell(SessionChange::PasswordRefused { password });
                }
            }
            let (asked, answer) = oneshot::channel();
            live.pairing = Some(asked);
            live.enter(SessionPhase::Pairing { prompt });
            answer
        });
        answer.await.unwrap_or(PairingAnswer::Cancel)
    }
}

impl Core {
    /// Changes the session, then tells the app what came of it.
    fn with<R>(self: &Arc<Self>, change: impl FnOnce(&mut Live) -> R) -> R {
        let mut live = self.live();
        let result = change(&mut live);
        self.publish(&mut live);
        result
    }

    fn publish(self: &Arc<Self>, live: &mut Live) {
        let files_finished = live.files.is_done() && live.files.shown() != live.told.files;
        live.publish();
        if files_finished {
            self.later(FILES_SHOWN, |live| {
                if live.files.is_done() {
                    live.files.clear_finished();
                }
            });
        }
    }

    fn live(&self) -> MutexGuard<'_, Live> {
        self.live.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn later(self: &Arc<Self>, after: Duration, change: impl FnOnce(&mut Live) + Send + 'static) {
        let core = Arc::downgrade(self);
        RUNTIME.spawn(async move {
            tokio::time::sleep(after).await;
            if let Some(core) = core.upgrade() {
                core.with(change);
            }
        });
    }

    fn connect(self: &Arc<Self>) {
        self.with(|live| {
            live.reset();
            live.began = Some(Instant::now());
            live.enter(SessionPhase::Connecting { stage: ConnectionStage::ChoosingRoute });
            live.run = Some(Running(RUNTIME.spawn(self.clone().run())));
        });
    }

    fn load_launcher(self: &Arc<Self>) {
        let core = self.clone();
        RUNTIME.spawn_blocking(move || {
            let cached_icons = core.icon_files().into_iter().map(|(path, _)| path).collect();
            core.with(|live| live.send(ControlRequest::Stage(StageRequest::Launcher { cached_icons })));
        });
    }

    /// Waits for what `begin` names, until the host answers `request` or too long passes.
    fn launch(self: &Arc<Self>, request: StageRequest, begin: impl FnOnce(&mut Apps)) {
        self.with(|live| {
            begin(&mut live.apps);
            live.send(ControlRequest::Stage(request));
        });
        self.limit_launch();
    }

    fn limit_launch(self: &Arc<Self>) {
        let launch = self.live().apps.launch;
        self.later(LAUNCH_LIMIT, move |live| live.apps.give_up(launch));
    }

    /// Looks for the host and runs a session with it, again while a live one drops, until it ends for good.
    async fn run(self: Arc<Self>) {
        loop {
            let error = self.converse().await;
            let pause = self.with(|live| live.dropped(error));
            match pause {
                Some(pause) => tokio::time::sleep(pause).await,
                None => return,
            }
        }
    }

    /// Runs one connection to its end.
    async fn converse(self: &Arc<Self>) -> ClientError {
        let Some(dial) = self.app.dial().await.map(Dialed) else { return ClientError::NoDeviceKey };
        let relay = dial.0.relay.clone();
        let mut news = relay.follow();
        self.with(|live| {
            live.relay = Some(relay.clone());
            live.unlock.set_password(dial.0.password.clone());
        });
        let mut held = pin!(self.hold(&relay, &dial.0));
        loop {
            tokio::select! {
                Err(error) = &mut held => return error,
                Some(news) = news.recv() => self.with(|live| live.hear_of(news, &relay)),
            }
        }
    }

    /// Goes from the host's first word to the session's end.
    async fn hold(self: &Arc<Self>, relay: &Arc<RelayClient>, dial: &SessionDial) -> Result<Infallible, ClientError> {
        let person = Arc::new(Person { core: self.clone(), known_keys: dial.known_keys.clone() });
        let admission = relay.admit(self.client.clone(), dial.password.clone(), true, person).await?;
        let other = admission.host.controller.clone();
        let asked = self.with(|live| {
            live.admitted(admission.host, relay.host_key().unwrap_or_default());
            if let Some(password) = admission.accepted_password {
                live.tell(SessionChange::PasswordTaken { password });
            }
            other.map(|controller| {
                let (asked, answer) = oneshot::channel();
                live.role = Some(asked);
                live.enter(SessionPhase::ChoosingRole { controller });
                answer
            })
        });
        let role = match asked {
            Some(answer) => answer.await.ok().flatten().ok_or(ClientError::RoleDeclined)?,
            None => SessionRole::Control,
        };
        let options = self.with(|live| {
            live.reach(ConnectionStage::PreparingDisplay);
            live.options(dial, relay.link())
        });
        let start = relay.begin_session(options, role).await?;
        self.with(|live| live.started(start));
        loop {
            tokio::select! {
                response = relay.receive_control() => match response? {
                    ControlResponse::SessionFailed { failure } => return Err(ClientError::HostFailed { failure }),
                    response => {
                        let opens = matches!(response, ControlResponse::StageWindow(StageWindow::Awaiting { .. }));
                        let gained = self.with(|live| live.hear(response));
                        if opens {
                            self.limit_launch();
                        }
                        if gained {
                            self.load_launcher();
                        }
                    }
                },
                Some(blob) = relay.next_blob() => {
                    if let Blob::AppIcon { path, png } = &blob {
                        self.save_icon(path, png);
                    }
                    self.with(|live| live.tell(SessionChange::Picture { blob }));
                }
            }
        }
    }

    // The icons rarely change, and the host leaves out the ones kept here, so an icon an app's update changes stays the
    // old one until the device is removed and added again.

    fn icon_files(&self) -> Vec<(String, PathBuf)> {
        let files = std::fs::read_dir(&self.icons).into_iter().flatten().flatten();
        files.filter_map(|file| Some((icon_path(file.file_name().to_str()?)?, file.path()))).collect()
    }

    fn read_icons(self: &Arc<Self>) {
        for (path, file) in self.icon_files() {
            if let Ok(png) = std::fs::read(file) {
                self.with(|live| live.tell(SessionChange::Picture { blob: Blob::AppIcon { path, png } }));
            }
        }
    }

    fn save_icon(&self, path: &str, png: &[u8]) {
        let name = icon_name(path);
        // A longer name the file system wouldn't take; its icon is fetched again next time.
        if name.len() <= 255 {
            let _ = std::fs::create_dir_all(&self.icons).and_then(|()| std::fs::write(self.icons.join(name), png));
        }
    }
}

/// An app's path as a file's name: each byte that isn't a letter or a digit as `%` and its two digits.
fn icon_name(path: &str) -> String {
    path.bytes()
        .map(|byte| if byte.is_ascii_alphanumeric() { char::from(byte).to_string() } else { format!("%{byte:02X}") })
        .collect()
}

fn icon_path(name: &str) -> Option<String> {
    let mut bytes = Vec::new();
    let mut rest = name.as_bytes();
    while let Some((byte, after)) = rest.split_first() {
        (bytes, rest) = if *byte == b'%' {
            let digits = std::str::from_utf8(after.get(..2)?).ok()?;
            bytes.push(u8::from_str_radix(digits, 16).ok()?);
            (bytes, &after[2..])
        } else {
            bytes.push(*byte);
            (bytes, after)
        };
    }
    String::from_utf8(bytes).ok()
}

impl Live {
    fn tell(&self, change: SessionChange) {
        let _ = self.changes.send(change);
    }

    fn enter(&mut self, phase: SessionPhase) {
        self.phase = phase.clone();
        self.tell(SessionChange::Phase { phase });
    }

    fn send(&mut self, request: ControlRequest) {
        if request.operates() {
            self.files.acted();
        }
        if let Some(relay) = &self.relay {
            relay.send_request(request);
        }
    }

    fn is_operating(&self) -> bool {
        self.ready && self.controller == Controller::You {}
    }

    /// Unlocks the screen of a user who has no login password, with nobody asked, as this device comes to operate the
    /// host or the screen locks under it.
    fn open_lock(&mut self) {
        if self.is_operating() && self.unlocks && let Some(password) = self.unlock.open() {
            self.send(ControlRequest::Unlock { password, target: UnlockTarget::Screen });
        }
    }

    /// Tells the app what of the state it holds has changed.
    fn publish(&mut self) {
        let tablet = !self.traits.has_desktop && has_room_for_more(self.view.area, self.view.mode, false);
        self.apps.settle(Stage {
            traits: &self.traits,
            windowed: !self.fixed && self.view.mode == DisplayMode::Windowed,
            tablet,
            porthole: self.behind_porthole,
        });
        if self.told.apps != self.apps.state {
            self.told.apps = self.apps.state.clone();
            self.tell(SessionChange::Apps { state: self.told.apps.clone() });
        }
        if self.told.windows != self.apps.windows {
            self.told.windows = self.apps.windows.clone();
            self.tell(SessionChange::Windows { windows: self.told.windows.clone() });
        }
        if self.told.unlock != self.unlock.state {
            self.told.unlock = self.unlock.state.clone();
            self.tell(SessionChange::Unlock { state: self.told.unlock.clone() });
        }
        let files = self.files.shown();
        if self.told.files != files {
            self.told.files = files.clone();
            self.tell(SessionChange::Files { files });
        }
        if self.told.stats != self.stats {
            self.told.stats = self.stats.clone();
            self.tell(SessionChange::Stats { stats: self.stats.clone() });
        }
    }

    /// Lets go of the connection there is, keeping what a dropped session goes on with.
    fn disconnect(&mut self) {
        self.relay = None;
        self.ready = false;
        self.pairing = None;
        self.role = None;
        self.menus.clear();
        self.files.disconnected();
        // The host let go of its buttons and forgot the last click with the session.
        self.held = 0;
        self.command = false;
        self.click = None;
        self.streamed = None;
    }

    /// Ends the session there is, and forgets all it told.
    fn reset(&mut self) {
        self.run = None;
        self.disconnect();
        self.until = None;
        self.began = None;
        self.controller = Controller::Nobody {};
        self.display = None;
        self.fixed = false;
        self.asked = None;
        self.awaited = false;
        self.link = None;
        self.stats = StreamStats::default();
        self.apps.reset();
        self.unlock.reset();
        self.files.forget_paste();
    }

    /// How long to wait before looking for the host again, `None` when the session is over.
    fn dropped(&mut self, error: ClientError) -> Option<Duration> {
        let until = *self.until.get_or_insert_with(|| Instant::now() + if self.ready { LOOKED_FOR } else { Duration::ZERO });
        let first = self.ready;
        if error.is_network() && Instant::now() < until {
            log::warn!("The connection dropped ({error}); connecting again");
            self.disconnect();
            if first {
                self.enter(SessionPhase::Reconnecting);
            }
            return Some(if first { Duration::ZERO } else { PAUSE });
        }
        log::error!("The session ended: {error}");
        // The run that this ends is the one asking, and returns with the answer.
        self.reset();
        self.give_up_files();
        self.enter(SessionPhase::Ended { error });
        None
    }

    /// Connecting came this far, unless it is past that, or the host is looked for again without a word of each step.
    fn reach(&mut self, stage: ConnectionStage) {
        let is_past = match self.phase {
            SessionPhase::Connecting { stage: reached } => reached >= stage,
            _ => stage != ConnectionStage::PreparingDisplay,
        };
        if self.until.is_none() && !is_past {
            self.enter(SessionPhase::Connecting { stage });
        }
    }

    fn hear_of(&mut self, news: RelayNews, relay: &RelayClient) {
        match news {
            RelayNews::Ready => {
                self.reach(ConnectionStage::Authenticating);
                self.stats.path_kind = relay.path_kind();
                self.stats.carrier = relay.carrier();
                self.tell(SessionChange::Way { way: SessionWay { route: relay.route(), link: self.link } });
            }
            RelayNews::Link(link) => {
                self.link = Some(link);
                self.tell(SessionChange::Way { way: SessionWay { route: relay.route(), link: self.link } });
                self.fit_stream();
            }
            RelayNews::Sample(sample) => {
                self.stats.add(&sample);
                // The core moves the session to better ways as it finds them, so what it goes by is told every second.
                self.tell(SessionChange::Way { way: SessionWay { route: sample.route, link: self.link } });
                if sample.bytes.0 > 0 {
                    let link = self.link.unwrap_or(NetworkLink::Internet);
                    self.tell(SessionChange::Traffic { bytes: sample.bytes, link });
                }
            }
            RelayNews::Afar(progress) => {
                if self.until.is_none() {
                    self.tell(SessionChange::Afar { progress });
                }
            }
            RelayNews::File(FileMessage::Ask { transfer }) => self.give_file(transfer),
            RelayNews::File(message) => self.files.receive(message),
        }
    }

    fn admitted(&mut self, host: HostInfo, key: String) {
        self.traits = host_traits(Some(host.platform.device_kind()));
        self.takes_files = host.features.contains(&HostFeature::Files);
        self.unlocks = host.features.contains(&HostFeature::Unlock);
        self.unlock.screen_lock(host.locked.clone());
        self.unlock.show_prompt(None);
        self.tell(SessionChange::Admitted { host, key });
    }

    /// Asked for only as the host is about to make the display: by then the app has laid out where it shows the stream.
    fn options(&mut self, dial: &SessionDial, link: Option<NetworkLink>) -> SessionOptions {
        let display = self.requested_display();
        let stream = self.choice.options(link.unwrap_or(NetworkLink::Internet));
        self.asked = Some(display);
        self.streamed = Some(stream.clone());
        SessionOptions {
            display,
            stream,
            full_chroma: dial.full_chroma,
            hdr: dial.hdr,
            video_codecs: vec![VideoCodec::Hevc, VideoCodec::H264],
            audio_codecs: vec![AudioCodec::AacEld, AudioCodec::Opus],
            captures: dial.captures.clone(),
        }
    }

    fn started(&mut self, start: SessionStart) {
        self.ready = true;
        self.until = None;
        self.controller = Controller::Nobody {};
        self.stats.video_codec = Some(start.video_codec);
        self.display = Some(start.display);
        self.fixed = start.fixed_display;
        self.tell(SessionChange::Display { size: start.display, fixed: self.fixed });
        self.enter(SessionPhase::Live);
        // Covered or hidden while it connected.
        self.fit_stream();
        self.send_files();
    }

    fn requested_display(&self) -> DisplayRequest {
        let SessionView { area, mode, more_content } = self.view;
        display_request(area, mode, self.traits.has_desktop, more_content)
    }

    /// Asks for the display the view needs, when that is another.
    fn fit_display(&mut self) {
        let request = self.requested_display();
        if !self.is_operating() || self.fixed || self.asked == Some(request) {
            return;
        }
        self.asked = Some(request);
        // An Android device's own screen stays as it is whatever the area.
        if self.traits.has_desktop || request.mode != DisplayMode::FullScreen {
            self.awaited = true;
            self.reshape();
        }
        self.send(ControlRequest::ResizeDisplay(request));
    }

    /// An Android device waits longer, for its apps to draw themselves anew.
    fn reshape(&self) {
        self.tell(SessionChange::Reshaping { limit_ms: if self.traits.has_desktop { 2_000 } else { 5_000 } });
    }

    fn fit_stream(&mut self) {
        let stream = self.choice.options(self.link.unwrap_or(NetworkLink::Internet));
        if self.ready && self.streamed.as_ref() != Some(&stream) {
            self.streamed = Some(stream.clone());
            self.send(ControlRequest::SetStream(stream));
        }
    }

    /// Sends the next file waiting, unless one is going.
    fn send_files(&mut self) {
        if self.ready
            && self.takes_files
            && let Some((id, file, to_downloads, steps)) = self.files.next()
        {
            self.move_file(id, steps, move |transfer| {
                let sent = transfer.send(Path::new(&file.path), &file.name, to_downloads);
                file.discard();
                sent
            });
        }
    }

    fn fetch(&mut self, id: u32, path: PathBuf) -> oneshot::Receiver<bool> {
        let (answer, fetched) = oneshot::channel();
        if self.ready {
            let steps = self.files.fetch(id, path.file_name().unwrap_or_default().to_string_lossy().into_owned());
            self.tell_file(FileMessage::Ask { transfer: id });
            self.move_file(id, steps, move |transfer| {
                let taken = transfer.receive(&path, Some);
                let _ = answer.send(taken.is_ok());
                taken
            });
        }
        fetched
    }

    /// Has `work` move a file on a thread of its own, which answers the name it was kept under.
    fn move_file(
        &self,
        id: u32,
        steps: Receiver<FileMessage>,
        work: impl FnOnce(Transfer) -> io::Result<String> + Send + 'static,
    ) {
        let (relay, core, progress) = (self.relay.clone(), self.core.clone(), self.core.clone());
        let tell = move |message: FileMessage| relay.iter().for_each(|relay| relay.send_file(message.clone()));
        let progress = move |percent| {
            if let Some(core) = progress.upgrade() {
                core.with(|live| live.files.progress(id, percent));
            }
        };
        std::thread::spawn(move || {
            let kept = work(Transfer { id, steps, tell: Box::new(tell), progress: Box::new(progress) })
                .inspect_err(|error| log::warn!("A file didn't cross: {error}"));
            if let Some(core) = core.upgrade() {
                core.with(|live| {
                    live.files.finish(id, kept.ok());
                    live.paste_files();
                    live.send_files();
                });
            }
        });
    }

    /// Has the host paste the files copied here, if it now has them all.
    fn paste_files(&mut self) {
        if let Some((transfers, presses)) = self.files.pasted() {
            self.send(ControlRequest::CopyFiles { transfers });
            if presses {
                let (keysym, modifiers) = Shortcut::Paste.keys(self.traits.has_command_key);
                // Letting go of a ⌘ the person still holds would leave their next ⌘V a plain V.
                self.tap_key(keysym, if self.command { &[] } else { modifiers });
            }
        }
    }

    /// The host asks for a file let go of over it.
    fn give_file(&mut self, transfer: u32) {
        if self.files.asked(transfer) {
            return self.send_files();
        }
        self.tell_file(FileMessage::Cancel { transfer });
    }

    fn give_up_files(&mut self) {
        self.files.stop().into_iter().for_each(|transfer| self.tell_file(FileMessage::Cancel { transfer }));
    }

    fn tell_file(&self, message: FileMessage) {
        self.relay.iter().for_each(|relay| relay.send_file(message.clone()));
    }

    fn input(&mut self, event: InputEvent) {
        match event {
            InputEvent::Pointer { x, y, buttons } => {
                if self.held & !buttons & LEFT_BUTTON != 0 {
                    self.click = Some((x, y, Instant::now()));
                }
                if buttons & !self.held != 0 {
                    self.files.acted();
                }
                self.held = buttons;
            }
            InputEvent::Key { keysym, down } => {
                if down {
                    self.files.acted();
                }
                // The left one or the right.
                if keysym == COMMAND || keysym == COMMAND + 1 {
                    self.command = down;
                }
            }
            InputEvent::Touch { phase: TouchPhase::Began, .. } => self.files.acted(),
            InputEvent::Touch { x, y, phase: TouchPhase::Ended, .. } if !self.behind_porthole => {
                self.click = Some((x, y, Instant::now()));
            }
            _ => {}
        }
        if let Some(relay) = self.relay.as_ref().filter(|_| self.is_operating()) {
            relay.send_input(event);
        }
    }

    fn host_key(&self, keysym: u32) -> u32 {
        host_key(keysym, BY_COMMAND, self.traits.has_command_key)
    }

    fn host_keys(&self, keysyms: &[u32]) -> Vec<u32> {
        keysyms.iter().map(|keysym| self.host_key(*keysym)).collect()
    }

    fn key(&mut self, keysym: u32, down: bool) {
        self.input(InputEvent::Key { keysym, down });
    }

    fn tap_key(&mut self, keysym: u32, modifiers: &[u32]) {
        modifiers.iter().chain([&keysym]).for_each(|keysym| self.key(*keysym, true));
        [&keysym].into_iter().chain(modifiers.iter().rev()).for_each(|keysym| self.key(*keysym, false));
    }

    /// Takes what the host says once the session runs. Whether this device came to operate the host.
    fn hear(&mut self, response: ControlResponse) -> bool {
        match response {
            ControlResponse::Controller { controller, shows_window } => {
                let was_operating = self.is_operating();
                self.controller = controller.clone();
                let operating = self.is_operating();
                self.apps.controller_changed(operating, shows_window);
                self.tell(SessionChange::Operating { controller });
                if !operating {
                    self.tell(SessionChange::TextInput { state: None, keyboard: Some(false) });
                }
                if !operating || was_operating {
                    return false;
                }
                // The display is as the device that operated the host sized it: it takes this one's shape now.
                if self.asked.map(|asked| asked.size) != self.display {
                    self.asked = None;
                }
                self.fit_display();
                self.open_lock();
                return true;
            }
            ControlResponse::Display(size) => {
                let resized = self.display.replace(size) != Some(size);
                self.tell(SessionChange::Display { size, fixed: self.fixed });
                if resized {
                    self.reshape();
                }
                // The one asked for is there once a desktop tells its size, or an Android device tells it again, its apps
                // drawn for it.
                let is_there = if self.traits.has_desktop {
                    self.asked.is_some_and(|asked| asked.size == size)
                } else {
                    !resized
                };
                self.awaited &= !is_there;
                if !self.awaited {
                    self.tell(SessionChange::Reshaped { resized });
                }
            }
            ControlResponse::Quality(quality) => self.stats.quality = Some(quality),
            ControlResponse::MenuBar(bar) => self.apps.show_menu_bar(bar, &self.traits),
            ControlResponse::Menu { source, items, failure } => {
                if let Some(index) = self.menus.iter().position(|(loading, _)| *loading == source) {
                    let answer = failure.map_or(Ok(items), |failure| Err(MenuError::Failed { failure }));
                    let _ = self.menus.swap_remove(index).1.send(answer);
                }
            }
            ControlResponse::ActionFailed { failure } => self.apps.fail(failure),
            ControlResponse::Launcher(contents) => self.apps.list(contents),
            ControlResponse::StageWindow(event) => self.apps.stage(event, &self.traits),
            ControlResponse::TextInput { state, focused } => {
                let clicked = focused && state.as_ref().is_some_and(|state| self.was_clicked(state));
                if clicked {
                    self.click = None;
                }
                let keyboard = if state.is_none() { Some(false) } else { clicked.then_some(true) };
                self.tell(SessionChange::TextInput { state, keyboard });
            }
            ControlResponse::ScreenLock { user } => {
                if let Some(password) = self.unlock.screen_lock(user) {
                    self.tell(SessionChange::PasswordTaken { password });
                }
                self.open_lock();
            }
            ControlResponse::AuthPrompt { prompt } => self.unlock.show_prompt(prompt),
            ControlResponse::UnlockFailed { reason } => self.unlock.fail(reason),
            ControlResponse::TouchBar { .. }
            | ControlResponse::Pasteboard { .. }
            | ControlResponse::CaptureWanted { .. }
            | ControlResponse::RequestCameraKeyframe {}
            | ControlResponse::Porthole { .. }
            | ControlResponse::Dragging { .. }
            | ControlResponse::Vibration { .. } => self.tell(SessionChange::Heard { response }),
            // Said only before a session, or over a connection for conversations.
            ControlResponse::Hello { .. }
            | ControlResponse::Admission(_)
            | ControlResponse::SessionReady { .. }
            | ControlResponse::SessionFailed { .. }
            | ControlResponse::Agent(_)
            // The relay's own.
            | ControlResponse::Signal(_) => {}
        }
        false
    }

    /// Whether focus came to the input by the person's own click, rather than by the host moving it.
    fn was_clicked(&self, input: &TextInputState) -> bool {
        let Some((x, y, at)) = self.click else { return false };
        let (frame, area) = (input.frame.0, self.view.area);
        let near = |point: f64, start: f64, length: f64, across: f64| {
            let slack = CLICK_SLACK / across.max(1.0);
            (start - slack..=start + length + slack).contains(&point)
        };
        at.elapsed() < CLICK_LASTS
            && near(x, frame.x, frame.width, area.width)
            && near(y, frame.y, frame.height, area.height)
    }
}

#[cfg(test)]
mod tests;
