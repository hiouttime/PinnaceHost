//! The host end to end, as a phone sees it: over loopback, through the core's own client, with real TLS and the real
//! screen. It pairs with the code the PC shows, is turned away once by a wrong password, gets in, and receives video.
//! Then it comes back as an approved device, and a stranger is turned away.
//!
//! It never sends input, so it doesn't touch the PC's mouse or keyboard, and its password check is a stand-in, so it
//! never touches the Windows account. `PINNACE_E2E_DUMP` names a file to write the video to as Annex B H.264.

use std::sync::Arc;
use std::time::{Duration, Instant};

use pinnace_core::wire::Channel;
use pinnace_protocol::codec::{
    AdmissionRequest, AdmissionResponse, AudioCodec, AuthenticationFailure, Blob, ClientCodeExchange, ClientInfo,
    CodeEnd, ControlRequest, ControlResponse, Controller, DeviceKind, DisplayMode, DisplayRequest, DisplaySize,
    HostPlatform, Integer, SessionOptions, SessionRole, StageWindow, StreamOptions, VideoCodec, decode_blob,
    decode_response, decode_video_header,
};
use pinnace_ffi::{Connection, Frame, Identity, PathGroup};
use pinnace_host_common::{Servers, Trust, Vault};

use crate::host::Pc;
use crate::system::PasswordCheck;

const PASSWORD: &str = "correct horse battery staple";

/// Keeps nothing, so a test run pairs nothing for good.
struct Nowhere;

impl Vault for Nowhere {
    fn read(&self, _: &str) -> Option<Vec<u8>> {
        None
    }

    fn write(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
        Ok(())
    }
}

/// A connection as a phone makes one, over a group of ways to the host that holds just this address.
struct Connected {
    connection: Arc<Connection>,
    _ways: Arc<PathGroup>,
}

impl std::ops::Deref for Connected {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        &self.connection
    }
}

async fn connect(identity: Arc<Identity>, host: String, port: u16, host_key: Option<String>) -> Connected {
    let ways = PathGroup::new(identity, host_key.map(|key| vec![key])).unwrap();
    ways.add_address(host, port).await.unwrap();
    Connected { connection: ways.connect().await.unwrap(), _ways: ways }
}

fn client() -> ClientInfo {
    ClientInfo { name: "Test iPhone".into(), kind: DeviceKind::Iphone }
}

async fn send(connection: &Connection, request: ControlRequest) {
    let frame = Frame { channel: Channel::Control, payload: request.encode(), took_us: 0, lost: 0 };
    connection.send(frame).await.expect("the host takes the request");
}

/// The next frame that matters, past bottles and pongs.
async fn next(connection: &Connection) -> Frame {
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(15), connection.recv())
            .await
            .expect("the host answers in time")
            .expect("the connection holds");
        if !matches!(frame.channel, Channel::Bottle | Channel::Pong) {
            return frame;
        }
    }
}

/// The first control message `wanted` takes, past video and the rest.
async fn until(connection: &Connection, wanted: impl Fn(&ControlResponse) -> bool) -> ControlResponse {
    loop {
        let frame = next(connection).await;
        if frame.channel == Channel::Control {
            let response = decode_response(frame.payload).expect("a message the spec has");
            if wanted(&response) {
                return response;
            }
        }
    }
}

async fn reply(connection: &Connection) -> ControlResponse {
    let frame = next(connection).await;
    assert_eq!(frame.channel, Channel::Control, "a control message, not {:?}", frame.channel);
    decode_response(frame.payload).expect("a message the spec has")
}

