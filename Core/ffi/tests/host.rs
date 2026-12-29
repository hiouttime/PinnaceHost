//! A host written on the bindings, end to end as a device sees it: pairing by the code the host shows, a session, who may
//! operate the host, and what ends a connection.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use pinnace_core::cloudflare::{Ice, SignalBody, SignalMapping};
use pinnace_core::wire::{Channel, UpdateStage};
use pinnace_ffi::agents::{AgentError, AgentPlatform};
use pinnace_ffi::cloudflare::{decode_signal, encode_signal};
use pinnace_ffi::client::agents::{AgentConnections, AgentChange, AgentDevice, AgentDevices, AgentDial, AgentLink};
use pinnace_ffi::client::paths::{HostPaths, PathSources};
use pinnace_ffi::client::relay::{RelayClient, RelayListener};
use pinnace_ffi::client::{ClientError, PathChoice};
use pinnace_ffi::host::{
    HostBridge, HostPlatform, HostReply, HostServers, HostSession, HostTrust, HostVault, RelayHost, SessionError, SessionLink, BegunSession,
    SessionViewers, UpdateReport,
};
use pinnace_ffi::trust::LoginPassword;
use pinnace_ffi::{Connection, Frame, Identity, Listener, PathGroup, SavedAddress};
use pinnace_protocol::codec::{
    AdmissionRequest, AdmissionResponse, AudioCodec, AuthenticationFailure, Blob, ClientCodeExchange, ClientInfo, CodeEnd,
    ControlRequest, ControlResponse, Controller, DeviceKind, DisplayMode, DisplayRequest, DisplaySize, FileMessage,
    HostInfo, HostPlatform as Platform, HostUser, InputEvent, Integer, LauncherContents, PairingAdvert, ReceiverReport,
    SessionOptions, SessionRole, StageRequest, StreamOptions, TunnelMessage, VideoCodec, decode_blob, decode_response,
    decode_video_header,
};

const PASSWORD: &str = "correct horse battery staple";

struct Nowhere;

impl HostVault for Nowhere {
    fn read(&self, _: String) -> Option<Vec<u8>> {
        None
    }
    fn write(&self, _: String, _: Vec<u8>) -> bool {
        true
    }
}

struct Login;

#[async_trait::async_trait]
impl LoginPassword for Login {
    async fn is_right(&self, password: String) -> bool {
        password == PASSWORD
    }
}

struct Agents;

#[async_trait::async_trait]
impl AgentPlatform for Agents {
    fn app_path(&self, _: String) -> Option<String> {
        None
    }
    fn app_running(&self, _: String) -> bool {
        false
    }
    async fn release_desktop_thread(&self, _: String, _: String, _: String) -> Result<(), AgentError> {
        Ok(())
    }
    async fn restore_desktop_thread(&self, _: String, _: String, _: String) -> Result<(), AgentError> {
        Ok(())
    }
    async fn open_url(&self, _: String) -> Result<(), AgentError> {
        Ok(())
    }
    fn set_keep_awake(&self, _: bool) {}
}

type Seen = Arc<Mutex<Vec<String>>>;

struct Desk {
    viewers: Arc<SessionViewers>,
    seen: Seen,
}

struct Running {
    link: Arc<SessionLink>,
    viewers: Arc<SessionViewers>,
    seen: Seen,
}

fn user() -> HostUser {
    HostUser { name: "tester".into(), picture: None, computer_name: "Test host".into(), pattern: false }
}

