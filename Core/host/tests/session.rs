//! A device's connection to a host, from being let in to its session's start.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;

use pinnace_core::identity::Identity;
use pinnace_core::tls::{self, AcceptedKeys};
use pinnace_core::transport::{Connection, Paths};
use pinnace_core::wire::{Channel, Frame, UpdateStage};
use pinnace_host_common::agents::{AgentEventSink, DefaultAgentPlatform};
use pinnace_host_common::{Approved, Common, Host, Link, Reply, Session, Start, Trust, Vault, listen, serve};
use pinnace_protocol::codec::{
    AgentEvent, AudioCodec, ControlRequest, ControlResponse, Controller, DeviceKind, DisplayMode, DisplayRequest,
    DisplaySize, Failure, HostInfo, HostPlatform, HostUser, InputEvent, Integer, ReceiverReport, SessionOptions,
    SessionRole, StreamOptions, UnlockMethod, VideoCodec, decode_response,
};
use pinnace_protocol::trust::LoginPassword;
use tokio::sync::mpsc;

/// Keeps one device approved.
struct Approving(String);

impl Vault for Approving {
    fn read(&self, _: &str) -> Option<Vec<u8>> {
        let device = Approved {
            key: self.0.clone(),
            name: "Phone".into(),
            kind: DeviceKind::Iphone,
            added_at: 0,
            custom_name: None,
            services: vec![],
        };
        serde_json::to_vec(&[device]).ok()
    }
    fn write(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
        Ok(())
    }
}

struct NoPassword;

#[async_trait::async_trait]
impl LoginPassword for NoPassword {
    async fn is_right(&self, _: String) -> bool {
        false
    }
}

/// A host whose agents have news at the worst moments: as it lets a device in, and as it makes the device's session.
struct Busy(Common);

impl Busy {
    fn news(&self) {
        self.0.connections.send(ControlResponse::Agent(AgentEvent::Threads { threads: vec![] }));
    }
}

struct Quiet;

impl Session for Quiet {
    type Event = ();
    fn started(&mut self) {}
    fn operate(&mut self, _: bool) {}
    fn request(&mut self, _: ControlRequest) {}
    fn input(&mut self, _: InputEvent) {}
    fn report(&mut self, _: ReceiverReport) {}
    fn event(&mut self, (): ()) {}
    fn end(self, _: bool) {}
}

impl Host for Busy {
    type Session = Quiet;

    fn common(&self) -> &Common {
        &self.0
    }
    async fn describe(&self, _: &str) -> HostInfo {
        self.news();
        HostInfo {
            computer_name: "Test host".into(),
            platform: HostPlatform::Linux,
            version: "1".into(),
            features: vec![],
            agent_providers: vec![],
            controller: None,
            locked: None,
            update: None,
            portholes: vec![],
        }
    }
    async fn user(&self) -> HostUser {
        HostUser {
            name: "tester".into(),
            picture: None,
            computer_name: "Test host".into(),
            method: UnlockMethod::Password,
            passwordless: false,
        }
    }
    async fn locked(&self) -> Option<HostUser> {
        None
    }
    async fn preview(&self) -> Vec<u8> {
        vec![]
    }
    async fn launcher(&self, _: Vec<String>, _: Reply) {}
    async fn begin(self: Arc<Self>, _: Link<()>, options: SessionOptions, _: SessionRole) -> Result<(Quiet, Start), Failure> {
        self.news();
        let start = Start {
            display: options.display.size,
            video_codec: VideoCodec::Hevc,
            audio_codec: AudioCodec::Opus,
            fixed_display: false,
            controller: Controller::You {},
        };
        Ok((Quiet, start))
    }
    async fn update(&self, _: String, _: mpsc::UnboundedSender<UpdateStage>) {}
}

async fn next(connection: &mut Connection) -> ControlResponse {
    loop {
        let frame = connection.recv().await.expect("the host keeps the connection");
        if frame.channel == Channel::Control {
            return decode_response(frame.payload.into()).expect("readable");
        }
    }
}

#[tokio::test]
async fn news_of_agents_never_gets_into_the_start_of_a_session() {
    let (host, device) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let trust = Trust::load(Arc::new(Approving(device.key().to_owned())), Arc::new(NoPassword));
    let listener = listen(&host, 0).await.unwrap();
    let port = listener.local_addr().port();
    let common = Common::new(host.key().to_owned(), trust, Arc::new(DefaultAgentPlatform));
    tokio::spawn(serve(Arc::new(Busy(common)), listener));

    let ways = Paths::new(tls::client_config(&device, AcceptedKeys::only([host.key().to_owned()])).unwrap()).unwrap();
    ways.add_address(SocketAddr::from((Ipv4Addr::LOCALHOST, port)), "127.0.0.1".into()).await.unwrap();
    let mut connection = ways.connect().await.unwrap();

    assert!(matches!(next(&mut connection).await, ControlResponse::Hello { .. }));
    assert!(matches!(next(&mut connection).await, ControlResponse::Agent(_)));
    let options = SessionOptions {
        display: DisplayRequest {
            size: DisplaySize { width: Integer(390), height: Integer(844) },
            mode: DisplayMode::Windowed,
            scale: 3.0,
        },
        stream: StreamOptions {
            max_bitrate: Integer(6_000_000),
            max_fps: None,
            frame_spread: Integer(1),
            fits_content: false,
            audio: true,
            porthole: None,
        },
        full_chroma: false,
        hdr: false,
        video_codecs: vec![VideoCodec::Hevc],
        audio_codecs: vec![AudioCodec::Opus],
        captures: vec![],
    };
    let begin = ControlRequest::BeginSession { options, role: SessionRole::Control };
    connection.send(Frame::new(Channel::Control, begin.encode()).unwrap()).await.unwrap();
    assert!(matches!(next(&mut connection).await, ControlResponse::SessionReady { .. }));
    assert!(matches!(next(&mut connection).await, ControlResponse::Controller { .. }));
    assert!(matches!(next(&mut connection).await, ControlResponse::ScreenLock { .. }));
    assert!(matches!(next(&mut connection).await, ControlResponse::Agent(_)));
}
