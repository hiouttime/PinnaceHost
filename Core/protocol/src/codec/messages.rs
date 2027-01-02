//! Section 5: control messages, CBOR on the control channel. A message is a map with one entry, from its case's index
//! to the case's fields, each keyed by its index. Indices follow declaration order, so reordering a field or a case
//! changes the wire format; new ones go at the end. A message without fields is an empty struct variant, which keeps
//! its `{index: {}}` shape.
//!
//! These types are the apps' own: UniFFI generates them for Swift and Kotlin, so each app works with them as they are
//! here, writing them with their `encode` and reading them with `decode_request` and `decode_response`. Their names are
//! chosen for what they generate: `max_fps` becomes `maxFps`, `Text(String)` becomes `text(String)`.

use serde::{Deserialize, Serialize};

use super::cbor;

/// Whether `text` is what a `setPasteboard` or `pasteboard` carries: some, and at most 128 KiB of UTF-8.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn fits_pasteboard(text: &str) -> bool {
    !text.is_empty() && text.len() <= 128 << 10
}

/// A count, size or index: `Int` in Swift, `Long` in Kotlin. The wire takes any CBOR integer, so its width is the
/// apps' choice.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Integer(pub i64);

#[cfg(feature = "uniffi")]
uniffi::custom_type!(Integer, i64, { lower: |value| value.0, try_lift: |value| Ok(Integer(value)) });

/// A rectangle on the wire: x, y, width and height as fields 0 to 3.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct WireRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// A `WireRect` that Swift sees as a `CGRect`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CgRect(pub WireRect);

#[cfg(feature = "uniffi")]
uniffi::custom_type!(CgRect, WireRect, { lower: |rect| rect.0, try_lift: |rect| Ok(CgRect(rect)) });

/// Client → host control messages, the CBOR on `Channel.control` (`Host/Protocol/v1.md`, section 5.1). Input
/// events and attachments aren't here: see `InputEvent` and `Blob`. Closing the relay connection ends the session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(deny_unknown_fields)]
pub enum ControlRequest {
    /// Pairing and login password authentication (`Host/Protocol/v1.md`, section 6).
    Admission(AdmissionRequest),
    /// Asks for a small picture of the host's screen as it is now, or of a locked Android device's wallpaper, answered
    /// with a `preview` blob.
    FetchPreview {},
    /// Starts the session. Every session shows the same display, made at the size of the first one's client; `role`
    /// says whether this one operates the host or watches.
    BeginSession { options: SessionOptions, role: SessionRole },
    /// Ends the session on purpose, so the host doesn't hold the display for a dropped connection.
    Leave {},
    /// Makes this session the one that operates the host; every session is told with `controller`.
    TakeControl {},
    /// Changes `SessionOptions.display`; only the operating session's is heard. Every session is sent `display`.
    ResizeDisplay(DisplayRequest),
    /// Changes `SessionOptions.stream` while the session runs.
    SetStream(StreamOptions),
    /// Asks for a keyframe, after the client could not decode the stream.
    RequestKeyframe {},
    /// Types `text` with the modifiers held, as if each character were typed on the host's keyboard.
    Text(String),
    /// Takes keyboard focus out of the text input it is in, as the client puts its keyboard away.
    LeaveTextInput {},
    /// Lists or controls apps and windows on the session's stage.
    Stage(StageRequest),
    /// Reads or chooses items of the menu bar or a Dock menu.
    Menu(MenuRequest),
    /// Refreshes or acts on the frontmost app's Touch Bar.
    TouchBar(TouchBarRequest),
    /// Types the host's login password into the lock screen or authentication prompt, once verified.
    Unlock { password: String, target: UnlockTarget },
    /// Puts `text` on the host's pasteboard; only the operating session's is heard.
    SetPasteboard { text: String },
    /// The client isn't sending what `captureWanted` asks for from `source`.
    CaptureFailed { source: CaptureSource, reason: CaptureFailure },
    /// Lists models or threads, starts a thread, or runs an action on a thread.
    Agent(AgentCommand),
    /// Relays the host's developer tools to this client's own device over tunnel frames.
    BridgeDevice(PairingAdvert),
    /// A message to the porthole `id`, in the porthole's own terms, such as `SimulatorsRequest`.
    Porthole {
        id: String,
        #[serde(with = "cbor::bytes")]
        message: Vec<u8>,
    },
    /// An ICE offer by the connection itself, for a better way to the host than the one it goes by, answered with
    /// `ControlResponse.signal`: the JSON a mailbox carries (`Host/Protocol/v1.md`, section 11).
    Signal(String),
    /// Puts files the client sent to be pasted, all of them kept by now, on the host's pasteboard; only the operating
    /// session's is heard. Done in order with the input, so a paste right after it pastes them.
    CopyFiles { transfers: Vec<u32> },
    /// Carries files between the client's drag and the host's.
    Drag(DragRequest),
    /// Answers the host's prompt that asks for no more than a yes, one without a method, with that.
    ApprovePrompt {},
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl ControlRequest {
    /// The CBOR a control frame carries. The core frames it, deflating it when big.
    pub fn encode(&self) -> Vec<u8> {
        cbor::to_vec(self).expect("a message the profile holds")
    }
}

impl ControlRequest {
    /// The phases this request may be sent in (section 6). A request outside them is a protocol violation.
    pub fn phases(&self) -> Vec<SessionPhase> {
        use SessionPhase::*;
        match self {
            Self::Admission(AdmissionRequest::RequestPairing {}) => vec![Admission, Admitted],
            Self::Admission(_) => vec![Admission],
            Self::BeginSession { .. } => vec![Admitted],
            Self::Leave {} => vec![Admitted, Starting, Session],
            Self::FetchPreview {} | Self::Agent(_) | Self::BridgeDevice(_) | Self::Signal(_) => vec![Admitted, Session],
            Self::TakeControl {}
            | Self::ResizeDisplay(_)
            | Self::SetStream(_)
            | Self::RequestKeyframe {}
            | Self::Text(_)
            | Self::LeaveTextInput {}
            | Self::Stage(_)
            | Self::Menu(_)
            | Self::TouchBar(_)
            | Self::Unlock { .. }
            | Self::SetPasteboard { .. }
            | Self::CaptureFailed { .. }
            | Self::Porthole { .. }
            | Self::CopyFiles { .. }
            | Self::Drag(_)
            | Self::ApprovePrompt {} => vec![Session],
        }
    }

    /// Whether only the session operating the host may send this once sessions run (section 5.1): what a watching one
    /// sends of it is ignored, as two devices operating at once would fight over the pointer and the window shown.
    pub fn operates(&self) -> bool {
        match self {
            Self::ResizeDisplay(_)
            | Self::Text(_)
            | Self::LeaveTextInput {}
            | Self::Unlock { .. }
            | Self::SetPasteboard { .. }
            | Self::CopyFiles { .. }
            | Self::Drag(_)
            | Self::ApprovePrompt {}
            | Self::Menu(MenuRequest::Press { .. } | MenuRequest::Fetch { source: MenuSource::Dock { .. } })
            | Self::TouchBar(TouchBarRequest::Press { .. } | TouchBarRequest::SetValue { .. })
            | Self::Agent(AgentCommand::Start { .. }) => true,
            Self::Stage(request) => !matches!(request, StageRequest::Launcher { .. }),
            Self::Agent(AgentCommand::Thread { action, .. }) => {
                !matches!(action, ThreadAction::Watch {} | ThreadAction::Unwatch {} | ThreadAction::FetchImage { .. })
            }
            Self::Admission(_)
            | Self::FetchPreview {}
            | Self::BeginSession { .. }
            | Self::Leave {}
            | Self::TakeControl {}
            | Self::SetStream(_)
            | Self::RequestKeyframe {}
            | Self::Menu(MenuRequest::Fetch { .. })
            | Self::TouchBar(TouchBarRequest::Fetch {})
            | Self::CaptureFailed { .. }
            | Self::Agent(AgentCommand::Threads { .. } | AgentCommand::Models { .. })
            | Self::BridgeDevice(_)
            | Self::Porthole { .. }
            | Self::Signal(_) => false,
        }
    }
}

/// The phases of a relay connection, in order (`Host/Protocol/v1.md`, section 6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SessionPhase {
    /// From the preambles until `hello`.
    Admission,
    /// After `hello`, until `beginSession`.
    Admitted,
    /// After `beginSession`, until `sessionReady`.
    Starting,
    /// After `sessionReady`.
    Session,
}

/// Pairing and authentication steps sent by the client during admission (`Host/Protocol/v1.md`, section 6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(deny_unknown_fields)]
pub enum AdmissionRequest {
    /// Asks a host that greeted with `hello` or `passwordRequired` to pair anyway, before `beginSession`.
    RequestPairing {},
    /// Answers `pairingRequired`: the host shows a code to type, and answers `enterCode`.
    RequestCode { client: ClientInfo },
    /// Starts an attempt at the typed code (`ClientCodeExchange`), answered with `codeExchange` or `codeRejected`.
    CodeExchange {
        #[serde(with = "cbor::bytes")]
        message: Vec<u8>,
    },
    /// Proves the client holds the exchange's key, answered with `codeConfirm` or `codeRejected`.
    CodeConfirm {
        #[serde(with = "cbor::bytes")]
        confirmation: Vec<u8>,
    },
    /// Answers `passwordRequired` with the host's login password, answered with `hello` or `failed`.
    Authenticate { password: String, client: ClientInfo },
}

/// Launcher and stage-window commands (`ControlRequest.stage`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(deny_unknown_fields)]
pub enum StageRequest {
    /// Lists open windows, Dock apps, and installed apps, followed by uncached `appIcon` and `windowThumbnail` blobs.
    Launcher { cached_icons: Vec<String> },
    /// Opens the app at `path` and puts its window full screen on the session's display.
    OpenApp { path: String },
    /// Brings window `id` to the session's display full screen.
    ShowWindow { id: u32 },
    /// Closes window `id`, or the active window on the session's display when `id` is nil.
    CloseWindow {
        #[cfg_attr(feature = "uniffi", uniffi(default = None))]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<u32>,
    },
    /// Opens the device's own page about the app in front. Only an Android host has one; the others ignore it. Answered
    /// with `actionFailed` only when it fails.
    AppInfo {},
}

/// Menu bar and Dock menu commands (`ControlRequest.menu`). Top-level menu bar titles are pushed automatically by the
/// host once the session starts and whenever the frontmost app changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(deny_unknown_fields)]
pub enum MenuRequest {
    /// Reads the items of `source`, answered with `ControlResponse.menu`.
    Fetch { source: MenuSource },
    /// Clicks the item at index path `item` of `source`; an Android host opens the shortcut it last listed there.
    /// Answered with `actionFailed` only when it fails.
    Press { source: MenuSource, item: Vec<Integer> },
}

/// Frontmost app Touch Bar commands (`ControlRequest.touchBar`). The host also pushes `touchBar` automatically when the
/// session starts and whenever the bar changes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(deny_unknown_fields)]
pub enum TouchBarRequest {
    /// Re-reads the frontmost app's Touch Bar and its tab previews.
    Fetch {},
    /// Presses the Touch Bar button at `path` in process `pid`.
    Press { pid: i32, path: Vec<Integer> },
    /// Sets the normalized `0...1` slider at `path` in process `pid`.
    SetValue { pid: i32, path: Vec<Integer>, value: f64 },
}