#[async_trait::async_trait]
impl HostPlatform for Desk {
    async fn describe(&self, key: String) -> HostInfo {
        HostInfo {
            computer_name: "Test host".into(),
            platform: Platform::Linux,
            version: "1".into(),
            features: vec![],
            agent_providers: vec!["codex".into()],
            controller: self.viewers.operating_name(key),
            locked: None,
            update: None,
            portholes: vec![],
            servers: vec![],
        }
    }
    async fn is_on_account(&self, _: String) -> bool {
        false
    }
    async fn user(&self) -> HostUser {
        user()
    }
    async fn locked(&self) -> Option<HostUser> {
        None
    }
    async fn preview(&self) -> Vec<u8> {
        vec![0xff, 0xd8]
    }
    async fn launcher(&self, _: Vec<String>, reply: Arc<HostReply>) {
        reply.control(ControlResponse::Launcher(LauncherContents { windows: vec![], dock: vec![], apps: vec![], notice: None }));
    }
    async fn icons(&self, _: Vec<String>, _: Arc<HostReply>) {}
    async fn begin(&self, link: Arc<SessionLink>, options: SessionOptions, role: SessionRole) -> Result<BegunSession, SessionError> {
        let controller = self.viewers.join(link.clone(), role == SessionRole::Control);
        // Told before the session's start went out, so it waits for that.
        link.blob(Blob::Cursor { png: vec![1] });
        let session = Running { link, viewers: self.viewers.clone(), seen: self.seen.clone() };
        Ok(BegunSession {
            session: Arc::new(session),
            display: options.display.size,
            video_codec: VideoCodec::Hevc,
            audio_codec: AudioCodec::Opus,
            controller,
        })
    }
    async fn update(&self, _: String, report: Arc<UpdateReport>) {
        report.send(UpdateStage::UpToDate);
    }
    fn bridge(&self, _: Arc<HostBridge>, _: PairingAdvert) {}
    fn tunnel(&self, _: u64, _: TunnelMessage) {}
    fn unbridge(&self, _: u64) {}
}

impl HostSession for Running {
    fn started(&self) {
        assert!(self.link.send_video(true, vec![0, 0, 0, 1, 9]));
    }
    fn operate(&self, operating: bool) {
        self.seen.lock().unwrap().push(format!("{} operates: {operating}", self.link.name()));
    }
    fn request(&self, request: ControlRequest) {
        match request {
            ControlRequest::TakeControl {} => self.viewers.take_control(self.link.id()),
            ControlRequest::Text(text) => self.seen.lock().unwrap().push(format!("{} typed {text}", self.link.name())),
            _ => {}
        }
    }
    fn input(&self, _: InputEvent) {
        self.seen.lock().unwrap().push(format!("{} input", self.link.name()));
    }
    fn report(&self, _: ReceiverReport) {}
    fn microphone(&self, _: Vec<u8>, _: u32) {}
    fn camera(&self, _: Vec<u8>) {}
    fn file(&self, _: FileMessage) {}
    fn end(&self, left: bool) {
        self.viewers.leave(self.link.id());
        self.seen.lock().unwrap().push(format!("{} left: {left}", self.link.name()));
    }
}

struct Fixture {
    listener: Arc<Listener>,
    trust: Arc<HostTrust>,
    key: String,
    seen: Seen,
}

async fn host() -> Fixture {
    let identity = Identity::generate().unwrap();
    let trust = HostTrust::load(Arc::new(Nowhere), Arc::new(Login));
    let seen = Seen::default();
    let desk = Desk { viewers: SessionViewers::new(), seen: seen.clone() };
    let servers = HostServers::load(Arc::new(Nowhere));
    let host = RelayHost::new(identity.clone(), trust.clone(), servers, Arc::new(Agents), Arc::new(desk));
    let listener = Listener::bind(identity.clone(), 0).await.unwrap();
    tokio::spawn({
        let listener = listener.clone();
        async move { listener.serve(host).await }
    });
    Fixture { listener, trust, key: identity.key(), seen }
}

struct Device {
    name: &'static str,
    identity: Arc<Identity>,
    connection: Arc<Connection>,
    _ways: Arc<PathGroup>,
}

impl Device {
    async fn connect(host: &Fixture, name: &'static str, identity: Arc<Identity>) -> Self {
        let ways = PathGroup::new(identity.clone(), Some(vec![host.key.clone()])).unwrap();
        ways.add_address("127.0.0.1".into(), host.listener.port()).await.unwrap();
        Device { name, identity, connection: ways.connect().await.unwrap(), _ways: ways }
    }

