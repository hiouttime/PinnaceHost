use std::task::{Context, Poll, Waker};

use pinnace_protocol::codec::{CgRect, DeviceKind, HostPlatform, HostUser, LauncherContents, UnlockMethod, WireRect};

use super::files::FileStage;
use super::script::{HostScript, ScriptedHost};
use super::*;
use crate::client::stream::{StreamBudget, StreamLevel, StreamSight};
use crate::codec::{AdmissionRequest, AdmissionResponse, AgentEvent};

const KEY: &str = "host-key";
const PASSWORD: &str = "right";

/// The device a session is on, and the host it reaches, which answers as the test has it.
struct Desk {
    known: bool,
    locked: bool,
    operated: bool,
    hosts: UnboundedSender<Arc<ScriptedHost>>,
    heard: UnboundedSender<ControlRequest>,
}

struct Ear {
    heard: UnboundedSender<ControlRequest>,
    host: Mutex<Option<Arc<ScriptedHost>>>,
    greeting: ControlResponse,
}

impl HostScript for Ear {
    fn heard(&self, request: ControlRequest) {
        let host = self.host.lock().unwrap().clone().unwrap();
        match &request {
            ControlRequest::Admission(AdmissionRequest::Authenticate { password, .. }) => {
                host.say(match password.as_str() {
                    PASSWORD => self.greeting.clone(),
                    _ => ControlResponse::Admission(AdmissionResponse::PasswordRejected {}),
                });
            }
            ControlRequest::BeginSession { options, .. } => {
                host.say(ControlResponse::SessionReady {
                    display: options.display.size,
                    video_codec: VideoCodec::Hevc,
                    audio_codec: AudioCodec::Opus,
                    fixed_display: false,
                });
                host.say(ControlResponse::Controller { controller: Controller::You {}, shows_window: false });
            }
            _ => {}
        }
        let _ = self.heard.send(request);
    }
}

fn user() -> HostUser {
    HostUser { name: "Ann".into(), picture: None, computer_name: "Studio".into(), method: UnlockMethod::Password }
}

#[async_trait::async_trait]
impl SessionApp for Desk {
    async fn dial(&self) -> Option<SessionDial> {
        let greeting = ControlResponse::Hello {
            host: HostInfo {
                computer_name: "Studio".into(),
                platform: HostPlatform::Macos,
                version: "1".into(),
                features: vec![HostFeature::Files, HostFeature::Unlock],
                agent_providers: vec![],
                controller: self.operated.then(|| "Tablet".into()),
                locked: self.locked.then(user),
                update: None,
                portholes: vec![],
            },
        };
        let ear = Arc::new(Ear { heard: self.heard.clone(), host: Mutex::default(), greeting: greeting.clone() });
        let host = ScriptedHost::new(KEY.into(), "890123".into(), user(), ear.clone());
        *ear.host.lock().unwrap() = Some(host.clone());
        host.say(match self.known {
            true => greeting,
            false => ControlResponse::Admission(AdmissionResponse::PairingRequired {}),
        });
        let dial = SessionDial {
            relay: host.relay(),
            known_keys: self.known.then(|| KEY.into()).into_iter().collect(),
            password: None,
            full_chroma: false,
            hdr: true,
            captures: vec![],
        };
        self.hosts.send(host).unwrap();
        Some(dial)
    }
}

struct Fixture {
    session: Arc<LiveSession>,
    hosts: UnboundedReceiver<Arc<ScriptedHost>>,
    heard: UnboundedReceiver<ControlRequest>,
}

fn view(width: f64) -> SessionView {
    let area = StreamArea { width, height: 800.0, scale: 2.0, is_phone: false };
    SessionView { area, mode: DisplayMode::Windowed, more_content: false }
}

fn choice(sight: StreamSight) -> StreamChoice {
    let budget = StreamBudget::Level { level: StreamLevel::Automatic };
    StreamChoice { budget, saves_data: true, saves_power: false, sight, audio: true, porthole: None }
}

impl Fixture {
    fn new(known: bool, locked: bool, operated: bool) -> Self {
        let (hosts_tx, hosts) = mpsc::unbounded_channel();
        let (heard_tx, heard) = mpsc::unbounded_channel();
        let desk = Desk { known, locked, operated, hosts: hosts_tx, heard: heard_tx };
        let client = ClientInfo { name: "Phone".into(), kind: DeviceKind::Iphone };
        let icons = std::env::temp_dir().join(format!("pinnace-icons-{}", std::process::id()));
        let icons = icons.to_str().unwrap().into();
        let session = LiveSession::new(Arc::new(desk), client, None, icons, view(1000.0), choice(StreamSight::Screen));
        session.connect();
        Fixture { session, hosts, heard }
    }