/// A drag of files that goes from one end's desktop to the other's (`ControlRequest.drag`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(deny_unknown_fields)]
pub enum DragRequest {
    /// A drag on the client comes over the picture at fractions `x`, `y` of it: the host begins one of its own there, of
    /// the client's `items`, which are still to come, or of its own, as they come back from the client. It goes where the
    /// pointer events holding files do (bit 3 of `buttons`). `frames` is where the client shows each of them, in fractions
    /// of the picture too, for the host to show and place it there.
    Enter { x: f64, y: f64, items: Vec<DragItem>, frames: Vec<CgRect> },
    /// The person lets go of the drag at `x`, `y`. From here on the host asks for each file that something there takes.
    Drop { x: f64, y: f64 },
    /// Ends the drag without dropping it, one that began on the host too, as it leaves the picture.
    Leave {},
}

/// A file in a drag, or a folder with all that is in it. The end that doesn't have it gets it with a `FileMessage.ask`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct DragItem {
    /// Its number on the file channel, which also tells whose it is.
    pub transfer: u32,
    pub name: String,
    pub is_folder: bool,
}

/// Coding-agent commands (`ControlRequest.agent`), answered with `ControlResponse.agent`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(deny_unknown_fields)]
pub enum AgentCommand {
    /// Lists threads of `provider`, or of every installed provider when nil.
    Threads {
        #[cfg_attr(feature = "uniffi", uniffi(default = None))]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
    },
    /// Creates a new thread in `cwd` without sending a prompt yet.
    Start {
        provider: String,
        #[cfg_attr(feature = "uniffi", uniffi(default = None))]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
    },
    /// Lists models, capabilities, and config options of `provider`.
    Models { provider: String },
    /// Performs `action` on thread `id` of `provider`.
    Thread { provider: String, id: String, action: ThreadAction },
}

/// What `thread` does to one thread.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(deny_unknown_fields)]
pub enum ThreadAction {
    /// Starts pushing the thread as `threadUpdate`s; the first has `reset` and every item of the thread.
    Watch {},
    /// Stops pushing the thread.
    Unwatch {},
    /// Sends one prompt, with the settings the client chose. They stay for the thread from this turn on. While a turn
    /// runs, the text is steered into it and the settings wait for the next turn. While the thread is worked on
    /// `elsewhere`, the prompt waits in `queued` until that ends.
    Prompt {
        text: String,
        #[serde(with = "cbor::byte_lists")]
        images: Vec<Vec<u8>>,
        settings: AgentSettings,
    },
    /// Answers the thread's request `request` with `decision`. `text` is the reason for a denial, which goes to the
    /// model as a steer. `answers` has one list per question, in the order the request gave them.
    Answer {
        request: String,
        decision: Decision,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        answers: Vec<Vec<String>>,
    },
    /// Interrupts the turn that runs.
    Interrupt {},
    Rename { title: String },
    /// Forks the thread into a new one, answered with `threadStarted`.
    Fork {},
    /// Reverts the thread to before the user item `before_item`, answered with `threadUpdate` and `reset`.
    Revert { before_item: String },
    /// Compacts the thread's context; its progress arrives as a compaction item.
    Compact {},
    /// Starts a code review of the thread, answered with `threadStarted`.
    Review { target: AgentReviewTarget },
    /// Asks for the image at `path` of one of the thread's items, answered with an `agentImage` blob. Only paths that
    /// appear in the thread's items are read.
    FetchImage { path: String },
    /// Writes `text` to the command item `item` that waits for input.
    TerminalInput { item: String, text: String },
    /// Takes the prompt `prompt` out of the thread's `queued`; one already sent stays sent.
    Unqueue { prompt: String },
    /// Ends the agent that has the thread open in a terminal (`AgentThread.in_terminal`), or the desktop app's agent that
    /// waits for an answer, so that the thread goes on from the phone. Refused while the thread is otherwise worked on
    /// `elsewhere`.
    TakeOver {},
}

/// The menu `fetchMenu` and `pressMenuItem` are about.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(deny_unknown_fields)]
pub enum MenuSource {
    /// Top-level menu `index` of the menu bar of app `pid`, a `MenuBar`'s. An Android app has none: there `index` is 0,
    /// and the menu is the app's shortcuts, which the device's own launcher shows when its icon is held.
    Bar { pid: i32, index: Integer },
    /// The menu of the Dock tile of the app at `path`, a `DockApp`'s, as a right-click opens it. The Mac shows it for
    /// about half a second as it is read. An Android device has no Dock: there it is the shortcuts of any app the
    /// launcher lists.
    Dock { path: String },
}

/// Host → client control messages, the CBOR on `Channel.control` (`Host/Protocol/v1.md`, section 5.2). Pictures,
/// such as the preview and app icons, arrive as `Blob`s instead.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(deny_unknown_fields)]
pub enum ControlResponse {
    /// Sent when an approved client connects, or once its password let it in.
    Hello { host: HostInfo },
    /// Pairing and password challenges or refusals during admission (section 6).
    Admission(AdmissionResponse),
    /// Sent once the session's display exists and its media is about to start, with the codecs the host chose.
    SessionReady {
        display: DisplaySize,
        video_codec: VideoCodec,
        audio_codec: AudioCodec,
        /// Whether the display is the host's own monitor, as the host could make none for the session: it is shown as
        /// `DisplayMode.fullScreen`, and no `resizeDisplay` changes it.
        #[cfg_attr(feature = "uniffi", uniffi(default = false))]
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        fixed_display: bool,
    },
    /// Sent if the host cannot start the session, or ends a running one (`endedAtHost`).
    SessionFailed { failure: Failure },
    /// Which session operates the host: sent right after `sessionReady`, and to every session whenever it changes.
    Controller { controller: Controller, shows_window: bool },
    /// The display after the operating session's `resizeDisplay`, sent to every session.
    Display(DisplaySize),
    /// What the video is sent as now; it changes as the bitrate follows the network.
    Quality(StreamQuality),
    /// The launcher's windows and apps, answering `StageRequest.launcher` or a window close.
    Launcher(LauncherContents),
    /// Lifecycle and traffic-light state of the window shown on the session's stage.
    StageWindow(StageWindow),
    /// The frontmost app's menu bar, pushed when the session starts and whenever the frontmost app changes.
    MenuBar(MenuBar),
    /// The items of `source`, or `failure` if reading that menu failed, answering `MenuRequest.fetch`.
    Menu {
        source: MenuSource,
        #[cfg_attr(feature = "uniffi", uniffi(default = []))]
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        items: Vec<MenuItem>,
        #[cfg_attr(feature = "uniffi", uniffi(default = None))]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure: Option<Failure>,
    },
    /// App `pid`'s Touch Bar, empty when it has none or it can't be read. Its tab previews arrive as blobs.
    TouchBar { pid: i32, items: Vec<TouchBarItem> },
    /// A menu press, window close, or Touch Bar action could not be done.
    ActionFailed { failure: Failure },
    /// Focus entered (`focused: true`), moved within (`focused: false`), or left (`state: None`) a text input on the
    /// session's display.
    TextInput {
        #[cfg_attr(feature = "uniffi", uniffi(default = None))]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        state: Option<TextInputState>,
        #[cfg_attr(feature = "uniffi", uniffi(default = false))]
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        focused: bool,
    },
    /// Whether the host's screen is locked, and whose password unlocks it (nil when unlocked).
    ScreenLock {
        #[cfg_attr(feature = "uniffi", uniffi(default = None))]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        user: Option<HostUser>,
    },
    /// The host's system authentication prompt the client can answer, or nil once it is gone, also when an answer to it
    /// came too late.
    AuthPrompt {
        #[cfg_attr(feature = "uniffi", uniffi(default = None))]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt: Option<AuthPrompt>,
    },
    /// `unlock` didn't type its password, so the screen or prompt remains as it was.
    UnlockFailed { reason: UnlockFailure },
    /// Something was copied on the host, sent to the operating session: its text for the client's pasteboard, empty when
    /// there is none to send, and the files copied, which the client may ask for.
    Pasteboard { text: String, items: Vec<DragItem> },
    /// What the host wants from the client's camera and microphone now; sent again whenever it changes.
    CaptureWanted {
        #[cfg_attr(feature = "uniffi", uniffi(default = None))]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        camera: Option<CameraWant>,
        microphone: bool,
    },
    /// The host couldn't decode the client camera's pictures and waits for a keyframe.
    RequestCameraKeyframe {},
    /// Coding-agent list, thread update, model list, or error.
    Agent(AgentEvent),
    /// A message from the porthole `id`, in the porthole's own terms.
    Porthole {
        id: String,
        #[serde(with = "cbor::bytes")]
        message: Vec<u8>,
    },
    /// How the host vibrates now, for the client to do the same in place of what it does, or nil to stop.
    Vibration {
        #[cfg_attr(feature = "uniffi", uniffi(default = None))]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pattern: Option<VibrationPattern>,
    },
    /// The ICE answer to the offer of a `ControlRequest.signal`, in the same JSON.
    Signal(String),
    /// The operating session's pointer drags these files on the host, for a client whose own desktop they may go on to.
    Dragging { items: Vec<DragItem> },
}

/// A vibration from its beginning, its steps one after another.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct VibrationPattern {
    pub steps: Vec<VibrationStep>,
    /// The step it goes on from after the last, over and over until the host says otherwise; nil to end there.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat_from: Option<u32>,
}

/// Intensities go from 0 to 1, the strongest the motor does, and sharpness from 0, a dull thud, to 1, a crisp tick.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(deny_unknown_fields)]
pub enum VibrationStep {
    /// A single tap, which takes no time: the next step begins with it.
    Tap { intensity: f64, sharpness: f64 },
    /// A steady vibration, its intensity going evenly `from` one `to` the other.
    Buzz { milliseconds: u32, from: f64, to: f64, sharpness: f64 },
    Pause { milliseconds: u32 },
}

/// Pairing and authentication responses sent by the host during admission (`Host/Protocol/v1.md`, section 6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(deny_unknown_fields)]
pub enum AdmissionResponse {
    /// Unknown client while the pairing window is open; answered with `requestCode`.
    PairingRequired {},
    /// The host shows a six-digit code; answered with `codeExchange`.
    EnterCode {},
    /// The host's message of the SPAKE2 exchange; answered with `codeConfirm`.
    CodeExchange {
        #[serde(with = "cbor::bytes")]
        message: Vec<u8>,
    },
    /// Proves the host holds the exchange's key too; `passwordRequired` follows.
    CodeConfirm {
        #[serde(with = "cbor::bytes")]
        confirmation: Vec<u8>,
    },
    /// The code attempt didn't pass; the client may start another.
    CodeRejected { reason: CodeRejection },
    /// Asks for the login password of `user`.
    PasswordRequired { user: HostUser },
    /// The password `authenticate` gave was wrong; the host waits for another.
    PasswordRejected {},
    /// Admission failed; the connection closes after it.
    Failed { reason: AuthenticationFailure },
}

/// State transitions and controls of the window occupying the session's stage (`ControlResponse.stageWindow`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(deny_unknown_fields)]
pub enum StageWindow {
    /// `app_name` is opening a window to take the stage; `shown`, `launchFailed`, or `noWindow` follows.
    Awaiting { app_name: String },
    /// The requested app or window is now full screen on the session's display.
    Shown {},
    /// The app opened no new window in time, or focus returned to the existing window.
    NoWindow {},
    /// `openApp` or `showWindow` failed.
    LaunchFailed { failure: Failure },
    /// The window on the session's display closed, or its app quit.
    Closed {},
    /// Where the active window's close/traffic-light cluster sits on the display (`0...1` fractions), or nil when none.
    CloseButton {
        #[cfg_attr(feature = "uniffi", uniffi(default = None))]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rect: Option<WireRect>,
    },
}