    async fn paired(host: &Fixture, name: &'static str) -> Self {
        host.trust.open_pairing_window();
        let device = Device::connect(host, name, Identity::generate().unwrap()).await;
        assert!(matches!(device.admission().await, AdmissionResponse::PairingRequired {}));
        device.ask(AdmissionRequest::RequestCode { client: device.info() }).await;
        assert!(matches!(device.admission().await, AdmissionResponse::EnterCode {}));
        let code = host.trust.window().expect("the window is open").code;
        let (exchange, message) = ClientCodeExchange::start(&code, &device.identity.key(), &host.key);
        device.ask(AdmissionRequest::CodeExchange { message }).await;
        let AdmissionResponse::CodeExchange { message } = device.admission().await else { panic!("the host answers") };
        let key = exchange.finish(&message).unwrap();
        device.ask(AdmissionRequest::CodeConfirm { confirmation: key.confirmation(CodeEnd::Client) }).await;
        let AdmissionResponse::CodeConfirm { confirmation } = device.admission().await else { panic!("the code passes") };
        assert!(key.confirms(CodeEnd::Host, &confirmation));
        assert!(matches!(device.admission().await, AdmissionResponse::PasswordRequired { .. }));
        for (password, right) in [("wrong", false), (PASSWORD, true)] {
            device.ask(AdmissionRequest::Authenticate { password: password.into(), client: device.info() }).await;
            match device.control().await {
                ControlResponse::Hello { .. } => assert!(right),
                ControlResponse::Admission(AdmissionResponse::PasswordRejected {}) => assert!(!right),
                other => panic!("{other:?}"),
            }
        }
        device
    }

    fn info(&self) -> ClientInfo {
        ClientInfo { name: self.name.into(), kind: DeviceKind::Iphone }
    }

    async fn ask(&self, request: AdmissionRequest) {
        self.send(ControlRequest::Admission(request)).await;
    }

    async fn send(&self, request: ControlRequest) {
        let frame = Frame { channel: Channel::Control, payload: request.encode(), took_us: 0, lost: 0 };
        self.connection.send(frame).await.unwrap();
    }

    async fn next(&self) -> Option<Frame> {
        loop {
            let frame = tokio::time::timeout(Duration::from_secs(10), self.connection.recv()).await.expect("in time").ok()?;
            if !matches!(frame.channel, Channel::Bottle | Channel::Pong) {
                return Some(frame);
            }
        }
    }

    async fn control(&self) -> ControlResponse {
        let frame = self.next().await.expect("the connection holds");
        assert_eq!(frame.channel, Channel::Control);
        decode_response(frame.payload).unwrap()
    }

    async fn admission(&self) -> AdmissionResponse {
        match self.control().await {
            ControlResponse::Admission(response) => response,
            other => panic!("{other:?}"),
        }
    }

    /// Begins a session, reading its start in the order every host sends it.
    async fn begin(&self, role: SessionRole) -> Controller {
        let display = DisplayRequest {
            size: DisplaySize { width: Integer(390), height: Integer(844) },
            mode: DisplayMode::Windowed,
            scale: 3.0,
        };
        let stream = StreamOptions {
            max_bitrate: Integer(6_000_000),
            max_fps: None,
            frame_spread: Integer(1),
            fits_content: false,
            audio: true,
            porthole: None,
        };
        let options = SessionOptions {
            display,
            stream,
            full_chroma: false,
            hdr: false,
            video_codecs: vec![VideoCodec::Hevc],
            audio_codecs: vec![AudioCodec::Opus],
            captures: vec![],
        };
        self.send(ControlRequest::BeginSession { options, role }).await;
        assert!(matches!(self.control().await, ControlResponse::SessionReady { .. }));
        let ControlResponse::Controller { controller, .. } = self.control().await else { panic!("who operates") };
        assert!(matches!(self.control().await, ControlResponse::ScreenLock { user: None }));
        // The cursor told early and the first picture, on streams of their own.
        for _ in 0..2 {
            let frame = self.next().await.unwrap();
            match frame.channel {
                Channel::Blob => assert_eq!(decode_blob(frame.payload), Some(Blob::Cursor { png: vec![1] })),
                Channel::Video => {
                    let header = decode_video_header(frame.payload[..13].to_vec()).unwrap();
                    assert_eq!((header.keyframe, header.sequence), (true, 0));
                }
                other => panic!("{other:?}"),
            }
        }
        controller
    }
}