    async fn live() -> (Self, Arc<ScriptedHost>) {
        let mut fixture = Fixture::new(true, false, false);
        let host = fixture.host().await;
        fixture.phase(|phase| matches!(phase, SessionPhase::Live)).await;
        fixture.asked(|request| matches!(request, ControlRequest::Stage(StageRequest::Launcher { .. }))).await;
        (fixture, host)
    }

    async fn host(&mut self) -> Arc<ScriptedHost> {
        within(self.hosts.recv()).await.unwrap()
    }

    /// The next change that is `wanted`, past the others.
    async fn change<R>(&self, wanted: impl Fn(SessionChange) -> Option<R>) -> R {
        loop {
            if let Some(found) = wanted(within(self.session.next_change()).await.unwrap()) {
                return found;
            }
        }
    }

    async fn phase(&self, wanted: impl Fn(&SessionPhase) -> bool) -> SessionPhase {
        self.change(|change| match change {
            SessionChange::Phase { phase } if wanted(&phase) => Some(phase),
            _ => None,
        })
        .await
    }

    /// The next request the host hears that is `wanted`, past the others.
    async fn asked(&mut self, wanted: impl Fn(&ControlRequest) -> bool) -> ControlRequest {
        loop {
            let request = within(self.heard.recv()).await.unwrap();
            if wanted(&request) {
                return request;
            }
        }
    }
}

async fn within<F: Future>(future: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(10), future).await.expect("in time")
}

#[tokio::test]
async fn an_unknown_host_pairs_and_its_password_is_offered_to_keep() {
    let fixture = Fixture::new(false, false, false);
    let pairs = |phase: &SessionPhase| matches!(phase, SessionPhase::Pairing { .. });
    let answers = [
        PairingAnswer::Code { code: "890000".into() },
        PairingAnswer::Code { code: "890123".into() },
        PairingAnswer::Password { password: "typo".into() },
        PairingAnswer::Password { password: PASSWORD.into() },
    ];
    for answer in answers {
        fixture.phase(pairs).await;
        fixture.session.answer_pairing(answer);
        fixture.phase(|phase| matches!(phase, SessionPhase::Verifying)).await;
    }
    let key = fixture.change(|change| if let SessionChange::Admitted { key, .. } = change { Some(key) } else { None });
    assert_eq!(key.await, KEY);
    let taken = |change| if let SessionChange::PasswordTaken { password } = change { Some(password) } else { None };
    assert_eq!(fixture.change(taken).await, PASSWORD);
    fixture.phase(|phase| matches!(phase, SessionPhase::Live)).await;
}

#[tokio::test]
async fn a_host_in_use_is_left_alone_or_taken_over() {
    let mut fixture = Fixture::new(true, true, true);
    let asks = |phase: &SessionPhase| matches!(phase, SessionPhase::ChoosingRole { controller } if controller == "Tablet");
    fixture.phase(asks).await;
    fixture.session.answer_role(None);
    let ended = fixture.phase(|phase| matches!(phase, SessionPhase::Ended { .. })).await;
    assert!(matches!(ended, SessionPhase::Ended { error: ClientError::RoleDeclined }));

    fixture.host().await;
    fixture.session.connect();
    fixture.phase(asks).await;
    // The host tells its agents' news all the while the person takes to choose, which the session's start passes over.
    fixture.host().await.say(ControlResponse::Agent(AgentEvent::Threads { threads: vec![] }));
    fixture.session.answer_role(Some(SessionRole::Observe));
    let begun = fixture.asked(|request| matches!(request, ControlRequest::BeginSession { .. })).await;
    let ControlRequest::BeginSession { options, role } = begun else { unreachable!() };
    assert_eq!((role, options.display.size.width.0, options.stream.max_bitrate.0), (SessionRole::Observe, 1000, 150_000_000));
    fixture.change(|change| matches!(change, SessionChange::Unlock { state } if state.user.is_some()).then_some(())).await;
}

#[tokio::test]
async fn the_screen_of_a_user_without_a_password_is_unlocked_unasked() {
    let (mut fixture, host) = Fixture::live().await;
    let sent = |request: &ControlRequest| {
        matches!(request, ControlRequest::Unlock { .. } | ControlRequest::ResizeDisplay(_))
    };
    let locked = ControlResponse::ScreenLock { user: Some(HostUser { method: UnlockMethod::Nothing, ..user() }) };
    host.say(locked.clone());
    let empty = ControlRequest::Unlock { password: String::new(), target: UnlockTarget::Screen };
    assert_eq!(fixture.asked(sent).await, empty);

    // Told again that it is locked, as every session is as it starts, there is nothing new to unlock.
    host.say(locked);
    host.say(ControlResponse::ScreenLock { user: None });
    let unlocked = |change| matches!(change, SessionChange::Unlock { state } if state.user.is_none()).then_some(());
    fixture.change(unlocked).await;
    fixture.session.set_view(view(1200.0));
    assert!(matches!(fixture.asked(sent).await, ControlRequest::ResizeDisplay(_)), "the empty password went once");
}

