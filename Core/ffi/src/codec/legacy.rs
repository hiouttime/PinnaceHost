//! The control layout spoken by Host 0.1.6. Its preamble is the same as today's, but the case
//! and field indices differ. Keep the old declaration order here and share the unchanged payload
//! types and strict CBOR codec. Only current messages reach the host and its phase checks.

use super::{cbor, messages::*};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
enum Request {
    RequestCode { client: ClientInfo },
    PasskeyCommit {
        round: Integer,
        #[serde(with = "cbor::bytes")]
        commitment: Vec<u8>,
    },
    PasskeyReveal {
        round: Integer,
        #[serde(with = "cbor::bytes")]
        nonce: Vec<u8>,
    },
    Authenticate { password: String, client: ClientInfo },
    RequestPairing {},
    FetchPreview {},
    BeginSession { options: Options, role: SessionRole },
    TakeControl {},
    ResizeDisplay(DisplaySize),
    RequestKeyframe {},
    SetMaxBitrate { bitrate: Integer },
    SetFitsContent { fits: bool },
    Text(String),
    LeaveTextInput {},
    FetchMenuBar {},
    FetchMenu { pid: i32, index: Integer },
    PressMenuItem { pid: i32, path: Vec<Integer> },
    FetchTouchBar {},
    PressTouchBarItem { pid: i32, path: Vec<Integer> },
    FetchLauncher { cached_icons: Vec<String> },
    OpenApp { path: String },
    ShowWindow { id: u32 },
    CloseWindow { id: Option<u32> },
    Unlock { password: String, target: UnlockTarget },
    SetAudio { on: bool },
    CaptureFailed { reason: CaptureFailure },
    FetchDockMenu { path: String },
    PressDockMenuItem { path: String, item: Vec<Integer> },
    SetTouchBarValue { pid: i32, path: Vec<Integer>, value: f64 },
    FetchThreads { provider: Option<String> },
    WatchThread { provider: String, id: String },
    UnwatchThread { provider: String, id: String },
    StartThread { provider: String, cwd: Option<String> },
    SendPrompt {
        provider: String,
        id: String,
        text: String,
        #[serde(with = "cbor::byte_lists")]
        images: Vec<Vec<u8>>,
        settings: AgentSettings,
    },
    AnswerRequest {
        provider: String,
        id: String,
        request: String,
        decision: Decision,
        text: Option<String>,
        answers: Vec<Vec<String>>,
    },
    InterruptThread { provider: String, id: String },
    RenameThread { provider: String, id: String, title: String },
    FetchModels { provider: String },
    ForkThread { provider: String, id: String },
    RevertThread { provider: String, id: String, before_item: String },
    CompactThread { provider: String, id: String },
    StartReview { provider: String, id: String, target: AgentReviewTarget },
    FetchItemImage { provider: String, id: String, path: String },
    SendTerminalInput { provider: String, id: String, item: String, text: String },
    Leave {},
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Options {
    display: DisplaySize,
    max_bitrate: Integer,
    full_chroma: bool,
    hdr: bool,
    max_fps: Option<Integer>,
    fits_content: bool,
    video_codecs: Vec<VideoCodec>,
    audio_codecs: Vec<AudioCodec>,
    audio: bool,
}

// The old display was always a windowed stage, drawn at up to two pixels per point.
fn display(size: DisplaySize) -> DisplayRequest {
    DisplayRequest { size, mode: DisplayMode::Windowed, scale: 2.0 }
}

impl From<Options> for SessionOptions {
    fn from(old: Options) -> Self {
        Self {
            display: display(old.display),
            stream: StreamOptions {
                max_bitrate: old.max_bitrate,
                max_fps: old.max_fps,
                frame_spread: Integer(1),
                fits_content: old.fits_content,
                audio: old.audio,
            },
            full_chroma: old.full_chroma,
            hdr: old.hdr,
            video_codecs: old.video_codecs,
            audio_codecs: old.audio_codecs,
        }
    }
}

/// The older client changes bitrate, fitting and audio separately. Each update needs the
/// stream settings from the last beginSession or setStream on this connection.
#[uniffi::export]
pub fn decode_legacy_request(payload: Vec<u8>, stream: Option<StreamOptions>) -> Option<ControlRequest> {
    use ControlRequest as Current;
    use Request as Old;

    let thread = |provider, id, action| Current::Thread { provider, id, action };
    Some(match cbor::from_slice::<Request>(&payload).ok()? {
        Old::RequestCode { client } => Current::RequestCode { client },
        Old::PasskeyCommit { round, commitment } => Current::PasskeyCommit { round, commitment },
        Old::PasskeyReveal { round, nonce } => Current::PasskeyReveal { round, nonce },
        Old::Authenticate { password, client } => Current::Authenticate { password, client },
        Old::RequestPairing {} => Current::RequestPairing {},
        Old::FetchPreview {} => Current::FetchPreview {},
        Old::TakeControl {} => Current::TakeControl {},
        Old::RequestKeyframe {} => Current::RequestKeyframe {},
        Old::Text(value) => Current::Text(value),
        Old::LeaveTextInput {} => Current::LeaveTextInput {},
        Old::FetchMenuBar {} => Current::FetchMenuBar {},
        Old::FetchTouchBar {} => Current::FetchTouchBar {},
        Old::FetchLauncher { cached_icons } => Current::FetchLauncher { cached_icons },
        Old::OpenApp { path } => Current::OpenApp { path },
        Old::ShowWindow { id } => Current::ShowWindow { id },
        Old::CloseWindow { id } => Current::CloseWindow { id },
        Old::Unlock { password, target } => Current::Unlock { password, target },
        Old::CaptureFailed { reason } => Current::CaptureFailed { reason },
        Old::FetchThreads { provider } => Current::FetchThreads { provider },
        Old::StartThread { provider, cwd } => Current::StartThread { provider, cwd },
        Old::FetchModels { provider } => Current::FetchModels { provider },
        Old::Leave {} => Current::Leave {},
        Old::BeginSession { options, role } => Current::BeginSession { options: options.into(), role },
        Old::ResizeDisplay(size) => Current::ResizeDisplay(display(size)),
        Old::SetMaxBitrate { bitrate } => Current::SetStream(StreamOptions { max_bitrate: bitrate, ..stream? }),
        Old::SetFitsContent { fits } => Current::SetStream(StreamOptions { fits_content: fits, ..stream? }),
        Old::SetAudio { on } => Current::SetStream(StreamOptions { audio: on, ..stream? }),
        Old::FetchMenu { pid, index } => Current::FetchMenu { source: MenuSource::Bar { pid, index } },
        Old::PressMenuItem { pid, mut path } => {
            // The first component used to name the menu itself.
            if path.is_empty() {
                return None;
            }
            let index = path.remove(0);
            Current::PressMenuItem { source: MenuSource::Bar { pid, index }, item: path }
        }
        Old::FetchDockMenu { path } => Current::FetchMenu { source: MenuSource::Dock { path } },
        Old::PressDockMenuItem { path, item } => Current::PressMenuItem { source: MenuSource::Dock { path }, item },
        Old::PressTouchBarItem { pid, path } => Current::TouchBarItem { pid, path, action: TouchBarAction::Press {} },
        Old::SetTouchBarValue { pid, path, value } => {
            Current::TouchBarItem { pid, path, action: TouchBarAction::SetValue { value } }
        }
        Old::WatchThread { provider, id } => thread(provider, id, ThreadAction::Watch {}),
        Old::UnwatchThread { provider, id } => thread(provider, id, ThreadAction::Unwatch {}),
        Old::SendPrompt { provider, id, text, images, settings } => {
            thread(provider, id, ThreadAction::Prompt { text, images, settings })
        }
        Old::AnswerRequest { provider, id, request, decision, text, answers } => {
            thread(provider, id, ThreadAction::Answer { request, decision, text, answers })
        }
        Old::InterruptThread { provider, id } => thread(provider, id, ThreadAction::Interrupt {}),
        Old::RenameThread { provider, id, title } => thread(provider, id, ThreadAction::Rename { title }),
        Old::ForkThread { provider, id } => thread(provider, id, ThreadAction::Fork {}),
        Old::RevertThread { provider, id, before_item } => thread(provider, id, ThreadAction::Revert { before_item }),
        Old::CompactThread { provider, id } => thread(provider, id, ThreadAction::Compact {}),
        Old::StartReview { provider, id, target } => thread(provider, id, ThreadAction::Review { target }),
        Old::FetchItemImage { provider, id, path } => thread(provider, id, ThreadAction::FetchImage { path }),
        Old::SendTerminalInput { provider, id, item, text } => {
            thread(provider, id, ThreadAction::TerminalInput { item, text })
        }
    })
}

#[derive(Serialize)]
enum Response {
    Hello { host: Host },
    PairingRequired {},
    PasswordRequired { user: MacUser },
    PasswordRejected {},
    EnterCode {},
    PasskeyCommit {
        round: Integer,
        #[serde(with = "cbor::bytes")]
        commitment: Vec<u8>,
    },
    PasskeyReveal {
        round: Integer,
        #[serde(with = "cbor::bytes")]
        nonce: Vec<u8>,
    },
    CodeRejected { reason: CodeRejection },
    AuthenticationFailed { reason: AuthenticationFailure },
    SessionReady { display: DisplaySize, video_codec: VideoCodec, audio_codec: AudioCodec },
    Controller { controller: Controller, shows_window: bool },
    SessionFailed { failure: Failure },
    Display(DisplaySize),
    Quality(StreamQuality),
    MenuBar(MenuBar),
    Menu { pid: i32, index: Integer, items: Vec<MenuItem> },
    MenuFailed { failure: Failure },
    Launcher { contents: LauncherContents },
    Launched {},
    LaunchFailed { failure: Failure },
    AwaitingWindow { app_name: String },
    NoWindowOpened {},
    WindowClosed {},
    CloseFailed { failure: Failure },
    TouchBar { pid: i32, items: Vec<TouchBarItem> },
    TouchBarFailed { failure: Failure },
    TextInputFocus {
        #[serde(skip_serializing_if = "Option::is_none")]
        state: Option<TextInputState>,
    },
    TextInputMoved { state: TextInputState },
    ScreenLocked { user: MacUser },
    ScreenUnlocked {},
    UnlockFailed { reason: UnlockFailure },
    CaptureWanted {
        #[serde(skip_serializing_if = "Option::is_none")]
        camera: Option<CameraWant>,
    },
    RequestCameraKeyframe {},
    DockMenu { path: String, items: Vec<MenuItem> },
    CloseButton {
        #[serde(skip_serializing_if = "Option::is_none")]
        rect: Option<WireRect>,
    },
    Threads { threads: Vec<AgentThread> },
    ThreadUpdate { thread: AgentThread, reset: bool, items: Vec<AgentItem> },
    ThreadStarted { thread: AgentThread },
    Models { provider: String, models: Vec<AgentModel> },
    ThreadError {
        provider: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        failure: Failure,
    },
    AuthPrompt {
        #[serde(skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
}

#[derive(Serialize)]
struct Host {
    computer_name: String,
    platform: HostPlatform,
    features: Vec<Feature>,
    #[serde(skip_serializing_if = "Option::is_none")]
    controller: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    locked: Option<MacUser>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent_providers: Option<Vec<String>>,
}

#[derive(Serialize)]
enum Feature {
    Launcher,
    MenuBar,
    TouchBar,
    TextInput,
    Unlock,
    Audio,
    Camera,
    Agents,
}

impl From<HostInfo> for Host {
    fn from(host: HostInfo) -> Self {
        let mut features: Vec<_> = host
            .features
            .into_iter()
            .map(|feature| match feature {
                HostFeature::Launcher => Feature::Launcher,
                HostFeature::MenuBar => Feature::MenuBar,
                HostFeature::TouchBar => Feature::TouchBar,
                HostFeature::TextInput => Feature::TextInput,
                HostFeature::Unlock => Feature::Unlock,
                HostFeature::Audio => Feature::Audio,
                HostFeature::Camera => Feature::Camera,
            })
            .collect();
        let agent_providers = if host.agent_providers.is_empty() {
            None
        } else {
            features.push(Feature::Agents);
            Some(host.agent_providers)
        };
        Self {
            computer_name: host.computer_name,
            platform: host.platform,
            features,
            controller: host.controller,
            locked: host.locked,
            agent_providers,
        }
    }
}

/// A legacy client has no clipboard push. All other replies have a representation in the old layout.
#[uniffi::export]
pub fn encode_legacy_response(response: ControlResponse) -> Option<Vec<u8>> {
    use ControlResponse as Current;
    use Response as Old;

    let old = match response {
        Current::Hello { host } => Old::Hello { host: host.into() },
        Current::Menu { source: MenuSource::Bar { pid, index }, items } => Old::Menu { pid, index, items },
        Current::Menu { source: MenuSource::Dock { path }, items } => Old::DockMenu { path, items },
        Current::ScreenLock { user: Some(user) } => Old::ScreenLocked { user },
        Current::ScreenLock { user: None } => Old::ScreenUnlocked {},
        Current::Pasteboard { .. } => return None,
        Current::PairingRequired {} => Old::PairingRequired {},
        Current::PasswordRequired { user } => Old::PasswordRequired { user },
        Current::PasswordRejected {} => Old::PasswordRejected {},
        Current::EnterCode {} => Old::EnterCode {},
        Current::PasskeyCommit { round, commitment } => Old::PasskeyCommit { round, commitment },
        Current::PasskeyReveal { round, nonce } => Old::PasskeyReveal { round, nonce },
        Current::CodeRejected { reason } => Old::CodeRejected { reason },
        Current::AuthenticationFailed { reason } => Old::AuthenticationFailed { reason },
        Current::SessionReady { display, video_codec, audio_codec } => {
            Old::SessionReady { display, video_codec, audio_codec }
        }
        Current::Controller { controller, shows_window } => Old::Controller { controller, shows_window },
        Current::SessionFailed { failure } => Old::SessionFailed { failure },
        Current::Display(value) => Old::Display(value),
        Current::Quality(value) => Old::Quality(value),
        Current::MenuBar(value) => Old::MenuBar(value),
        Current::MenuFailed { failure } => Old::MenuFailed { failure },
        Current::Launcher { contents } => Old::Launcher { contents },
        Current::Launched {} => Old::Launched {},
        Current::LaunchFailed { failure } => Old::LaunchFailed { failure },
        Current::AwaitingWindow { app_name } => Old::AwaitingWindow { app_name },
        Current::NoWindowOpened {} => Old::NoWindowOpened {},
        Current::WindowClosed {} => Old::WindowClosed {},
        Current::CloseFailed { failure } => Old::CloseFailed { failure },
        Current::TouchBar { pid, items } => Old::TouchBar { pid, items },
        Current::TouchBarFailed { failure } => Old::TouchBarFailed { failure },
        Current::TextInputFocus { state } => Old::TextInputFocus { state },
        Current::TextInputMoved { state } => Old::TextInputMoved { state },
        Current::UnlockFailed { reason } => Old::UnlockFailed { reason },
        Current::CaptureWanted { camera } => Old::CaptureWanted { camera },
        Current::RequestCameraKeyframe {} => Old::RequestCameraKeyframe {},
        Current::CloseButton { rect } => Old::CloseButton { rect },
        Current::Threads { threads } => Old::Threads { threads },
        Current::ThreadUpdate { thread, reset, items } => Old::ThreadUpdate { thread, reset, items },
        Current::ThreadStarted { thread } => Old::ThreadStarted { thread },
        Current::Models { provider, models } => Old::Models { provider, models },
        Current::ThreadError { provider, id, failure } => Old::ThreadError { provider, id, failure },
        Current::AuthPrompt { text } => Old::AuthPrompt { text },
    };
    Some(cbor::to_vec(&old).expect("a message the profile holds"))
}