async fn until(seen: &Seen, wanted: &str) {
    for _ in 0..200 {
        if seen.lock().unwrap().iter().any(|line| line == wanted) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("{wanted:?} never happened: {:?}", seen.lock().unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn devices_pair_and_one_operates_while_the_other_watches() {
    let host = host().await;
    let phone = Device::paired(&host, "Phone").await;
    let tablet = Device::paired(&host, "Tablet").await;
    assert_eq!(host.trust.approved().len(), 2);
    assert!(host.trust.window().is_none(), "one device per window");

    assert_eq!(phone.begin(SessionRole::Control).await, Controller::You {});
    assert_eq!(tablet.begin(SessionRole::Observe).await, Controller::Other { name: "Phone".into() });
    until(&host.seen, "Phone operates: true").await;

    // A watching device's typing goes nowhere until it takes control.
    tablet.send(ControlRequest::Text("ignored".into())).await;
    tablet.send(ControlRequest::TakeControl {}).await;
    assert!(matches!(tablet.control().await, ControlResponse::Controller { controller: Controller::You {}, .. }));
    let ControlResponse::Controller { controller, .. } = phone.control().await else { panic!("the phone hears") };
    assert_eq!(controller, Controller::Other { name: "Tablet".into() });
    until(&host.seen, "Tablet operates: true").await;
    tablet.send(ControlRequest::Text("hello".into())).await;
    until(&host.seen, "Tablet typed hello").await;
    assert!(!host.seen.lock().unwrap().iter().any(|line| line.contains("ignored")));

    tablet.send(ControlRequest::Leave {}).await;
    until(&host.seen, "Tablet left: true").await;
    assert!(matches!(phone.control().await, ControlResponse::Controller { controller: Controller::Nobody {}, .. }));
    phone.connection.close();
    until(&host.seen, "Phone left: false").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_admitted_device_asks_without_a_session() {
    let host = host().await;
    let phone = Device::paired(&host, "Phone").await;
    let again = Device::connect(&host, "Phone", phone.identity.clone()).await;
    assert!(matches!(again.control().await, ControlResponse::Hello { .. }), "known, it is let in at once");
    again.send(ControlRequest::FetchPreview {}).await;
    let preview = again.next().await.unwrap();
    assert_eq!(decode_blob(preview.payload), Some(Blob::Preview { jpeg: vec![0xff, 0xd8] }));
}

/// The connection carries an offer and its answer as a mailbox does.
#[tokio::test(flavor = "multi_thread")]
async fn an_offer_is_answered_by_the_connection_itself() {
    let host = host().await;
    let phone = Device::paired(&host, "Phone").await;
    let offer = Ice {
        attempt: "a".repeat(32),
        ufrag: "ufrag".into(),
        pwd: "a password of its own".into(),
        candidates: vec!["candidate:1 1 udp 1694498815 203.0.113.9 50000 typ srflx raddr 0.0.0.0 rport 0".into()],
        nat: SignalMapping::Independent,
    };
    phone.send(ControlRequest::Signal(encode_signal(SignalBody::Offer(offer.clone())))).await;
    let ControlResponse::Signal(signal) = phone.control().await else { panic!("the host answers") };
    let Some(SignalBody::Answer(answer)) = decode_signal(signal) else { panic!("an answer") };
    assert_eq!(answer.attempt, offer.attempt);
    phone.send(ControlRequest::Signal("an offer in name only".into())).await;
    assert!(phone.next().await.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn strangers_and_protocol_errors_end_the_connection() {
    let host = host().await;
    let stranger = Device::connect(&host, "Stranger", Identity::generate().unwrap()).await;
    assert!(matches!(
        stranger.admission().await,
        AdmissionResponse::Failed { reason: AuthenticationFailure::PairingClosed }
    ));

    // Neither input nor the launcher has a screen to act on before a session.
    let phone = Device::paired(&host, "Phone").await;
    phone.send(ControlRequest::Stage(StageRequest::Launcher { cached_icons: vec![] })).await;
    assert!(phone.next().await.is_none());
    let phone = Device::connect(&host, "Phone", phone.identity.clone()).await;
    assert!(matches!(phone.control().await, ControlResponse::Hello { .. }));
    let input = InputEvent::Key { keysym: 0x61, down: true }.encode();
    phone.connection.send(Frame { channel: Channel::Input, payload: input, took_us: 0, lost: 0 }).await.unwrap();
    assert!(phone.next().await.is_none());
}

/// The app's saved devices: one host, reached with `identity`.
struct Saved {
    identity: Arc<Identity>,
    host: String,
    port: u16,
    seen: Seen,
}

#[async_trait::async_trait]
impl AgentDevices for Saved {
    async fn dial(&self, _: String) -> Option<AgentDial> {
        let sources = PathSources {
            addresses: vec![SavedAddress { host: "127.0.0.1".into(), port: self.port }],
            tailscale: None,
            mailboxes: vec![],
            servers: vec![],
            choice: PathChoice::Automatic,
        };
        let paths = HostPaths::new(self.identity.clone(), Some(self.host.clone()), sources).unwrap();
        let relay = RelayClient::new(paths, false, Arc::new(Quiet));
        Some(AgentDial { relay, known_keys: vec![self.host.clone()], password: None })
    }
    async fn admitted(&self, device: String, host: HostInfo, key: String) {
        assert_eq!(key, self.host);
        self.seen.lock().unwrap().push(format!("{device} is {}", host.computer_name));
    }
    async fn forget_password(&self, _: String, _: String) {}
}

struct Quiet;

impl RelayListener for Quiet {
    fn codecs(&self, _: VideoCodec, _: AudioCodec) {}
    fn hdr(&self, _: bool) {}
    fn video(&self, _: Vec<u8>) {}
    fn audio(&self, _: Vec<u8>, _: u32) {}
    fn tunnel(&self, _: TunnelMessage) {}
    fn ended(&self, _: ClientError) {}
}

fn center(host: &Fixture, identity: Arc<Identity>) -> Arc<AgentConnections> {
    let saved = Saved { identity, host: host.key.clone(), port: host.listener.port(), seen: host.seen.clone() };
    let center = AgentConnections::new(ClientInfo { name: "Phone".into(), kind: DeviceKind::Iphone }, Arc::new(saved));
    center.sync(vec![AgentDevice { id: "desk".into(), providers: None }], false);
    center
}

async fn change(center: &AgentConnections) -> AgentChange {
    tokio::time::timeout(Duration::from_secs(10), center.next_change()).await.expect("in time").unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn conversations_come_over_a_connection_of_their_own() {
    let host = host().await;
    let phone = Device::paired(&host, "Phone").await;
    let center = center(&host, phone.identity.clone());
    assert!(matches!(change(&center).await, AgentChange::Link { link: Some(AgentLink::Connecting), .. }));
    assert!(matches!(change(&center).await, AgentChange::Link { link: Some(AgentLink::Connected { locked: false }), .. }));
    until(&host.seen, "desk is Test host").await;
    assert!(center.route("desk".into()).is_some());

    center.sync(vec![], false);
    while !matches!(change(&center).await, AgentChange::Forgotten { .. }) {}
    assert!(center.route("desk".into()).is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn conversations_need_a_pairing_made_before() {
    let host = host().await;
    host.trust.open_pairing_window();
    let center = center(&host, Identity::generate().unwrap());
    assert!(matches!(change(&center).await, AgentChange::Link { link: Some(AgentLink::Connecting), .. }));
    assert!(matches!(change(&center).await, AgentChange::Link { link: Some(AgentLink::NotPaired), .. }));
}