#[tokio::test]
async fn a_session_the_network_dropped_is_made_again_and_one_the_host_ended_is_not() {
    let (mut fixture, host) = Fixture::live().await;
    host.fail(ClientError::NotResponding);
    fixture.phase(|phase| matches!(phase, SessionPhase::Reconnecting)).await;
    let again = fixture.host().await;
    let phase = fixture.phase(|_| true).await;
    assert!(matches!(phase, SessionPhase::Live), "nothing of the steps in between: {phase:?}");

    again.say(ControlResponse::SessionFailed { failure: Failure::EndedAtHost {} });
    let phase = fixture.phase(|_| true).await;
    assert!(matches!(phase, SessionPhase::Ended { error: ClientError::HostFailed { .. } }));
    assert!(fixture.hosts.try_recv().is_err());
}

#[tokio::test]
async fn a_host_never_reached_is_not_looked_for_again() {
    let mut fixture = Fixture::new(false, false, false);
    let host = fixture.host().await;
    fixture.phase(|phase| matches!(phase, SessionPhase::Pairing { .. })).await;
    host.fail(ClientError::Unreachable);
    let phase = fixture.phase(|_| true).await;
    assert!(matches!(phase, SessionPhase::Ended { error: ClientError::Unreachable }));
}

#[tokio::test]
async fn the_display_follows_the_view_while_this_device_operates_the_host() {
    let (mut fixture, host) = Fixture::live().await;
    let resizes = |request: &ControlRequest| matches!(request, ControlRequest::ResizeDisplay(_));
    fixture.session.set_view(view(1000.0));
    fixture.session.set_view(view(1200.0));
    let ControlRequest::ResizeDisplay(request) = fixture.asked(resizes).await else { unreachable!() };
    assert_eq!(request.size.width.0, 1200, "the same view asks for nothing");
    fixture.change(|change| matches!(change, SessionChange::Reshaping { limit_ms: 2_000 }).then_some(())).await;
    host.say(ControlResponse::Display(request.size));
    fixture.change(|change| matches!(change, SessionChange::Reshaped { resized: true }).then_some(())).await;

    // Another mode is a change of the display too, at the size it has.
    fixture.session.set_view(SessionView { mode: DisplayMode::Extended, ..view(1200.0) });
    let extended = DisplayRequest { mode: DisplayMode::Extended, ..request };
    assert_eq!(fixture.asked(resizes).await, ControlRequest::ResizeDisplay(extended));
    fixture.change(|change| matches!(change, SessionChange::Reshaping { .. }).then_some(())).await;
    host.say(ControlResponse::Display(request.size));
    fixture.change(|change| matches!(change, SessionChange::Reshaped { resized: false }).then_some(())).await;

    // Another device sizes the display for itself, and this one sizes it back as it takes over.
    host.say(ControlResponse::Controller { controller: Controller::Other { name: "Tablet".into() }, shows_window: false });
    host.say(ControlResponse::Display(DisplaySize { width: Integer(700), height: Integer(900) }));
    host.say(ControlResponse::Controller { controller: Controller::You {}, shows_window: false });
    assert_eq!(fixture.asked(resizes).await, ControlRequest::ResizeDisplay(extended));
}

#[tokio::test]
async fn the_stream_is_asked_for_again_only_when_it_comes_to_something_else() {
    let (mut fixture, _host) = Fixture::live().await;
    fixture.session.set_stream(choice(StreamSight::Screen));
    fixture.session.set_stream(choice(StreamSight::Unseen));
    let request = fixture.asked(|request| matches!(request, ControlRequest::SetStream(_))).await;
    assert_eq!(request, ControlRequest::SetStream(choice(StreamSight::Unseen).options(NetworkLink::Internet)));
}