/// Coding-agent responses and push updates (`ControlResponse.agent`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(deny_unknown_fields)]
pub enum AgentEvent {
    /// Thread summaries, answering `AgentCommand.threads` and pushed when they change.
    Threads { threads: Vec<AgentThread> },
    /// Incremental or full (`reset: true`) item update and live status of one watched thread.
    ThreadUpdate { thread: AgentThread, reset: bool, items: Vec<AgentItem> },
    /// A new thread exists (created, forked, or reviewed), for the client to open.
    ThreadStarted { thread: AgentThread },
    /// Models, capabilities, and config options of `provider`, answering `AgentCommand.models`.
    Models {
        provider: String,
        models: Vec<AgentModel>,
        #[cfg_attr(feature = "uniffi", uniffi(default = []))]
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        capabilities: Vec<AgentCapability>,
        #[cfg_attr(feature = "uniffi", uniffi(default = []))]
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        config_options: Vec<AgentConfigOption>,
    },
    /// An agent command on `provider` (and `id`, when thread-scoped) failed.
    Error {
        provider: String,
        #[cfg_attr(feature = "uniffi", uniffi(default = None))]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        failure: Failure,
    },
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl ControlResponse {
    /// The CBOR a control frame carries, like `ControlRequest.encode`.
    pub fn encode(&self) -> Vec<u8> {
        cbor::to_vec(self).expect("a message the profile holds")
    }
}

/// How a session takes part. Only one session operates the Mac at a time; the others watch the same display.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum SessionRole {
    /// Operates the Mac, taking over from the session that did.
    Control,
    /// Watches; pointer, keys, launches, presses and unlocking are ignored until it sends `takeControl`.
    Observe,
}

/// Which session operates the Mac, as one session sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(deny_unknown_fields)]
pub enum Controller {
    You {},
    /// Another device, by the name it paired with.
    Other { name: String },
    /// None does: the one that did left. Any session may `takeControl`.
    Nobody {},
}

/// Why the Mac didn't take a typed code; the phone may try again with the code the Mac shows now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum CodeRejection {
    /// A bit didn't match: the code was mistyped, or had already changed. The Mac shows a new one.
    Wrong,
    /// Another attempt is running, or the last one began less than a second ago. Nothing was used up.
    TooSoon,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum AuthenticationFailure {
    WrongPassword,
    /// The code passed too late, after the window or its attempt ended, or the phone is no longer on the Mac's iCloud
    /// account.
    Denied,
    /// The window's codes ran out (`CodeSchedule::MAX_FAILURES`), and it closed: someone has to open it again at
    /// the Mac.
    CodesUsedUp,
    /// The host doesn't know the client and its pairing window is closed: someone has to open it at the Mac first. Sent
    /// instead of `pairingRequired`, before anything else; nothing was shown at the Mac and no password checked.
    PairingClosed,
    /// Too many wrong login passwords in a row, the last of which may be the one just given: the host checks none
    /// until it is relaunched. Also the answer to `requestCode` then, as the password after the code wouldn't be checked.
    PasswordLocked,
    /// Another device's password was still being checked: nothing was checked, and the client may try again soon.
    PasswordBusy,
}

/// The host's system authentication prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct AuthPrompt {
    /// What it says, in the host's own words, its lines joined by newlines. One that asks for a yes asks in the first.
    pub text: String,
    /// How the login password it asks for is given, with `ControlRequest.unlock`. One without asks for no more than a
    /// yes, given with `ControlRequest.approvePrompt`, as a Windows administrator is asked. Escape closes either, as
    /// its own Cancel does.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<UnlockMethod>,
}

/// What `ControlRequest.unlock` types its password into.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum UnlockTarget {
    /// The Mac's lock screen.
    Screen,
    /// The Mac's authentication prompt, the one that offers the password in place of Touch ID.
    Prompt,
}

/// Why `ControlRequest.unlock` didn't type its password: the screen stays locked, or the prompt stays up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum UnlockFailure {
    /// The password isn't the Mac's login password; nothing was typed.
    WrongPassword,
    /// Too many wrong passwords from this phone: this one wasn't checked, and the phone has to wait before the next.
    TooManyAttempts,
}

/// Why the host couldn't do what a request asked, for the `…Failed` responses and `LauncherContents.notice`. It says
/// what went wrong, never in words: each client words it in its own language. `detail` and the names in a case are
/// the Mac's own text (a system error, an app's name) and are shown as they are.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(deny_unknown_fields)]
pub enum Failure {
    /// The host doesn't have the Accessibility permission.
    Accessibility {},
    /// The host doesn't have the Screen & System Audio Recording permission, for the picture.
    ScreenRecording {},
    /// The host doesn't have the Screen & System Audio Recording permission, for the sound.
    AudioRecording {},
    /// The host couldn't make the session's display, or it is gone.
    VirtualDisplay {},
    /// The client offered no video and audio codecs the host can send.
    UnsupportedCodecs {},
    /// The Mac's screen is locked.
    ScreenLocked {},
    /// The frontmost app has no menu bar.
    NoMenuBar {},
    /// The menu or Touch Bar changed since the client read it: the item isn't there any more.
    Changed {},
    /// The app has no tile in the Dock, for its Dock menu.
    NotInDock {},
    /// The app didn't answer Accessibility.
    NotResponding {},
    /// The app has no window to show, as an app that runs in the background or the menu bar.
    NoWindow {},
    /// The window closed.
    WindowGone {},
    /// The window is there, but out of reach, as on a Space the Mac didn't switch to.
    WindowUnreachable {},
    /// The window can't be moved to the session's display.
    CannotMove {},
    /// The window has no close button.
    NoCloseButton {},
    /// The window is still open after its close button was pressed, as when its app asks whether to save it.
    StillOpen {},
    /// The app couldn't be opened, for the reason the Mac gives.
    OpenFailed { detail: String },
    /// No agent provider answers to `provider`.
    UnknownProvider { provider: String },
    /// The thread isn't on the Mac any more.
    ThreadNotFound {},
    /// The app an agent provider needs, by its name, isn't installed on the Mac.
    AppNotInstalled { app: String },
    /// Anything else, as the Mac or a plugin words it.
    Other { detail: String },
    /// The thread can't take input from the phone: a terminal or the TUI has it, or its provider is read-only here.
    ReadOnly {},
    /// The request is no longer waiting: it was answered on the Mac, timed out, or the turn ended.
    RequestGone {},
    /// Someone at the host ended the session.
    EndedAtHost {},
}

/// What of the client's `captureFailed` is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum CaptureSource {
    Camera,
    Microphone,
}

/// Why the client sends nothing of what `captureWanted` asks of a source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum CaptureFailure {
    /// The person didn't let the app use it.
    Denied,
    /// The app is in the background, where it can't start capturing.
    Background,
    /// Another app holds it, as a phone call holds the microphone.
    Busy,
    /// The device is too hot to capture.
    Thermal,
    /// The person turned it off in the app.
    Off,
}

/// What `ControlResponse.captureWanted` asks of the client's camera: the size its apps see, which the host fits the
/// pictures into whatever their shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct CameraWant {
    pub size: DisplaySize,
    pub fps: u32,
    /// Most preferred first.
    pub codecs: Vec<VideoCodec>,
}

/// Device category reported during pairing, authentication, and account discovery (`Host/Protocol/v1.md`, section 5.3).
/// The numbers are also how the apps save it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[repr(u8)]
pub enum DeviceKind {
    Iphone = 0,
    Ipad = 1,
    Duo = 2,
    Android = 3,
    Harmony = 4,
    Mac = 5,
    Pc = 6,
}

/// What a client tells a host about itself during pairing and authentication (`Host/Protocol/v1.md`, section 5.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct ClientInfo {
    pub name: String,
    pub kind: DeviceKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum HostPlatform {
    Macos,
    Windows,
    Linux,
    Android,
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl HostPlatform {
    /// The kind of device that runs it.
    pub fn device_kind(&self) -> DeviceKind {
        match self {
            HostPlatform::Macos => DeviceKind::Mac,
            HostPlatform::Windows | HostPlatform::Linux => DeviceKind::Pc,
            HostPlatform::Android => DeviceKind::Android,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum HostFeature {
    Launcher,
    MenuBar,
    TouchBar,
    TextInput,
    Unlock,
    Audio,
    /// The Mac has the phone's camera among its own, and may send `captureWanted`.
    Camera,
    /// The host takes files a client sends on the file channel (section 8).
    Files,
    /// The Mac has the phone's microphone among its inputs, and may ask for it with `captureWanted`.
    Microphone,
}

/// A video codec a session may use, as `SessionOptions.videoCodecs` lists them and `sessionReady` names the one chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum VideoCodec {
    /// H.265 Main or Main 10.
    Hevc,
    /// H.264 High, for hosts without an HEVC encoder.
    H264,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum AudioCodec {
    AacEld,
    Opus,
}

/// What the host tells a client about itself when the client connects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct HostInfo {
    /// The Mac's name, as in its Sharing settings, such as "Ann's MacBook Pro"; what a phone calls it unless its person
    /// named it.
    pub computer_name: String,
    pub platform: HostPlatform,
    /// The host app's version string (such as `"0.1.7"`).
    pub version: String,
    /// The parts of the protocol this host serves. A client doesn't ask for what isn't listed.
    pub features: Vec<HostFeature>,
    /// Installed agent providers on this host (such as `["codex"]`), empty when none is installed.
    pub agent_providers: Vec<String>,
    /// The name of the device operating the Mac in another connection, which the phone asks its person about before
    /// `beginSession`: watch, or take over. Nil when no device operates it, or the one that does is this same device,
    /// as after a dropped connection.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub controller: Option<String>,
    /// Whose password unlocks the Mac's screen, while it is locked, so the phone can ask for it before the display is
    /// made, and its list can say so without connecting. Nil when unlocked. Changes from here on come as `screenLock`,
    /// once the session is ready.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locked: Option<HostUser>,
    /// A newer host release version available to install (such as `"0.1.8"`), when the host has found one.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<String>,
    /// The portholes this host has. A client opens those it has in the same revision, and streams the windows of all
    /// other apps.
    #[cfg_attr(feature = "uniffi", uniffi(default = []))]
    pub portholes: Vec<PortholeInfo>,
}

/// A porthole: a desktop app the client draws itself, from data the host gives it, in place of streaming its window.
/// The protocol carries a porthole's messages, picture and touches without knowing what they mean, so a new porthole,
/// or a change to one, leaves the protocol as it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct PortholeInfo {
    /// What it opens onto, such as `"simulators"`.
    pub id: String,
    /// Raised with every change to the porthole's messages.
    pub revision: u32,
}

/// A client's choices for one session. The host always covers its own displays while a session runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct SessionOptions {
    /// The display the session shows, which `resizeDisplay` changes.
    pub display: DisplayRequest,
    /// How the host sends the stream, which `setStream` changes.
    pub stream: StreamOptions,
    /// The phone decodes 4:4:4 video in hardware, so the host may send it once the bitrate allows.
    pub full_chroma: bool,
    /// The phone's screen shows HDR, so the host sends HDR video: what the Mac shows brighter than white stays so.
    pub hdr: bool,
    /// Video codecs the client decodes, most preferred first.
    pub video_codecs: Vec<VideoCodec>,
    /// Audio codecs the client decodes, most preferred first.
    pub audio_codecs: Vec<AudioCodec>,
    /// Client-side capture sources (camera, microphone) this client can supply when asked by `captureWanted`.
    #[cfg_attr(feature = "uniffi", uniffi(default = []))]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub captures: Vec<CaptureSource>,
}

/// The display a client asks for.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct DisplayRequest {
    /// The usable stage viewport in points the host sizes windows to.
    pub size: DisplaySize,
    /// How the host shows the display.
    pub mode: DisplayMode,
    /// The client's screen pixels per point of `size`, as it shows the display. The host draws and captures no finer:
    /// on a client that shows the display smaller than the host would draw it, finer pixels would only be scaled away.
    pub scale: f64,
}