async fn start_host() -> (Arc<Pc>, Arc<Trust>, String, u16) {
    let identity = pinnace_core::identity::Identity::generate().unwrap();
    let key = identity.key().to_owned();
    let trust = Trust::load(Arc::new(Nowhere), Arc::new(PasswordCheck(|password| password == PASSWORD)));
    let servers = Servers::load(Arc::new(Nowhere));
    let host = Pc::new(key.clone(), Arc::clone(&trust), servers, "Test PC".into(), "tester".into());
    let listener = pinnace_host_common::listen(&identity, 0).await.unwrap();
    let port = listener.local_addr().port();
    tokio::spawn(pinnace_host_common::serve(Arc::clone(&host), listener));
    (host, trust, key, port)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_phone_pairs_gets_in_and_sees_the_screen() {
    let (_host, trust, host_key, port) = start_host().await;
    let phone = Identity::generate().unwrap();
    let phone_key = phone.key();

    // A stranger, with the pairing window closed, is turned away before anything is asked.
    let stranger = connect(Identity::generate().unwrap(), "127.0.0.1".into(), port, None).await;
    assert!(matches!(
        reply(&stranger).await,
        ControlResponse::Admission(AdmissionResponse::Failed { reason: AuthenticationFailure::PairingClosed })
    ));

    // Pairing: the code the PC shows, checked without sending it.
    trust.open_pairing_window();
    let connection = connect(Arc::clone(&phone), "127.0.0.1".into(), port, Some(host_key.clone())).await;
    assert!(matches!(reply(&connection).await, ControlResponse::Admission(AdmissionResponse::PairingRequired {})));
    send(&connection, ControlRequest::Admission(AdmissionRequest::RequestCode { client: client() })).await;
    assert!(matches!(reply(&connection).await, ControlResponse::Admission(AdmissionResponse::EnterCode {})));
    let code = trust.window().expect("the window is open").code;
    let (exchange, message) = ClientCodeExchange::start(&code, &phone_key, &host_key);
    send(&connection, ControlRequest::Admission(AdmissionRequest::CodeExchange { message })).await;
    let ControlResponse::Admission(AdmissionResponse::CodeExchange { message }) = reply(&connection).await else {
        panic!("the host answers")
    };
    let key = exchange.finish(&message).expect("the host's message is well formed");
    send(
        &connection,
        ControlRequest::Admission(AdmissionRequest::CodeConfirm { confirmation: key.confirmation(CodeEnd::Client) }),
    )
    .await;
    let ControlResponse::Admission(AdmissionResponse::CodeConfirm { confirmation }) = reply(&connection).await else {
        panic!("the code passes")
    };
    assert!(key.confirms(CodeEnd::Host, &confirmation), "the host proves it holds the same code");
    let ControlResponse::Admission(AdmissionResponse::PasswordRequired { user }) = reply(&connection).await else {
        panic!("the password is asked")
    };
    assert_eq!(user.computer_name, "Test PC");

    // A wrong password is turned back, and the right one lets the phone in.
    send(
        &connection,
        ControlRequest::Admission(AdmissionRequest::Authenticate { password: "wrong".into(), client: client() }),
    )
    .await;
    assert!(matches!(reply(&connection).await, ControlResponse::Admission(AdmissionResponse::PasswordRejected {})));
    send(
        &connection,
        ControlRequest::Admission(AdmissionRequest::Authenticate { password: PASSWORD.into(), client: client() }),
    )
    .await;
    let ControlResponse::Hello { host } = reply(&connection).await else { panic!("the phone is let in") };
    assert_eq!(host.platform, HostPlatform::Windows);
    assert!(host.features.contains(&pinnace_protocol::codec::HostFeature::Launcher));
    assert!(trust.window().is_none(), "one phone per window");

    // The preview, a JPEG of the screen.
    send(&connection, ControlRequest::FetchPreview {}).await;
    let frame = next(&connection).await;
    assert_eq!(frame.channel, Channel::Blob);
    let Some(Blob::Preview { jpeg }) = decode_blob(frame.payload) else { panic!("a preview") };
    assert!(jpeg.starts_with(&[0xFF, 0xD8]), "a JPEG");

    // The session: its handshake in order, then video.
    let options = SessionOptions {
        display: DisplayRequest {
            size: DisplaySize { width: Integer(1180), height: Integer(820) },
            mode: DisplayMode::Windowed,
            scale: 2.0,
        },
        stream: StreamOptions {
            max_bitrate: Integer(6_000_000),
            max_fps: None,
            frame_spread: Integer(1),
            fits_content: false,
            audio: false,
            porthole: None,
        },
        full_chroma: false,
        hdr: false,
        video_codecs: vec![VideoCodec::Hevc, VideoCodec::H264],
        audio_codecs: vec![AudioCodec::AacEld, AudioCodec::Opus],
        captures: vec![],
    };
    send(&connection, ControlRequest::BeginSession { options: options.clone(), role: SessionRole::Control }).await;
    let ControlResponse::SessionReady { display, video_codec, audio_codec, .. } = reply(&connection).await else {
        panic!("the session is ready")
    };
    // HEVC where the GPU encodes it, else H.264.
    assert_eq!(audio_codec, AudioCodec::Opus);
    assert!(display.width.0 > 0 && display.height.0 > 0);
    assert!(matches!(
        reply(&connection).await,
        ControlResponse::Controller { controller: Controller::You {}, shows_window: false }
    ));
    assert!(matches!(reply(&connection).await, ControlResponse::ScreenLock { user: None }));

    let mut annex_b = Vec::new();
    let mut pictures = 0;
    let mut expected_sequence = 0u32;
    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline && pictures < 20 {
        let Ok(frame) = tokio::time::timeout(Duration::from_millis(500), next(&connection)).await else {
            // A still screen sends nothing; ask for the picture again, as a phone that lost it would.
            send(&connection, ControlRequest::RequestKeyframe {}).await;
            continue;
        };
        match frame.channel {
            Channel::Control => {
                // The quality, and what the desktop tells: the front app's menu bar, where text focus is.
                let told = decode_response(frame.payload).expect("a message the spec has");
                assert!(
                    matches!(
                        told,
                        ControlResponse::Quality(_)
                            | ControlResponse::StageWindow(StageWindow::CloseButton { .. })
                            | ControlResponse::MenuBar(_)
                            | ControlResponse::TextInput { .. }
                    ),
                    "only quality and the desktop come now, not {told:?}"
                );
            }
            Channel::Video => {
                let header = decode_video_header(frame.payload[..13].to_vec()).expect("a video header");
                // On QUIC a keyframe that finishes first is handed on at once and the pictures before it dropped
                // (section 9), so the count may skip ahead, never back.
                assert!(header.sequence >= expected_sequence, "pictures come in order: {} after {expected_sequence}", header.sequence);
                expected_sequence = header.sequence + 1;
                let units = crate::encode::units(&frame.payload[13..]).expect("units that fill the packet");
                if pictures == 0 {
                    assert!(header.keyframe, "the first picture is a keyframe");
                    let first = match video_codec {
                        VideoCodec::Hevc => (units[0][0] >> 1) & 0x3F,
                        VideoCodec::H264 => units[0][0] & 0x1F,
                    };
                    let parameter_set = if video_codec == VideoCodec::Hevc { 32 } else { 7 };
                    assert_eq!(first, parameter_set, "which starts with its VPS (HEVC) or SPS (H.264)");
                }
                for unit in units {
                    annex_b.extend_from_slice(&[0, 0, 0, 1]);
                    annex_b.extend_from_slice(unit);
                }
                pictures += 1;
            }
            Channel::Blob => assert!(
                matches!(decode_blob(frame.payload), Some(Blob::Cursor { .. })),
                "only the pointer's shape comes as a blob now"
            ),
            other => panic!("nothing but control, video and the pointer now, not {other:?}"),
        }
    }
    assert!(pictures >= 1, "the screen comes through");
    if let Some(path) = std::env::var_os("PINNACE_E2E_DUMP") {
        std::fs::write(path, &annex_b).unwrap();
    }

    // Another connection watches the same stage, as a second phone would, and then takes over: each hears who
    // operates the PC.
    let watcher = connect(Arc::clone(&phone), "127.0.0.1".into(), port, Some(host_key.clone())).await;
    let ControlResponse::Hello { host } = reply(&watcher).await else { panic!("the watcher is let in") };
    assert_eq!(host.controller, None, "the same device operating is no other");
    send(&watcher, ControlRequest::BeginSession { options, role: SessionRole::Observe }).await;
    let ControlResponse::SessionReady { display: watched, .. } = reply(&watcher).await else {
        panic!("the watcher's session is ready")
    };
    assert_eq!(watched, display, "one stage for both");
    assert!(matches!(
        reply(&watcher).await,
        ControlResponse::Controller { controller: Controller::Other { .. }, .. }
    ));
    send(&watcher, ControlRequest::TakeControl {}).await;
    until(&watcher, |told| matches!(told, ControlResponse::Controller { controller: Controller::You {}, .. })).await;
    until(&connection, |told| matches!(told, ControlResponse::Controller { controller: Controller::Other { .. }, .. }))
        .await;
    // The phone ends its session on purpose; the watcher just goes.
    send(&connection, ControlRequest::Leave {}).await;
    watcher.close();
    connection.close();

    // Back again: an approved phone is let in at once.
    let again = connect(phone, "127.0.0.1".into(), port, Some(host_key)).await;
    assert!(matches!(reply(&again).await, ControlResponse::Hello { .. }));

    // Requests out of their phase end the connection.
    send(&again, ControlRequest::RequestKeyframe {}).await;
    let ended = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if again.recv().await.is_err() {
                return;
            }
        }
    })
    .await;
    assert!(ended.is_ok(), "a session request before the session is a violation");
}