#[tokio::test]
async fn a_menu_is_read_once_at_a_time() {
    let (mut fixture, host) = Fixture::live().await;
    let source = MenuSource::Dock { path: "/Mail".into() };
    let read = || {
        let (session, source) = (fixture.session.clone(), source.clone());
        tokio::spawn(async move { session.load_menu(source).await })
    };
    let fetches = |request: &ControlRequest| matches!(request, ControlRequest::Menu(_));
    let first = read();
    within(async {
        while fixture.session.core.live().menus.is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let second = read();
    assert_eq!(within(first).await.unwrap(), Err(MenuError::Cancelled));
    host.say(ControlResponse::Menu { source: source.clone(), items: vec![], failure: None });
    assert_eq!(within(second).await.unwrap(), Ok(vec![]));
    let third = read();
    for _ in 0..3 {
        fixture.asked(fetches).await;
    }
    fixture.session.disconnect();
    assert_eq!(within(third).await.unwrap(), Err(MenuError::Disconnected));
}

/// The apps poll from threads of their own, unlike the other tests here, which are on tokio's.
#[test]
fn a_menu_is_read_and_a_session_left_from_a_thread_of_the_apps() {
    let fixture = Fixture::new(true, false, false);
    let session = &fixture.session;
    session.disconnect();
    let mut context = Context::from_waker(Waker::noop());
    let menu = pin!(session.load_menu(MenuSource::Dock { path: "/Mail".into() })).poll(&mut context);
    assert_eq!(menu, Poll::Ready(Err(MenuError::Disconnected)));
    assert!(pin!(session.leave()).poll(&mut context).is_pending());
}

#[tokio::test]
async fn the_keyboard_follows_only_the_persons_own_click() {
    let (fixture, host) = Fixture::live().await;
    let frame = CgRect(WireRect { x: 0.5, y: 0.5, width: 0.2, height: 0.1 });
    let focus = || ControlResponse::TextInput { state: Some(TextInputState { frame, caret: None }), focused: true };
    let keyboard = |change| match change {
        SessionChange::TextInput { keyboard, .. } => Some(keyboard),
        _ => None,
    };
    let click = |x| {
        fixture.session.input(InputEvent::Pointer { x, y: 0.55, buttons: LEFT_BUTTON });
        fixture.session.input(InputEvent::Pointer { x, y: 0.55, buttons: 0 });
    };
    // Follows the message that gives this device control.
    fixture.change(|change| matches!(change, SessionChange::Operating { .. }).then_some(())).await;
    host.say(focus());
    assert_eq!(fixture.change(keyboard).await, None, "the host moved the focus");
    click(0.2);
    host.say(focus());
    assert_eq!(fixture.change(keyboard).await, None, "the click was elsewhere");
    click(0.49);
    host.say(focus());
    assert_eq!(fixture.change(keyboard).await, Some(true));
    host.say(ControlResponse::TextInput { state: None, focused: false });
    assert_eq!(fixture.change(keyboard).await, Some(false));
}

#[tokio::test]
async fn an_apps_window_covers_the_stream_until_it_is_there() {
    let (mut fixture, host) = Fixture::live().await;
    host.say(ControlResponse::Launcher(LauncherContents { windows: vec![], dock: vec![], apps: vec![], notice: None }));
    fixture.change(|change| matches!(change, SessionChange::Windows { windows: Some(_) }).then_some(())).await;
    fixture.session.open_app("/Mail".into(), "Mail".into());
    let state = |wanted: fn(&AppsState) -> bool| {
        move |change| matches!(&change, SessionChange::Apps { state } if wanted(state)).then_some(())
    };
    fixture.change(state(|state| state.launching.as_deref() == Some("Mail") && !state.is_empty)).await;
    fixture.asked(|request| matches!(request, ControlRequest::Stage(StageRequest::OpenApp { .. }))).await;
    host.say(ControlResponse::StageWindow(StageWindow::Shown {}));
    fixture.change(state(|state| state.launching.is_none() && state.shows_window)).await;
}

#[test]
fn an_icons_file_is_named_for_its_app() {
    let name = icon_name("/Applications/访达 2.app");
    assert_eq!(name, "%2FApplications%2F%E8%AE%BF%E8%BE%BE%202%2Eapp");
    assert_eq!(icon_path(&name).as_deref(), Some("/Applications/访达 2.app"));
    assert_eq!((icon_path("%2"), icon_path("%ZZ")), (None, None));
}

#[tokio::test]
async fn files_go_once_the_session_is_ready() {
    let (fixture, _host) = Fixture::live().await;
    let file = OutgoingFile { path: "/nowhere".into(), name: "gone.txt".into(), is_copy: false };
    fixture.session.send_files(vec![file]);
    let failed = |change| {
        matches!(change, SessionChange::Files { files } if files.iter().any(|file| file.stage == FileStage::Failed)).then_some(())
    };
    fixture.change(failed).await;
    let cleared = |change| matches!(change, SessionChange::Files { files } if files.is_empty()).then_some(());
    fixture.change(cleared).await;
}