/// How the host sends a session's stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct StreamOptions {
    /// The bitrate the host aims for, in bits per second: it climbs there as fast as the network shows room, and never
    /// above.
    pub max_bitrate: Integer,
    /// The most frames a second the video may have; absent leaves it to the host, which sends up to 60.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_fps: Option<Integer>,
    /// How many frame intervals one frame may take to cross the network. At 1 a sudden scroll stays on time and blurs
    /// until the picture settles; more keeps it sharper and lets it arrive later.
    pub frame_spread: Integer,
    /// The host sends only what the picture needs rather than all the bitrate allows: text stops getting sharper once
    /// it looks right, and a still screen gets one sharper pass rather than three.
    pub fits_content: bool,
    /// The host sends the Mac's sound. Off, it sends none, so a muted phone doesn't pay for sound it throws away.
    pub audio: bool,
    /// What the stream shows in place of the display, whatever is in front there. While the porthole has no picture of
    /// it the stream shows the display, and changes over by itself once it does.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub porthole: Option<PortholeView>,
}

/// A picture behind a porthole.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct PortholeView {
    /// The porthole's ID.
    pub id: String,
    /// Which of its pictures, as the porthole names them: a simulator's UDID.
    pub item: String,
}

/// How the host shows a session's display.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum DisplayMode {
    /// A stage below the menu bar that the window shown fills. On Android, a display that fits the client's view.
    Windowed,
    /// A Mac desktop of `display`'s size: the stream shows all of it, the menu bar too, and a window brought to it
    /// keeps its own size rather than filling it. The host's own displays are covered. On Android, the device's own
    /// display as it is.
    FullScreen,
    /// The same desktop, the host's own displays left in view, as an extended display's are.
    Extended,
}

/// 2D integer dimensions: points for the session's stage viewport (`DisplayRequest.size`, `sessionReady`, `display`),
/// and pixels for encoded video (`StreamQuality.size`, `CameraWant.size`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct DisplaySize {
    pub width: Integer,
    pub height: Integer,
}

impl DisplaySize {
    /// Whether it is as large as a tablet's screen: from 600 points on the short side, as Android tells them. An Android
    /// host shows its apps laid out for one from there on, and a client offers More Content.
    pub fn is_large(&self) -> bool {
        self.width.0.min(self.height.0) >= 600
    }
}

/// A device's `_remotepairing._tcp` advert as it announces it on its own network (`bridgeDevice`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct PairingAdvert {
    /// The service's instance name.
    pub name: String,
    pub port: u16,
    /// The TXT strings, each `key=value`.
    pub txt: Vec<String>,
}

/// The video as the host encodes it now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct StreamQuality {
    /// The encoder's target, in bits per second.
    pub bitrate: Integer,
    pub fps: Integer,
    /// 4:4:4, every pixel's own color, which keeps colored text sharp; otherwise 4:2:0.
    pub full_chroma: bool,
    /// Resolution tier (`1.0`, `0.75`, `0.5`) relative to the stage's native capture size.
    pub scale: f64,
    /// HDR: 10-bit BT.2100 with the HLG transfer function; otherwise SDR in sRGB.
    pub hdr: bool,
    /// Encoded video dimensions in pixels.
    pub size: DisplaySize,
}

/// Whose login password `AdmissionResponse.passwordRequired` or `ScreenLock` asks for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct HostUser {
    /// The full name, else the account name.
    pub name: String,
    /// The account picture as a small JPEG, if it has one.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "cbor::optional_bytes")]
    pub picture: Option<Vec<u8>>,
    /// The host's name, as `HostInfo.computerName`, so the client can say whose password it asks for before `hello`.
    pub computer_name: String,
    pub method: UnlockMethod,
}

/// How a host's login password is given.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum UnlockMethod {
    /// It is typed.
    #[default]
    Password,
    /// It is drawn over three rows of three dots, as on an Android device, and sent as the dots' digits in the order
    /// they are drawn, 1 to 9 from the top left, row by row.
    Pattern,
    /// It isn't: the user has none, and the empty one is theirs.
    Nothing,
}

impl UnlockMethod {
    /// The password a client gives without asking anyone: the empty one of a user who has none.
    pub fn unasked(self) -> Option<String> {
        (self == UnlockMethod::Nothing).then(String::new)
    }
}

/// The frontmost app's menu bar: only the top-level titles. A menu's items are fetched when the phone opens it, so
/// enabled states and checkmarks are as fresh as on the Mac. On an Android host, whose apps have none, it says which
/// app is in front.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct MenuBar {
    /// The app the menus belong to; requests carry it back so a press never lands in an app that came forward since.
    pub pid: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
    /// Top-level menus in order, starting with the Apple menu ("Apple") and the app menu; empty on an Android host.
    pub titles: Vec<String>,
}

/// One menu item. Items are addressed by their index path in their menu: the item's index there, then in each submenu
/// on the way down, separators included.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct MenuItem {
    pub title: String,
    #[cfg_attr(feature = "uniffi", uniffi(default = true))]
    pub is_enabled: bool,
    /// The checkmark or other mark shown before the title (AXMenuItemMarkChar).
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark: Option<String>,
    /// The key equivalent as macOS shows it, for example "⌥⌘N".
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shortcut: Option<String>,
    /// Nil for a leaf item.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submenu: Option<Vec<MenuItem>>,
    /// A PNG shown before the title, if it has one: only an Android app's shortcuts do.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none", with = "cbor::optional_bytes")]
    pub icon: Option<Vec<u8>>,
}

/// What the phone's launcher shows: the Mac's open windows, the apps in its Dock, then every app that can be opened.
/// Icons and window thumbnails follow as `appIcon` and `windowThumbnail` blobs, so the list appears at once.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct LauncherContents {
    /// Front to back.
    pub windows: Vec<LauncherWindow>,
    /// In the Dock's order: the apps kept there, running or not, then those only running. Empty when the Dock can't be
    /// read. An Android host, which has no Dock, gives the apps `windows` are of, each once and running.
    pub dock: Vec<DockApp>,
    /// Sorted by name.
    pub apps: Vec<LauncherApp>,
    /// Why the list is incomplete: `accessibility` when the host can't open windows, `screenRecording` when it can't
    /// show their previews.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<Failure>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct LauncherWindow {
    /// The CGWindowID.
    pub id: u32,
    pub pid: i32,
    pub title: String,
    pub app_name: String,
    /// The owning app's bundle path, which keys its icon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_path: Option<String>,
    /// The window's size in points, which gives its card its shape before the preview arrives.
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct DockApp {
    pub path: String,
    pub name: String,
    pub is_running: bool,
    /// What the Dock's badge on the app says, such as an unread count.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub badge: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct LauncherApp {
    /// The bundle path, for example "/System/Applications/Notes.app".
    pub path: String,
    /// The name Finder shows, in the Mac's language.
    pub name: String,
    /// The bundle's file name without ".app", usually English, so "notes" also finds 备忘录.
    pub file_name: String,
}

/// One logical item or group on the frontmost app's Touch Bar, ordered left to right (`Host/Protocol/v1.md`, section
/// 5.3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(deny_unknown_fields)]
pub enum TouchBarItem {
    /// One button or a segmented cluster sharing a capsule.
    Buttons(Vec<TouchBarButton>),
    /// A horizontal scrubber strip (such as Safari tabs or a color swatch palette).
    Scrubber { id: Vec<Integer>, items: Vec<TouchBarButton> },
    /// A continuous slider normalized to `0...1`.
    Slider(TouchBarSlider),
}

/// One pressable Touch Bar control, segment, or scrubber choice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct TouchBarButton {
    /// Raw index path into `AXFunctionRowTopLevelElements` and `AXChildren` on the host.
    pub path: Vec<Integer>,
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    /// Optional 24-bit sRGB color (`0xRRGGBB`), for color swatches and color wells.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<u32>,
    #[cfg_attr(feature = "uniffi", uniffi(default = true))]
    pub is_enabled: bool,
    #[cfg_attr(feature = "uniffi", uniffi(default = false))]
    pub is_selected: bool,
}

/// A continuous value slider on the Touch Bar, normalized to `0...1`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct TouchBarSlider {
    pub path: Vec<Integer>,
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    pub value: f64,
    /// Optional 24-bit sRGB channel tint (`0xRRGGBB`).
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<u32>,
    #[cfg_attr(feature = "uniffi", uniffi(default = true))]
    pub is_enabled: bool,
}

/// Where the text input focus is in on the Mac, so the phone can bring up its keyboard and keep the input clear of it.
/// Rects are on the phone's display, in fractions of its width and height from its top-left.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct TextInputState {
    pub frame: CgRect,
    /// The insertion point, when the input tells where it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caret: Option<CgRect>,
}

/// A thread of an agent provider, as the client lists and shows it (`Host/Protocol/v1.md`, section 5.3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct AgentThread {
    /// The provider, such as `"codex"` or `"claude"`.
    pub provider: String,
    /// The provider's own thread identifier.
    pub id: String,
    pub title: String,
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Unix epoch seconds of the most recent update.
    pub updated_at: i64,
    /// Bundle path of the desktop app that shows the thread, keyed like `LauncherApp.path` so its icon applies directly.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_path: Option<String>,
    /// The phone can't send input to the thread: a terminal or the TUI has it, or the provider is read-only for now. One
    /// that is worked on `elsewhere` isn't read-only for that alone, as its prompts are queued.
    pub read_only: bool,
    pub settings: AgentSettings,
    pub status: AgentStatus,
    /// The thread is read-only because its agent is open in a terminal. `ThreadAction.takeOver` ends the agent there.
    #[cfg_attr(feature = "uniffi", uniffi(default = false))]
    pub in_terminal: bool,
    /// Capabilities declared for this thread. Clients show only declared actions.
    #[cfg_attr(feature = "uniffi", uniffi(default = []))]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<AgentCapability>,
    /// Thread/provider-scoped declarative configuration options (for example approval policy or permission mode).
    #[cfg_attr(feature = "uniffi", uniffi(default = []))]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub config_options: Vec<AgentConfigOption>,
}

/// How a thread runs: the thread's current settings in `AgentThread`, and the client's choice in `ThreadAction.prompt`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct AgentSettings {
    /// The model's id, as `AgentModel.id` gives it.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The reasoning effort, one of the model's `efforts`; nil when the model has none.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Selected values for declarative `AgentConfigOption`s, keyed by `AgentConfigOption.id`.
    #[cfg_attr(feature = "uniffi", uniffi(default = []))]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<AgentSettingValue>,
}

/// One generic key-value setting inside `AgentSettings.options`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct AgentSettingValue {
    pub key: String,
    pub value: String,
}

/// Actions an agent provider or thread supports. Clients render only declared capabilities.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum AgentCapability {
    Rename,
    Fork,
    Compact,
    Review,
    TakeOver,
    Revert,
    Images,
    Unqueue,
}

/// Standard semantic role for a declarative agent config option, letting clients pick localized labels and icons
/// without hardcoding provider names. Provider-specific options use `Custom` with `label`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum AgentOptionRole {
    Speed,
    Approval,
    Permissions,
    Custom,
}

/// One selectable value of an `AgentConfigOption`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct AgentOptionChoice {
    /// Stable wire value placed in `AgentSettingValue.value`.
    pub id: String,
    /// Display name from the host/plugin (used directly for custom options or unknown choice IDs).
    pub name: String,
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Declarative configuration option declared by a host plugin on a thread, provider, or model (e.g. speed tier,
/// approval policy, permission mode, or any future agent-specific setting).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct AgentConfigOption {
    /// Stable key matched against `AgentSettings.options` (e.g. `"tier"`, `"approval"`, `"permission_mode"`).
    pub id: String,
    pub role: AgentOptionRole,
    /// Host-provided display label (used for `Custom` or as fallback).
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub choices: Vec<AgentOptionChoice>,
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_value: Option<String>,
}

/// What a thread is doing now, and what it waits for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct AgentStatus {
    pub state: ThreadState,
    /// The item in progress, without its output. A running thread with no current item is thinking or between steps.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<AgentItem>,
    /// The error when the thread `failed`; the provider's reason when it waits on something without requests.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// What the phone answers. Only while the thread is `waiting`.
    pub requests: Vec<AgentRequest>,
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<AgentUsage>,
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<AgentGoal>,
    /// Another program on the host, such as the desktop app, is at work on the thread: the phone can't stop or steer it.
    #[cfg_attr(feature = "uniffi", uniffi(default = false))]
    pub elsewhere: bool,
    /// The prompts the agent hasn't read yet, in the order they go out. The host holds them while the thread is worked on
    /// `elsewhere` or once they have a `failure`; otherwise the agent has them already, and `unqueue` doesn't reach them.
    #[cfg_attr(feature = "uniffi", uniffi(default = []))]
    pub queued: Vec<QueuedPrompt>,
}

/// A prompt that waits for the agent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct QueuedPrompt {
    /// The host's own identifier, for `ThreadAction.unqueue`.
    pub id: String,
    pub text: String,
    /// Why it couldn't be sent. It stays queued, and goes out with the thread's next prompt.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<Failure>,
}

/// The context window in use: the last turn's tokens, against the model's window when it is known.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct AgentUsage {
    pub used: i64,
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<i64>,
}

/// The thread's goal, shown only; the phone doesn't set one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct AgentGoal {
    pub objective: String,
    /// The provider's word for the goal's state, shown as it is.
    pub status: String,
    pub tokens_used: i64,
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_budget: Option<i64>,
}

/// One entry of a thread: a message, a command, an edit, a tool call, a plan, a notice. A later item with the same `id`
/// replaces the earlier one in place.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct AgentItem {
    /// The provider's own identifier for the entry.
    pub id: String,
    pub kind: ItemKind,
    pub state: ItemState,
    /// The main text: a command, a tool's name, the words of a message, a plan, or a notice.
    pub text: String,
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Command output, a diff, or a tool's result, which can be long; the host cuts it at 64 KiB.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    /// The files an edit changes, by name.
    pub files: Vec<String>,
    /// Image paths, to fetch with `ThreadAction.fetchImage`.
    pub images: Vec<String>,
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// The steps of a `todo` item.
    pub todos: Vec<AgentTodo>,
}

/// One step of a plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct AgentTodo {
    pub text: String,
    /// `pending`, `running` or `done`.
    pub state: ItemState,
}

/// Something the phone must answer before the thread goes on: an approval, a question, a form or a link.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct AgentRequest {
    /// Made by the host, unique; the phone sends it back to answer and nothing else identifies the request.
    pub id: String,
    pub kind: RequestKind,
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    /// One line: the command, the file's purpose, the tool's name, the plan's title, a form's heading, or a link's text.
    pub text: String,
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// The files, the paths and hosts it reaches, or a link's address.
    pub targets: Vec<String>,
    /// The rule an `allowAlways` saves, shown to the person before they choose it.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    /// The buttons, never empty. Their labels follow from the kind and the decision.
    pub decisions: Vec<Decision>,
    /// The fields of a question or a form, in order.
    pub questions: Vec<AgentQuestion>,
    /// Unix epoch milliseconds when the provider resolves the request on its own; the request goes away then.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline: Option<i64>,
}

/// One field of a question or a form. Choice, text, number and bool share it; the fields that don't apply stay empty.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct AgentQuestion {
    pub kind: FieldKind,
    pub header: String,
    pub text: String,
    /// The choices of a `choice` field.
    pub options: Vec<AgentChoice>,
    /// A `choice` the person may pick several of.
    pub multiple: bool,
    /// A `choice` that also takes a typed answer, given as one more answer.
    pub other: bool,
    /// A `text` field whose input is hidden.
    pub secret: bool,
    /// The person must answer before submitting.
    pub required: bool,
    /// The value the field starts with: `"true"` or `"false"` for a bool.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    /// A `number` field's range.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    /// Other limits the phone shows and checks before submitting, such as a length or a format.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// One choice of a `choice` field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct AgentChoice {
    pub label: String,
    /// What the answer carries when this choice is picked.
    pub value: String,
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// A preview of the choice, shown while it is picked: the provider's own text, such as a code snippet.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

/// A model a provider offers, with the reasoning efforts and model-scoped declarative options it supports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct AgentModel {
    /// The value `settings.model` takes.
    pub id: String,
    pub name: String,
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub is_default: bool,
    /// The reasoning efforts the model supports; empty hides the effort choice.
    pub efforts: Vec<String>,
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<String>,
    /// Model-scoped declarative configuration options (for example speed tier).
    #[cfg_attr(feature = "uniffi", uniffi(default = []))]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<AgentConfigOption>,
}

/// What a code review covers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct AgentReviewTarget {
    pub kind: ReviewKind,
    /// A branch name, a commit's sha, or the custom instructions; nil for `uncommitted`.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// Whether a thread has a turn running, or what the last turn ended with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum ThreadState {
    /// No turn is running, and the last one didn't fail.
    Idle,
    Running,
    /// Waiting for an answer: `requests` isn't empty, or the provider waits on something the phone can't answer.
    Waiting,
    /// The last turn finished.
    Done,
    /// The last turn failed; `text` says why.
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum ItemKind {
    User,
    Assistant,
    Reasoning,
    Plan,
    Todo,
    Command,
    Edit,
    Tool,
    /// A review mode, a hook, a model change, a warning, an automatic review, or a retry after an error.
    Notice,
    Compaction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum ItemState {
    /// Waiting for an answer.
    Pending,
    Running,
    Done,
    Failed,
    Denied,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum RequestKind {
    Command,
    Edit,
    Tool,
    /// A permission, a directory or a network access.
    Access,
    Question,
    /// Confirming a plan.
    Plan,
    /// A form or a link from an MCP server.
    Mcp,
}

/// An answer to a request, and the label of its button. The same value means both.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum Decision {
    Allow,
    AllowSession,
    AllowAlways,
    Deny,
    Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum FieldKind {
    Choice,
    Text,
    Number,
    Bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum ReviewKind {
    Uncommitted,
    Branch,
    Commit,
    Custom,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::HOST_TRANSFERS;

    impl ControlRequest {
        fn decode(bytes: &[u8]) -> Result<Self, cbor::Error> {
            cbor::from_slice(bytes)
        }
    }

    impl ControlResponse {
        fn decode(bytes: &[u8]) -> Result<Self, cbor::Error> {
            cbor::from_slice(bytes)
        }
    }

    fn size(width: i64, height: i64) -> DisplaySize {
        DisplaySize { width: Integer(width), height: Integer(height) }
    }

    fn path(indices: &[i64]) -> Vec<Integer> {
        indices.iter().copied().map(Integer).collect()
    }

    fn rect() -> WireRect {
        WireRect { x: 1.0, y: 2.5, width: 30.0, height: 40.0 }
    }

    fn display(mode: DisplayMode, scale: f64) -> DisplayRequest {
        DisplayRequest { size: size(1180, 2556), mode, scale }
    }

    fn stream() -> StreamOptions {
        StreamOptions {
            max_bitrate: Integer(40_000_000),
            max_fps: None,
            frame_spread: Integer(1),
            fits_content: true,
            audio: true,
            porthole: None,
        }
    }

    fn options() -> SessionOptions {
        SessionOptions {
            display: display(DisplayMode::Windowed, 2.0),
            stream: stream(),
            full_chroma: true,
            hdr: false,
            video_codecs: vec![VideoCodec::Hevc, VideoCodec::H264],
            audio_codecs: vec![AudioCodec::AacEld, AudioCodec::Opus],
            captures: vec![CaptureSource::Camera, CaptureSource::Microphone],
        }
    }

    fn prompt(text: &str, method: Option<UnlockMethod>) -> ControlResponse {
        ControlResponse::AuthPrompt { prompt: Some(AuthPrompt { text: text.into(), method }) }
    }

    fn user() -> HostUser {
        HostUser {
            name: "Ada".into(),
            picture: Some(vec![0xFF, 0xD8, 0xFF]),
            computer_name: "Studio".into(),
            method: UnlockMethod::Password,
        }
    }

    fn agent_item() -> AgentItem {
        AgentItem {
            id: "item_1".into(),
            kind: ItemKind::Command,
            state: ItemState::Running,
            text: "swift test".into(),
            detail: Some("/tmp/Pinnace".into()),
            output: Some("ok".into()),
            files: Vec::new(),
            images: Vec::new(),
            exit_code: Some(0),
            todos: Vec::new(),
        }
    }

    fn agent_thread() -> AgentThread {
        AgentThread {
            provider: "codex".into(),
            id: "thr_1".into(),
            title: "Fix build".into(),
            cwd: Some("/tmp".into()),
            updated_at: 1_700_000_000,
            app_path: Some("/Applications/ChatGPT.app".into()),
            read_only: false,
            settings: AgentSettings {
                model: Some("gpt-5".into()),
                effort: Some("high".into()),
                options: vec![
                    AgentSettingValue { key: "tier".into(), value: "fast".into() },
                    AgentSettingValue { key: "approval".into(), value: "on-request".into() },
                ],
            },
            status: AgentStatus {
                state: ThreadState::Waiting,
                current: Some(agent_item()),
                text: None,
                requests: vec![
                    AgentRequest {
                        id: "req_1".into(),
                        kind: RequestKind::Command,
                        item_id: Some("item_1".into()),
                        text: "swift test".into(),
                        detail: Some("Runs the package tests".into()),
                        targets: vec!["/tmp/Pinnace".into()],
                        rule: Some("swift test".into()),
                        decisions: vec![Decision::Allow, Decision::AllowSession, Decision::Deny, Decision::Cancel],
                        questions: Vec::new(),
                        deadline: Some(1_700_000_060_000),
                    },
                    AgentRequest {
                        id: "req_2".into(),
                        kind: RequestKind::Question,
                        item_id: None,
                        text: "Which target?".into(),
                        detail: None,
                        targets: Vec::new(),
                        rule: None,
                        decisions: vec![Decision::Allow, Decision::Cancel],
                        questions: vec![
                            AgentQuestion {
                                kind: FieldKind::Choice,
                                header: "Scope".into(),
                                text: "Which target?".into(),
                                options: vec![AgentChoice {
                                    label: "App".into(),
                                    value: "app".into(),
                                    detail: None,
                                    preview: Some("let x = 1".into()),
                                }],
                                multiple: false,
                                other: true,
                                secret: false,
                                required: true,
                                preset: None,
                                min: None,
                                max: None,
                                detail: None,
                            },
                            AgentQuestion {
                                kind: FieldKind::Number,
                                header: "Retries".into(),
                                text: "How many?".into(),
                                options: Vec::new(),
                                multiple: false,
                                other: false,
                                secret: false,
                                required: false,
                                preset: Some("3".into()),
                                min: Some(1.0),
                                max: Some(10.0),
                                detail: None,
                            },
                        ],
                        deadline: None,
                    },
                ],
                usage: Some(AgentUsage { used: 52_000, window: Some(200_000) }),
                goal: Some(AgentGoal {
                    objective: "Green build".into(),
                    status: "active".into(),
                    tokens_used: 1_000,
                    token_budget: None,
                }),
                elsewhere: true,
                queued: vec![QueuedPrompt { id: "q_1".into(), text: "Then tag it".into(), failure: Some(Failure::ReadOnly {}) }],
            },
            in_terminal: true,
            capabilities: vec![
                AgentCapability::Rename,
                AgentCapability::Fork,
                AgentCapability::Compact,
                AgentCapability::Review,
                AgentCapability::TakeOver,
                AgentCapability::Revert,
                AgentCapability::Images,
                AgentCapability::Unqueue,
            ],
            config_options: vec![AgentConfigOption {
                id: "approval".into(),
                role: AgentOptionRole::Approval,
                label: None,
                choices: vec![
                    AgentOptionChoice { id: "untrusted".into(), name: "Untrusted".into(), detail: None },
                    AgentOptionChoice { id: "on-request".into(), name: "On request".into(), detail: None },
                    AgentOptionChoice { id: "never".into(), name: "Never".into(), detail: None },
                ],
                default_value: Some("on-request".into()),
            }],
        }
    }

    fn thread(action: ThreadAction) -> ControlRequest {
        ControlRequest::Agent(AgentCommand::Thread { provider: "codex".into(), id: "thr_1".into(), action })
    }

    fn all_requests() -> Vec<ControlRequest> {
        vec![
            ControlRequest::Admission(AdmissionRequest::RequestPairing {}),
            ControlRequest::Admission(AdmissionRequest::RequestCode {
                client: ClientInfo { name: "iPhone".into(), kind: DeviceKind::Iphone },
            }),
            ControlRequest::Admission(AdmissionRequest::RequestCode {
                client: ClientInfo { name: "Duo".into(), kind: DeviceKind::Duo },
            }),
            ControlRequest::Admission(AdmissionRequest::RequestCode {
                client: ClientInfo { name: "Pixel".into(), kind: DeviceKind::Android },
            }),
            ControlRequest::Admission(AdmissionRequest::RequestCode {
                client: ClientInfo { name: "Mate".into(), kind: DeviceKind::Harmony },
            }),
            ControlRequest::Admission(AdmissionRequest::RequestCode {
                client: ClientInfo { name: "Mac".into(), kind: DeviceKind::Mac },
            }),
            ControlRequest::Admission(AdmissionRequest::RequestCode {
                client: ClientInfo { name: "PC".into(), kind: DeviceKind::Pc },
            }),
            ControlRequest::Admission(AdmissionRequest::CodeExchange { message: vec![1; 33] }),
            ControlRequest::Admission(AdmissionRequest::CodeConfirm { confirmation: vec![2; 32] }),
            ControlRequest::Admission(AdmissionRequest::Authenticate {
                password: "hunter2".into(),
                client: ClientInfo { name: "Pad".into(), kind: DeviceKind::Ipad },
            }),
            ControlRequest::FetchPreview {},
            ControlRequest::BeginSession { options: options(), role: SessionRole::Control },
            ControlRequest::BeginSession {
                options: SessionOptions {
                    stream: StreamOptions { max_fps: Some(Integer(60)), ..stream() },
                    captures: Vec::new(),
                    ..options()
                },
                role: SessionRole::Observe,
            },
            ControlRequest::Leave {},
            ControlRequest::TakeControl {},
            ControlRequest::ResizeDisplay(display(DisplayMode::FullScreen, 1.15)),
            ControlRequest::ResizeDisplay(display(DisplayMode::Extended, 1.0)),
            ControlRequest::SetStream(stream()),
            ControlRequest::SetStream(StreamOptions {
                max_bitrate: Integer(1_500_000),
                max_fps: Some(Integer(1)),
                frame_spread: Integer(4),
                fits_content: false,
                audio: false,
                porthole: Some(PortholeView {
                    id: "simulators".into(),
                    item: "6A1C2E0B-5D7F-4E8A-9B3C-2F1D0E4A7C9B".into(),
                }),
            }),
            ControlRequest::RequestKeyframe {},
            ControlRequest::Text("héllo".into()),
            ControlRequest::LeaveTextInput {},
            ControlRequest::Stage(StageRequest::Launcher {
                cached_icons: vec!["/Applications/Safari.app".into()],
            }),
            ControlRequest::Stage(StageRequest::OpenApp { path: "/Applications/Safari.app".into() }),
            ControlRequest::Stage(StageRequest::ShowWindow { id: 42 }),
            ControlRequest::Stage(StageRequest::CloseWindow { id: Some(42) }),
            ControlRequest::Stage(StageRequest::CloseWindow { id: None }),
            ControlRequest::Stage(StageRequest::AppInfo {}),
            ControlRequest::Menu(MenuRequest::Fetch { source: MenuSource::Bar { pid: 501, index: Integer(2) } }),
            ControlRequest::Menu(MenuRequest::Fetch {
                source: MenuSource::Dock { path: "/Applications/Safari.app".into() },
            }),
            ControlRequest::Menu(MenuRequest::Press {
                source: MenuSource::Bar { pid: 501, index: Integer(2) },
                item: path(&[0, 3]),
            }),
            ControlRequest::Menu(MenuRequest::Press {
                source: MenuSource::Dock { path: "/Applications/Safari.app".into() },
                item: path(&[7, 0]),
            }),
            ControlRequest::TouchBar(TouchBarRequest::Fetch {}),
            ControlRequest::TouchBar(TouchBarRequest::Press { pid: 501, path: path(&[0]) }),
            ControlRequest::TouchBar(TouchBarRequest::SetValue { pid: 501, path: path(&[0, 2]), value: 0.5 }),
            ControlRequest::Unlock { password: "hunter2".into(), target: UnlockTarget::Screen },
            ControlRequest::Unlock { password: "hunter2".into(), target: UnlockTarget::Prompt },
            ControlRequest::SetPasteboard { text: "从手机复制".into() },
            ControlRequest::CopyFiles { transfers: vec![1, 2] },
            ControlRequest::Drag(DragRequest::Enter {
                x: 0.25,
                y: 0.5,
                items: vec![DragItem { transfer: 3, name: "照片".into(), is_folder: true }],
                frames: vec![CgRect(WireRect { x: 0.2, y: 0.45, width: 0.05, height: 0.1 })],
            }),
            ControlRequest::Drag(DragRequest::Drop { x: 0.5, y: 0.25 }),
            ControlRequest::Drag(DragRequest::Leave {}),
            ControlRequest::ApprovePrompt {},
            ControlRequest::CaptureFailed { source: CaptureSource::Camera, reason: CaptureFailure::Denied },
            ControlRequest::CaptureFailed { source: CaptureSource::Camera, reason: CaptureFailure::Background },
            ControlRequest::CaptureFailed { source: CaptureSource::Camera, reason: CaptureFailure::Busy },
            ControlRequest::CaptureFailed { source: CaptureSource::Camera, reason: CaptureFailure::Thermal },
            ControlRequest::CaptureFailed { source: CaptureSource::Microphone, reason: CaptureFailure::Off },
            ControlRequest::Agent(AgentCommand::Threads { provider: None }),
            ControlRequest::Agent(AgentCommand::Threads { provider: Some("codex".into()) }),
            ControlRequest::Agent(AgentCommand::Start { provider: "codex".into(), cwd: None }),
            ControlRequest::Agent(AgentCommand::Start { provider: "claude".into(), cwd: Some("/tmp".into()) }),
            ControlRequest::Agent(AgentCommand::Models { provider: "codex".into() }),
            thread(ThreadAction::Watch {}),
            thread(ThreadAction::Unwatch {}),
            thread(ThreadAction::Prompt {
                text: "fix it".into(),
                images: vec![vec![0x89, 0x50], Vec::new()],
                settings: AgentSettings {
                    model: Some("gpt-5".into()),
                    effort: Some("high".into()),
                    options: vec![AgentSettingValue { key: "approval".into(), value: "on-request".into() }],
                },
            }),
            thread(ThreadAction::Prompt {
                text: "plan it".into(),
                images: Vec::new(),
                settings: AgentSettings {
                    model: None,
                    effort: None,
                    options: vec![AgentSettingValue { key: "permission_mode".into(), value: "plan".into() }],
                },
            }),
            thread(ThreadAction::Answer {
                request: "req_1".into(),
                decision: Decision::Deny,
                text: Some("use the other file".into()),
                answers: vec![vec!["yes".into()], Vec::new()],
            }),
            thread(ThreadAction::Answer {
                request: "req_2".into(),
                decision: Decision::AllowAlways,
                text: None,
                answers: Vec::new(),
            }),
            thread(ThreadAction::Interrupt {}),
            thread(ThreadAction::Rename { title: "Build".into() }),
            thread(ThreadAction::Fork {}),
            thread(ThreadAction::Revert { before_item: "item_4".into() }),
            thread(ThreadAction::Compact {}),
            thread(ThreadAction::Review { target: AgentReviewTarget { kind: ReviewKind::Branch, text: Some("main".into()) } }),
            thread(ThreadAction::FetchImage { path: "/tmp/a.png".into() }),
            thread(ThreadAction::TerminalInput { item: "cmd_1".into(), text: "y\n".into() }),
            thread(ThreadAction::Unqueue { prompt: "q_1".into() }),
            thread(ThreadAction::TakeOver {}),
            ControlRequest::BridgeDevice(PairingAdvert {
                name: "6A1C2E0B-5D7F-4E8A-9B3C-2F1D0E4A7C9B".into(),
                port: 49152,
                txt: vec!["identifier=6A1C2E0B-5D7F-4E8A-9B3C-2F1D0E4A7C9B".into(), "authTag=k3Vq9xZa".into(), "ver=26".into()],
            }),
            ControlRequest::Porthole { id: "simulators".into(), message: vec![0xA1, 0x00, 0xA0] },
        ]
    }

    fn all_responses() -> Vec<ControlResponse> {
        let button = TouchBarButton {
            path: path(&[0, 0]),
            title: Some("Play".into()),
            symbol: Some("play.fill".into()),
            color: Some(0xFF2600),
            is_enabled: true,
            is_selected: true,
        };
        vec![
            ControlResponse::Hello {
                host: HostInfo {
                    computer_name: "Studio".into(),
                    platform: HostPlatform::Macos,
                    version: "0.1.7".into(),
                    features: vec![HostFeature::Launcher, HostFeature::MenuBar, HostFeature::TouchBar, HostFeature::TextInput, HostFeature::Unlock, HostFeature::Audio, HostFeature::Camera],
                    agent_providers: vec!["codex".into()],
                    controller: Some("iPad".into()),
                    locked: Some(user()),
                    update: Some("0.1.8".into()),
                    portholes: vec![],
                },
            },
            ControlResponse::Admission(AdmissionResponse::PairingRequired {}),
            ControlResponse::Admission(AdmissionResponse::EnterCode {}),
            ControlResponse::Admission(AdmissionResponse::CodeExchange { message: vec![3; 33] }),
            ControlResponse::Admission(AdmissionResponse::CodeConfirm { confirmation: vec![4; 32] }),
            ControlResponse::Admission(AdmissionResponse::CodeRejected { reason: CodeRejection::Wrong }),
            ControlResponse::Admission(AdmissionResponse::CodeRejected { reason: CodeRejection::TooSoon }),
            ControlResponse::Admission(AdmissionResponse::PasswordRequired { user: user() }),
            ControlResponse::Admission(AdmissionResponse::PasswordRejected {}),
            ControlResponse::Admission(AdmissionResponse::Failed { reason: AuthenticationFailure::WrongPassword }),
            ControlResponse::Admission(AdmissionResponse::Failed { reason: AuthenticationFailure::Denied }),
            ControlResponse::Admission(AdmissionResponse::Failed { reason: AuthenticationFailure::CodesUsedUp }),
            ControlResponse::Admission(AdmissionResponse::Failed { reason: AuthenticationFailure::PairingClosed }),
            ControlResponse::Admission(AdmissionResponse::Failed { reason: AuthenticationFailure::PasswordLocked }),
            ControlResponse::Admission(AdmissionResponse::Failed { reason: AuthenticationFailure::PasswordBusy }),
            ControlResponse::SessionReady {
                display: size(1180, 2556),
                video_codec: VideoCodec::Hevc,
                audio_codec: AudioCodec::Opus,
                fixed_display: true,
            },
            ControlResponse::SessionFailed { failure: Failure::UnsupportedCodecs {} },
            ControlResponse::SessionFailed { failure: Failure::Other { detail: "No".into() } },
            ControlResponse::Controller { controller: Controller::You {}, shows_window: true },
            ControlResponse::Controller { controller: Controller::Nobody {}, shows_window: false },
            ControlResponse::Controller { controller: Controller::Other { name: "iPad".into() }, shows_window: false },
            ControlResponse::Display(size(100, 200)),
            ControlResponse::Quality(StreamQuality {
                bitrate: Integer(1),
                fps: Integer(60),
                full_chroma: false,
                scale: 0.75,
                hdr: true,
                size: size(1200, 900),
            }),
            ControlResponse::Launcher(LauncherContents {
                windows: vec![LauncherWindow {
                    id: 7,
                    pid: 501,
                    title: "Doc".into(),
                    app_name: "Pages".into(),
                    app_path: Some("/Applications/Pages.app".into()),
                    width: 800.0,
                    height: 600.5,
                }],
                dock: vec![DockApp {
                    path: "/Applications/Mail.app".into(),
                    name: "Mail".into(),
                    is_running: true,
                    badge: Some("3".into()),
                }],
                apps: vec![],
                notice: Some(Failure::ScreenRecording {}),
            }),
            ControlResponse::StageWindow(StageWindow::Awaiting { app_name: "Notes".into() }),
            ControlResponse::StageWindow(StageWindow::Shown {}),
            ControlResponse::StageWindow(StageWindow::NoWindow {}),
            ControlResponse::StageWindow(StageWindow::LaunchFailed { failure: Failure::OpenFailed { detail: "No".into() } }),
            ControlResponse::StageWindow(StageWindow::Closed {}),
            ControlResponse::StageWindow(StageWindow::CloseButton { rect: Some(rect()) }),
            ControlResponse::StageWindow(StageWindow::CloseButton { rect: None }),
            ControlResponse::MenuBar(MenuBar { pid: 501, app_name: None, titles: vec!["Apple".into(), "Finder".into()] }),
            ControlResponse::Menu {
                source: MenuSource::Bar { pid: 501, index: Integer(1) },
                items: vec![MenuItem {
                    title: "View".into(),
                    is_enabled: true,
                    mark: Some("✓".into()),
                    shortcut: Some("⌥⌘N".into()),
                    submenu: Some(vec![MenuItem {
                        title: String::new(),
                        is_enabled: false,
                        mark: None,
                        shortcut: None,
                        submenu: None,
                        icon: None,
                    }]),
                    icon: None,
                }],
                failure: None,
            },
            ControlResponse::Menu {
                source: MenuSource::Dock { path: "/Applications/Safari.app".into() },
                items: vec![MenuItem {
                    title: "Quit".into(),
                    is_enabled: true,
                    mark: None,
                    shortcut: None,
                    submenu: None,
                    icon: Some(vec![1, 2, 3]),
                }],
                failure: None,
            },
            ControlResponse::Menu {
                source: MenuSource::Dock { path: "/Applications/Safari.app".into() },
                items: Vec::new(),
                failure: Some(Failure::NotInDock {}),
            },
            ControlResponse::TouchBar {
                pid: 501,
                items: vec![
                    TouchBarItem::Buttons(vec![button.clone()]),
                    TouchBarItem::Scrubber { id: path(&[0, 1]), items: vec![button] },
                    TouchBarItem::Slider(TouchBarSlider {
                        path: path(&[0, 2]),
                        title: Some("Red".into()),
                        symbol: None,
                        value: 0.5,
                        color: Some(0xFF383C),
                        is_enabled: true,
                    }),
                ],
            },
            ControlResponse::ActionFailed { failure: Failure::StillOpen {} },
            ControlResponse::TextInput {
                state: Some(TextInputState { frame: CgRect(rect()), caret: Some(CgRect(rect())) }),
                focused: true,
            },
            ControlResponse::TextInput {
                state: Some(TextInputState { frame: CgRect(rect()), caret: None }),
                focused: false,
            },
            ControlResponse::TextInput { state: None, focused: false },
            ControlResponse::ScreenLock { user: Some(HostUser { picture: None, ..user() }) },
            ControlResponse::ScreenLock { user: Some(HostUser { method: UnlockMethod::Pattern, ..user() }) },
            ControlResponse::ScreenLock { user: Some(HostUser { method: UnlockMethod::Nothing, ..user() }) },
            ControlResponse::ScreenLock { user: None },
            prompt("“Safari”正在尝试自动填充密码。", Some(UnlockMethod::Password)),
            prompt("Wallet", Some(UnlockMethod::Pattern)),
            prompt("字符映射表\n已验证的发布者: Microsoft Windows", None),
            ControlResponse::AuthPrompt { prompt: None },
            ControlResponse::UnlockFailed { reason: UnlockFailure::WrongPassword },
            ControlResponse::UnlockFailed { reason: UnlockFailure::TooManyAttempts },
            ControlResponse::Pasteboard {
                text: "Notes.txt".into(),
                items: vec![DragItem { transfer: HOST_TRANSFERS, name: "Notes.txt".into(), is_folder: false }],
            },
            ControlResponse::CaptureWanted {
                camera: Some(CameraWant {
                    size: size(1280, 720),
                    fps: 30,
                    codecs: vec![VideoCodec::Hevc, VideoCodec::H264],
                }),
                microphone: false,
            },
            ControlResponse::CaptureWanted { camera: None, microphone: true },
            ControlResponse::CaptureWanted { camera: None, microphone: false },
            ControlResponse::RequestCameraKeyframe {},
            ControlResponse::Agent(AgentEvent::Threads { threads: vec![agent_thread()] }),
            ControlResponse::Agent(AgentEvent::ThreadUpdate {
                thread: agent_thread(),
                reset: false,
                items: vec![
                    agent_item(),
                    AgentItem {
                        id: "item_2".into(),
                        kind: ItemKind::Todo,
                        state: ItemState::Done,
                        text: "Plan".into(),
                        detail: None,
                        output: None,
                        files: vec!["Pinnace.swift".into()],
                        images: vec!["/tmp/a.png".into()],
                        exit_code: None,
                        todos: vec![AgentTodo { text: "Write the test".into(), state: ItemState::Pending }],
                    },
                ],
            }),
            ControlResponse::Agent(AgentEvent::ThreadStarted { thread: agent_thread() }),
            ControlResponse::Agent(AgentEvent::Models {
                provider: "codex".into(),
                models: vec![AgentModel {
                    id: "gpt-5".into(),
                    name: "GPT-5".into(),
                    detail: Some("Balanced".into()),
                    is_default: true,
                    efforts: vec!["low".into(), "high".into()],
                    default_effort: Some("low".into()),
                    options: vec![AgentConfigOption {
                        id: "tier".into(),
                        role: AgentOptionRole::Speed,
                        label: None,
                        choices: vec![AgentOptionChoice { id: "fast".into(), name: "Fast".into(), detail: None }],
                        default_value: None,
                    }],
                }],
                capabilities: vec![AgentCapability::Rename, AgentCapability::Fork],
                config_options: vec![AgentConfigOption {
                    id: "sandbox".into(),
                    role: AgentOptionRole::Custom,
                    label: Some("Sandbox".into()),
                    choices: vec![AgentOptionChoice { id: "read-only".into(), name: "Read-only".into(), detail: None }],
                    default_value: Some("read-only".into()),
                }],
            }),
            ControlResponse::Agent(AgentEvent::Error {
                provider: "codex".into(),
                id: Some("thr_1".into()),
                failure: Failure::ReadOnly {},
            }),
            ControlResponse::Agent(AgentEvent::Error {
                provider: "claude".into(),
                id: None,
                failure: Failure::RequestGone {},
            }),
            ControlResponse::Porthole { id: "simulators".into(), message: vec![0xA1, 0x00, 0xA0] },
            ControlResponse::Vibration {
                pattern: Some(VibrationPattern {
                    steps: vec![
                        VibrationStep::Tap { intensity: 0.7, sharpness: 1.0 },
                        VibrationStep::Pause { milliseconds: 60 },
                        VibrationStep::Buzz { milliseconds: 300, from: 0.0, to: 0.5, sharpness: 0.25 },
                    ],
                    repeat_from: Some(1),
                }),
            },
            ControlResponse::Vibration { pattern: None },
            ControlResponse::Dragging {
                items: vec![DragItem { transfer: HOST_TRANSFERS, name: "Notes.txt".into(), is_folder: false }],
            },
        ]
    }

    #[test]
    fn every_request_round_trips_as_one_entry_map() {
        for request in all_requests() {
            let bytes = request.encode();
            assert_eq!(bytes[0], 0xA1, "{request:?}");
            assert_eq!(ControlRequest::decode(&bytes).unwrap(), request);
        }
    }

    #[test]
    fn every_response_round_trips_as_one_entry_map() {
        for response in all_responses() {
            let bytes = response.encode();
            assert_eq!(bytes[0], 0xA1, "{response:?}");
            assert_eq!(ControlResponse::decode(&bytes).unwrap(), response);
        }
    }

    #[test]
    fn fieldless_messages_are_an_index_and_an_empty_map() {
        assert_eq!(ControlRequest::Leave {}.encode(), [0xA1, 0x03, 0xA0]);
        assert_eq!(ControlRequest::TakeControl {}.encode(), [0xA1, 0x04, 0xA0]);
        assert_eq!(ControlRequest::decode(&[0xA1, 0x03, 0xA0]).unwrap(), ControlRequest::Leave {});
        assert_eq!(ControlRequest::decode(&[0xA1, 0x04, 0xA0]).unwrap(), ControlRequest::TakeControl {});
    }

    #[test]
    fn fields_are_keyed_by_declaration_order() {
        assert_eq!(
            ControlRequest::ResizeDisplay(display(DisplayMode::FullScreen, 2.0)).encode(),
            [
                0xA1, 0x05, 0xA1, 0x00, 0xA3, 0x00, 0xA2, 0x00, 0x19, 0x04, 0x9C, 0x01, 0x19, 0x09, 0xFC, 0x01, 0x01,
                0x02, 0xFA, 0x40, 0x00, 0x00, 0x00
            ]
        );
    }

    #[test]
    fn failures_are_cases_not_text() {
        let failed = ControlResponse::ActionFailed { failure: Failure::Accessibility {} };
        assert_eq!(failed.encode(), [0xA1, 0x0C, 0xA1, 0x00, 0xA1, 0x00, 0xA0]);
        let other = ControlResponse::ActionFailed { failure: Failure::Other { detail: "x".into() } };
        assert_eq!(other.encode(), [0xA1, 0x0C, 0xA1, 0x00, 0xA1, 0x14, 0xA1, 0x00, 0x61, b'x']);
        assert!(ControlResponse::decode(&[0xA1, 0x0C, 0xA1, 0x00, 0x61, b'x']).is_err());
    }

    #[test]
    fn controller_cases_are_indexed_you_other_nobody() {
        let you = ControlResponse::Controller { controller: Controller::You {}, shows_window: true };
        assert_eq!(you.encode(), [0xA1, 0x04, 0xA2, 0x00, 0xA1, 0x00, 0xA0, 0x01, 0xF5]);
        let nobody = ControlResponse::Controller { controller: Controller::Nobody {}, shows_window: false };
        assert_eq!(nobody.encode(), [0xA1, 0x04, 0xA2, 0x00, 0xA1, 0x02, 0xA0, 0x01, 0xF4]);
        let other = ControlResponse::Controller { controller: Controller::Other { name: "iPad".into() }, shows_window: false };
        assert_eq!(
            other.encode(),
            [0xA1, 0x04, 0xA2, 0x00, 0xA1, 0x01, 0xA1, 0x00, 0x64, 0x69, 0x50, 0x61, 0x64, 0x01, 0xF4]
        );
    }

    #[test]
    fn byte_fields_are_byte_strings() {
        let exchange = ControlRequest::Admission(AdmissionRequest::CodeExchange { message: vec![0xFB, 0xFF] });
        assert_eq!(exchange.encode(), [0xA1, 0x00, 0xA1, 0x00, 0xA1, 0x02, 0xA1, 0x00, 0x42, 0xFB, 0xFF]);
    }

    #[test]
    fn byte_lists_are_lists_of_byte_strings() {
        let prompt = thread(ThreadAction::Prompt {
            text: String::new(),
            images: vec![vec![0xFB, 0xFF]],
            settings: AgentSettings { model: None, effort: None, options: Vec::new() },
        });
        let bytes = prompt.encode();
        assert!(bytes.windows(4).any(|window| window == [0x81, 0x42, 0xFB, 0xFF]));
    }

    #[test]
    fn a_thread_action_and_a_menu_source_are_messages_of_their_own() {
        let watch = ControlRequest::Agent(AgentCommand::Thread {
            provider: "c".into(),
            id: "t".into(),
            action: ThreadAction::Watch {},
        });
        assert_eq!(
            watch.encode(),
            [0xA1, 0x10, 0xA1, 0x00, 0xA1, 0x03, 0xA3, 0x00, 0x61, b'c', 0x01, 0x61, b't', 0x02, 0xA1, 0x00, 0xA0]
        );
        let dock = ControlRequest::Menu(MenuRequest::Fetch { source: MenuSource::Dock { path: "/A".into() } });
        assert_eq!(dock.encode(), [0xA1, 0x0B, 0xA1, 0x00, 0xA1, 0x00, 0xA1, 0x00, 0xA1, 0x01, 0xA1, 0x00, 0x62, b'/', b'A']);
        let slide = ControlRequest::TouchBar(TouchBarRequest::SetValue { pid: 1, path: path(&[0]), value: 0.5 });
        assert_eq!(
            slide.encode(),
            [0xA1, 0x0C, 0xA1, 0x00, 0xA1, 0x02, 0xA3, 0x00, 0x01, 0x01, 0x81, 0x00, 0x02, 0xFA, 0x3F, 0x00, 0x00, 0x00]
        );
    }

    #[test]
    fn an_unlocked_screen_is_a_lock_without_a_user() {
        assert_eq!(ControlResponse::ScreenLock { user: None }.encode(), [0xA1, 0x0E, 0xA0]);
    }

    #[test]
    fn requests_are_allowed_only_in_their_phases() {
        use SessionPhase::*;
        let phases = |request: ControlRequest| request.phases();
        assert_eq!(phases(ControlRequest::Admission(AdmissionRequest::CodeExchange { message: Vec::new() })), [Admission]);
        assert_eq!(phases(ControlRequest::Admission(AdmissionRequest::RequestPairing {})), [Admission, Admitted]);
        assert_eq!(phases(ControlRequest::BeginSession { options: options(), role: SessionRole::Control }), [Admitted]);
        assert_eq!(phases(ControlRequest::Leave {}), [Admitted, Starting, Session]);
        assert_eq!(phases(ControlRequest::FetchPreview {}), [Admitted, Session]);
        assert_eq!(phases(thread(ThreadAction::Interrupt {})), [Admitted, Session]);
        assert_eq!(phases(ControlRequest::ResizeDisplay(display(DisplayMode::Windowed, 2.0))), [Session]);
        assert_eq!(phases(ControlRequest::SetStream(stream())), [Session]);
        let press = ControlRequest::Menu(MenuRequest::Press { source: MenuSource::Dock { path: "/A".into() }, item: Vec::new() });
        assert_eq!(phases(press), [Session]);
    }

    #[test]
    fn absent_fields_are_left_out_and_null_is_refused() {
        let focus = ControlResponse::TextInput { state: None, focused: false };
        assert_eq!(focus.encode(), [0xA1, 0x0D, 0xA0]);
        assert_eq!(ControlResponse::decode(&[0xA1, 0x0D, 0xA0]).unwrap(), focus);
        assert!(ControlResponse::decode(&[0xA1, 0x0D, 0xA1, 0x00, 0xF6]).is_err());
    }

    #[test]
    fn integers_do_not_stand_in_for_floats() {
        let moved = ControlResponse::TextInput {
            state: Some(TextInputState { frame: CgRect(WireRect { x: 1.0, y: 2.0, width: 3.0, height: 4.0 }), caret: None }),
            focused: false,
        };
        assert_eq!(ControlResponse::decode(&moved.encode()).unwrap(), moved);
        let integral = [0xA1, 0x0D, 0xA1, 0x00, 0xA1, 0x00, 0xA4, 0x00, 0x01, 0x01, 0x02, 0x02, 0x03, 0x03, 0x04];
        assert!(ControlResponse::decode(&integral).is_err());
        assert!(ControlResponse::decode(&[0xA1, 0x0D, 0xA1, 0x00, 0xA1, 0x00]).is_err());
    }

    #[test]
    fn unknown_fields_and_messages_are_errors() {
        assert!(ControlRequest::decode(&[0xA1, 0x04, 0xA1, 0x00, 0x01]).is_err());
        assert!(ControlRequest::decode(&[0xA1, 0x18, 0x63, 0xA0]).is_err());
        assert!(ControlResponse::decode(&[0xA1, 0x0D, 0xA1, 0x05, 0xF6]).is_err());
    }

    #[test]
    fn unnamed_fields_are_keyed_from_zero() {
        assert_eq!(ControlRequest::Text("a".into()).encode(), [0xA1, 0x08, 0xA1, 0x00, 0x61, b'a']);
        assert!(ControlRequest::decode(&[0xA1, 0x08, 0xA1, 0x01, 0x61, b'a']).is_err());
        assert!(ControlRequest::decode(&[0xA1, 0x08, 0xA2, 0x00, 0x61, b'a', 0x01, 0x61, b'b']).is_err());
        assert!(ControlRequest::decode(&[0xA1, 0x08, 0xA0]).is_err());
        assert!(ControlRequest::decode(&[0xA1, 0x08, 0x61, b'a']).is_err());
    }

    #[test]
    fn exactly_one_entry() {
        assert!(ControlRequest::decode(&[0xA2, 0x03, 0xA0, 0x04, 0xA0]).is_err());
        assert!(ControlRequest::decode(&[0xA0]).is_err());
    }

    #[test]
    fn missing_fields_and_wrong_types_are_errors() {
        assert!(ControlRequest::decode(&[0xA1, 0x05, 0xA1, 0x00, 0xA1, 0x00, 0x19, 0x04, 0x9C]).is_err());
        assert!(ControlRequest::decode(&[0xA1, 0x05, 0xA1, 0x00, 0xA2, 0x00, 0xF9, 0x3C, 0x00, 0x01, 0x19, 0x09, 0xFC]).is_err());
        assert!(ControlRequest::decode(&[0xA1, 0x05, 0xA1, 0x00, 0xA2, 0x00, 0xF6, 0x01, 0x19, 0x09, 0xFC]).is_err());
        assert!(ControlRequest::decode(&[0xA1, 0x04, 0x80]).is_err());
        assert!(ControlRequest::decode(&[0xA1, 0x05, 0xA1, 0x00, 0x82, 0x19, 0x04, 0x9C, 0x19, 0x09, 0xFC]).is_err());
        assert!(ControlRequest::decode(&[0xA1, 0x08, 0xA1, 0x00, 0x41, 0x61]).is_err());
    }

    #[test]
    fn text_keeps_its_bytes_and_fields_come_in_order() {
        let bom = [0xA1, 0x00, 0xA1, 0x00, 0xA1, 0x01, 0xA1, 0x00, 0xA2, 0x00, 0x63, 0xEF, 0xBB, 0xBF, 0x01, 0x00];
        assert_eq!(
            ControlRequest::decode(&bom).unwrap(),
            ControlRequest::Admission(AdmissionRequest::RequestCode {
                client: ClientInfo { name: "\u{FEFF}".into(), kind: DeviceKind::Iphone },
            })
        );
        assert!(ControlRequest::decode(&[0xA1, 0x05, 0xA1, 0x00, 0xA2, 0x01, 0x19, 0x09, 0xFC, 0x00, 0x19, 0x04, 0x9C]).is_err());
    }

    #[test]
    fn an_unknown_field_inside_a_model_is_refused() {
        let mut hello = vec![0xA1, 0x00, 0xA1, 0x00, 0xA6, 0x00, 0x66];
        hello.extend_from_slice(b"Studio");
        hello.extend([0x01, 0x00, 0x02, 0x65]);
        hello.extend_from_slice(b"0.1.7");
        hello.extend([0x03, 0x81, 0x00, 0x04, 0x80, 0x08, 0x80]);
        assert_eq!(
            ControlResponse::decode(&hello).unwrap(),
            ControlResponse::Hello {
                host: HostInfo {
                    computer_name: "Studio".into(),
                    platform: HostPlatform::Macos,
                    version: "0.1.7".into(),
                    features: vec![HostFeature::Launcher],
                    agent_providers: Vec::new(),
                    controller: None,
                    locked: None,
                    update: None,
                    portholes: vec![],
                },
            }
        );
        let mut unknown = hello.clone();
        unknown[4] = 0xA7;
        unknown.extend([0x09, 0x02]);
        assert!(ControlResponse::decode(&unknown).is_err());
    }

    #[test]
    fn an_array_claiming_a_million_items_that_never_come_is_refused() {
        assert!(ControlRequest::decode(&[0xA1, 0x0A, 0xA1, 0x00, 0xA1, 0x00, 0xA1, 0x00, 0x9A, 0x00, 0x0F, 0x42, 0x40]).is_err());
    }
}
