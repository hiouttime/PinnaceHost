//! The shared vectors, `Protocol/vectors/v1.json`: one encoded example of every message and of each other wire form in
//! `v1.md`, for every app and host to check theirs against. This test writes them with this crate's encoders, the one
//! codec every app calls, after a deliberate protocol change:
//! `PINNACE_WRITE_VECTORS=1 cargo test -p pinnace-ffi --test vectors vectors_file_is_what_the_encoders_write` (alone, so
//! the other tests don't read the file as it's replaced). It checks that the file is what they write now and that every
//! example decodes and encodes back to its bytes. Every case of the control messages, the thread actions, the failures
//! and the binary payloads has an example, so a new case fails here until it has one. The frames are `pinnace-core`'s,
//! checked by its own vectors test, and the Swift tests read the same file through the bindings. The file is required:
//! a missing file fails the test rather than skipping it.

use std::collections::BTreeSet;

use pinnace_core::cloudflare::{Ice, SignalBody, SignalMapping};
use pinnace_core::identity::key_for_point;
use pinnace_core::wire::{self, Channel, Frame, Peer};
use pinnace_ffi::cloudflare::encode_signal;
use pinnace_ffi::codec::*;
use rand_core::{CryptoRng, RngCore};
use serde::de::{DeserializeOwned, Visitor};
use serde_json::{Value, json};

const VECTORS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../Protocol/vectors/v1.json");

/// A real P-256 public key, as the 65-byte uncompressed point the Keychain gives (04, X, Y): the one whose private key
/// is the bytes 1 to 32.
const POINT: &str = "04515c3d6eb9e396b904d3feca7f54fdcd0cc1e997bf375dca515ad0a6c3b4035f4536be3a50f318fbf9a5475902a221502bef0d57e08c53b2cc0a56f17d9f9354";

const NO_SETTINGS: AgentSettings = AgentSettings { model: None, effort: None, options: Vec::new() };

#[test]
fn vectors_file_is_what_the_encoders_write() {
    let expected = make();
    if std::env::var_os("PINNACE_WRITE_VECTORS").is_some() {
        // Renamed into place, so the other tests never read half a file.
        let temporary = format!("{VECTORS}.new");
        std::fs::write(&temporary, serde_json::to_string_pretty(&expected).unwrap() + "\n").unwrap();
        std::fs::rename(temporary, VECTORS).unwrap();
    }
    assert_eq!(load(), expected, "vectors: the file isn't what the encoders write; regenerate it after a deliberate change");
}

#[test]
fn every_case_has_a_vector() {
    let requests = requests();
    let responses = responses();
    assert_every_case::<ControlRequest>(requests.iter().map(ControlRequest::encode));
    assert_every_case::<ControlResponse>(responses.iter().map(ControlResponse::encode));
    assert_every_case::<AdmissionRequest>(requests.iter().filter_map(|request| match request {
        ControlRequest::Admission(step) => Some(cbor::to_vec(step).unwrap()),
        _ => None,
    }));
    assert_every_case::<AdmissionResponse>(responses.iter().filter_map(|response| match response {
        ControlResponse::Admission(step) => Some(cbor::to_vec(step).unwrap()),
        _ => None,
    }));
    assert_every_case::<StageRequest>(requests.iter().filter_map(|request| match request {
        ControlRequest::Stage(step) => Some(cbor::to_vec(step).unwrap()),
        _ => None,
    }));
    assert_every_case::<StageWindow>(responses.iter().filter_map(|response| match response {
        ControlResponse::StageWindow(step) => Some(cbor::to_vec(step).unwrap()),
        _ => None,
    }));
    assert_every_case::<MenuRequest>(requests.iter().filter_map(|request| match request {
        ControlRequest::Menu(step) => Some(cbor::to_vec(step).unwrap()),
        _ => None,
    }));
    assert_every_case::<DragRequest>(requests.iter().filter_map(|request| match request {
        ControlRequest::Drag(step) => Some(cbor::to_vec(step).unwrap()),
        _ => None,
    }));
    assert_every_case::<TouchBarRequest>(requests.iter().filter_map(|request| match request {
        ControlRequest::TouchBar(step) => Some(cbor::to_vec(step).unwrap()),
        _ => None,
    }));
    assert_every_case::<AgentCommand>(requests.iter().filter_map(|request| match request {
        ControlRequest::Agent(command) => Some(cbor::to_vec(command).unwrap()),
        _ => None,
    }));
    assert_every_case::<AgentEvent>(responses.iter().filter_map(|response| match response {
        ControlResponse::Agent(event) => Some(cbor::to_vec(event).unwrap()),
        _ => None,
    }));
    assert_every_case::<VibrationStep>(responses.iter().flat_map(|response| match response {
        ControlResponse::Vibration { pattern: Some(pattern) } => {
            pattern.steps.iter().map(|step| cbor::to_vec(step).unwrap()).collect()
        }
        _ => vec![],
    }));
    assert_every_case::<ThreadAction>(requests.iter().filter_map(|request| match request {
        ControlRequest::Agent(AgentCommand::Thread { action, .. }) => Some(cbor::to_vec(action).unwrap()),
        _ => None,
    }));
    assert_every_case::<SimulatorsRequest>(simulators_requests().iter().map(SimulatorsRequest::encode));
    assert_every_case::<SimulatorsResponse>(simulators_responses().iter().map(SimulatorsResponse::encode));
    assert_every_case::<Failure>(failures().iter().map(|failure| cbor::to_vec(failure).unwrap()));
    // The binary payloads aren't serde's: a case added to one stops this building until it is counted and has an example.
    let inputs: BTreeSet<_> = inputs()
        .iter()
        .map(|event| match event {
            InputEvent::Pointer { .. } => 0,
            InputEvent::Scroll { .. } => 1,
            InputEvent::Magnify { .. } => 2,
            InputEvent::Key { .. } => 3,
            InputEvent::Touch { .. } => 4,
        })
        .collect();
    assert_eq!(inputs.len(), 5, "vectors: an example of every input event");
    let blobs: BTreeSet<_> = blobs()
        .iter()
        .map(|blob| match blob {
            Blob::AppIcon { .. } => 0,
            Blob::WindowThumbnail { .. } => 1,
            Blob::Preview { .. } => 2,
            Blob::TouchBarPreview { .. } => 3,
            Blob::AgentImage { .. } => 4,
            Blob::Cursor { .. } => 5,
            Blob::Porthole { .. } => 6,
        })
        .collect();
    assert_eq!(blobs.len(), 7, "vectors: an example of every blob");
    let tunnels: BTreeSet<_> = tunnels()
        .iter()
        .map(|message| match message {
            TunnelMessage::Open { .. } => 0,
            TunnelMessage::Data { .. } => 1,
            TunnelMessage::Close { .. } => 2,
        })
        .collect();
    assert_eq!(tunnels.len(), 3, "vectors: an example of every tunnel message");
    let files: BTreeSet<_> = files()
        .iter()
        .map(|message| match message {
            FileMessage::Offer { is_folder: false, .. } => 0,
            FileMessage::Offer { is_folder: true, .. } => 6,
            FileMessage::Data { .. } => 1,
            FileMessage::End { .. } => 2,
            FileMessage::Cancel { .. } => 3,
            FileMessage::Took { .. } => 4,
            FileMessage::Kept { .. } => 5,
            FileMessage::Ask { .. } => 7,
        })
        .collect();
    assert_eq!(files.len(), 8, "vectors: an example of every file message");
}

#[test]
fn messages_decode_and_encode_to_their_bytes() {
    let vectors = load();
    for entry in entries(&vectors, "messages") {
        let cbor = hex_field(entry, "cbor");
        let encoded = match text(entry, "direction") {
            "request" => decode_request(cbor.clone())
                .unwrap_or_else(|| panic!("vectors: request {} does not decode", text(entry, "cbor")))
                .encode(),
            "response" => decode_response(cbor.clone())
                .unwrap_or_else(|| panic!("vectors: response {} does not decode", text(entry, "cbor")))
                .encode(),
            other => panic!("vectors: unknown direction `{other}`"),
        };
        assert_eq!(hex::encode(encoded), text(entry, "cbor"), "vectors: message re-encodes differently");
    }
}

#[test]
fn payloads_round_trip() {
    let vectors = load();
    for entry in entries(&vectors, "inputs") {
        let payload = hex_field(entry, "payload");
        let event = decode_input(payload.clone()).unwrap_or_else(|| panic!("vectors: input {payload:02x?}"));
        assert_eq!(event.encode(), payload, "vectors: input {event:?} re-encodes differently");
    }
    for entry in entries(&vectors, "blobs") {
        let payload = hex_field(entry, "payload");
        let blob = decode_blob(payload.clone()).unwrap_or_else(|| panic!("vectors: blob {}", text(entry, "payload")));
        assert_eq!(blob.encode(), payload, "vectors: blob re-encodes differently");
    }
    for entry in entries(&vectors, "simulators") {
        let message = hex_field(entry, "message");
        let encoded = match text(entry, "direction") {
            "request" => decode_simulators_request(message.clone()).expect("vectors: simulators request decodes").encode(),
            _ => decode_simulators_response(message.clone()).expect("vectors: simulators response decodes").encode(),
        };
        assert_eq!(encoded, message, "vectors: simulators message re-encodes differently");
    }
    for entry in entries(&vectors, "tunnels") {
        let payload = hex_field(entry, "payload");
        let message = decode_tunnel(payload.clone()).unwrap_or_else(|| panic!("vectors: tunnel {payload:02x?}"));
        assert_eq!(message.encode(), payload, "vectors: tunnel {message:?} re-encodes differently");
    }
    for entry in entries(&vectors, "files") {
        let payload = hex_field(entry, "payload");
        let message = decode_file(payload.clone()).unwrap_or_else(|| panic!("vectors: file {payload:02x?}"));
        assert_eq!(message.encode(), payload, "vectors: file {message:?} re-encodes differently");
    }
    for entry in entries(&vectors, "videoPackets") {
        let header = &hex_field(entry, "payload")[..VIDEO_HEADER_LEN];
        let decoded = decode_video_header(header.to_vec()).expect("vectors: video header decodes");
        assert_eq!(decoded.encode(), header, "vectors: video header re-encodes differently");
    }
}

#[test]
fn report_frames_decode_to_their_fields() {
    let vectors = load();
    let entry = entries(&vectors, "frames")
        .iter()
        .find(|entry| text(entry, "channel") == "report")
        .expect("vectors: a report frame");
    let frame = Frame::decode_exact(&hex_field(entry, "frame"), Peer::Client).expect("vectors: report frame decodes");
    assert_eq!(decode_receiver_report(frame.payload.to_vec()), Some(report()));
}

#[test]
fn deflated_payloads_are_responses() {
    let vectors = load();
    for entry in entries(&vectors, "deflated") {
        let frame = Frame::decode_exact(&hex_field(entry, "frame"), Peer::Host).expect("vectors: deflated frame");
        assert_eq!(frame.channel, Channel::Control);
        assert!(decode_response(frame.payload.to_vec()).is_some(), "vectors: deflated payload is a response");
    }
}

/// The whole file. Its key order is serde_json's, sorted.
fn make() -> Value {
    let launcher = ControlResponse::Launcher(LauncherContents {
        windows: vec![],
        dock: vec![],
        apps: ["Calendar", "Mail", "Maps", "Music", "Notes", "Photos", "Reminders", "Safari"]
            .map(|name| LauncherApp {
                path: format!("/System/Applications/{name}.app"),
                name: name.into(),
                file_name: name.into(),
            })
            .to_vec(),
        notice: None,
    })
    .encode();
    let deflated = Frame::new(Channel::Control, launcher.clone()).unwrap().encode();
    assert_eq!(deflated[0], Channel::Control as u8 | wire::DEFLATE_FLAG, "vectors: the launcher is big enough to deflate");
    let frames: Vec<_> =
        frames().into_iter().map(|(name, frame)| json!({ "channel": name, "frame": hex::encode(frame.encode()) })).collect();
    let messages: Vec<_> = requests()
        .iter()
        .map(|request| json!({ "direction": "request", "cbor": hex::encode(request.encode()) }))
        .chain(responses().iter().map(|response| json!({ "direction": "response", "cbor": hex::encode(response.encode()) })))
        .collect();
    let simulators: Vec<_> = simulators_requests()
        .iter()
        .map(|request| json!({ "direction": "request", "message": hex::encode(request.encode()) }))
        .chain(
            simulators_responses()
                .iter()
                .map(|response| json!({ "direction": "response", "message": hex::encode(response.encode()) })),
        )
        .collect();
    let payloads = |encoded: Vec<Vec<u8>>| -> Vec<Value> {
        encoded.into_iter().map(|payload| json!({ "payload": hex::encode(payload) })).collect()
    };
    let secret: Vec<u8> = (0..32).collect();
    let codes = [0, 1, 1_000_000].map(|index: u64| json!({ "index": index, "code": pairing_code(&secret, index) }));
    json!({
        "version": wire::VERSION,
        "preamble": hex::encode(wire::PREAMBLE),
        "frames": frames,
        "messages": messages,
        "simulators": simulators,
        "deflated": [{ "frame": hex::encode(deflated), "payload": hex::encode(launcher) }],
        "inputs": payloads(inputs().iter().map(InputEvent::encode).collect()),
        "blobs": payloads(blobs().iter().map(Blob::encode).collect()),
        "tunnels": payloads(tunnels().iter().map(TunnelMessage::encode).collect()),
        "files": payloads(files().iter().map(FileMessage::encode).collect()),
        "videoPackets": payloads(video_packets().to_vec()),
        "identities": [{ "point": POINT, "key": key_for_point(&hex::decode(POINT).unwrap()).unwrap() }],
        "pairing": { "secret": hex::encode(&secret), "codes": codes, "exchange": code_exchange() },
    })
}

/// One check of a code, with the random bytes each end makes its scalar of.
fn code_exchange() -> Value {
    let (code, client_key, host_key) = ("042917", "cd".repeat(32), "ab".repeat(32));
    let (client_random, host_random) = ([0x11; 64], [0x22; 64]);
    let (client, client_message) =
        ClientCodeExchange::start_with_rng(code, &client_key, &host_key, FixedRandom(client_random));
    let host =
        answer_code_exchange_with_rng(code, &client_key, &host_key, &client_message, FixedRandom(host_random)).unwrap();
    let key = client.finish(&host.message()).unwrap();
    let client_confirmation = key.confirmation(CodeEnd::Client);
    let host_confirmation = host.confirm(&client_confirmation).unwrap();
    assert!(key.confirms(CodeEnd::Host, &host_confirmation));
    json!({
        "code": code,
        "clientKey": client_key,
        "hostKey": host_key,
        "clientRandom": hex::encode(client_random),
        "hostRandom": hex::encode(host_random),
        "clientMessage": hex::encode(client_message),
        "hostMessage": hex::encode(host.message()),
        "clientConfirmation": hex::encode(client_confirmation),
        "hostConfirmation": hex::encode(host_confirmation),
    })
}

/// Gives the same 64 bytes, all an end of an exchange asks for.
struct FixedRandom([u8; 64]);

impl CryptoRng for FixedRandom {}

impl RngCore for FixedRandom {
    fn next_u32(&mut self) -> u32 {
        unimplemented!()
    }

    fn next_u64(&mut self) -> u64 {
        unimplemented!()
    }

    fn fill_bytes(&mut self, bytes: &mut [u8]) {
        bytes.copy_from_slice(&self.0);
    }

    fn try_fill_bytes(&mut self, bytes: &mut [u8]) -> Result<(), rand_core::Error> {
        self.fill_bytes(bytes);
        Ok(())
    }
}

/// One frame on each channel, by the name the core's vectors test knows it by.
fn frames() -> Vec<(&'static str, Frame)> {
    let frame = |channel, payload: Vec<u8>| Frame::new(channel, payload).expect("vectors: a frame the wire holds");
    let hello = ControlResponse::Hello {
        host: HostInfo {
            computer_name: "Studio".into(),
            platform: HostPlatform::Macos,
            version: "0.1.7".into(),
            features: vec![HostFeature::Launcher, HostFeature::MenuBar],
            agent_providers: vec![],
            controller: None,
            locked: Some(HostUser {
                name: "Ann".into(),
                picture: None,
                computer_name: "Studio".into(),
                method: UnlockMethod::Password,
            }),
            update: None,
            portholes: vec![],
        },
    };
    let ping = vec![0, 0, 0, 0, 0, 0, 0, 1];
    vec![
        ("control", frame(Channel::Control, hello.encode())),
        ("video", frame(Channel::Video, video_packets()[0].clone())),
        ("audio", frame(Channel::Audio, vec![0x7A; 12])),
        // Command, left.
        ("input", frame(Channel::Input, InputEvent::Key { keysym: 0xFFEB, down: true }.encode())),
        ("blob", frame(Channel::Blob, Blob::Preview { jpeg: vec![0xFF, 0xD8, 0xFF] }.encode())),
        ("ping", frame(Channel::Ping, ping.clone())),
        ("pong", frame(Channel::Pong, ping)),
        ("report", frame(Channel::Report, report().encode())),
        ("videoPart", frame(Channel::VideoPart, vec![0x5A; 6])),
        ("tunnel", frame(Channel::Tunnel, tunnels()[0].encode())),
        ("file", frame(Channel::File, files()[0].encode())),
        ("bottle", frame(Channel::Bottle, wire::BOTTLE.as_bytes().to_vec())),
    ]
}

fn requests() -> Vec<ControlRequest> {
    let display = |width, height, mode, scale| DisplayRequest { size: size(width, height), mode, scale };
    let stream = StreamOptions {
        max_bitrate: Integer(20_000_000),
        max_fps: None,
        frame_spread: Integer(1),
        fits_content: true,
        audio: true,
        porthole: None,
    };
    let bar = MenuSource::Bar { pid: 501, index: Integer(2) };
    let dock = MenuSource::Dock { path: "/Applications/Safari.app".into() };
    let device = "6A1C2E0B-5D7F-4E8A-9B3C-2F1D0E4A7C9B";
    let clients = [
        ("iPhone", DeviceKind::Iphone),
        ("iPad", DeviceKind::Ipad),
        ("Duo", DeviceKind::Duo),
        ("Pixel", DeviceKind::Android),
        ("Mate", DeviceKind::Harmony),
        ("Mac", DeviceKind::Mac),
        ("PC", DeviceKind::Pc),
    ];
    let failures = [
        CaptureFailure::Denied,
        CaptureFailure::Background,
        CaptureFailure::Busy,
        CaptureFailure::Thermal,
        CaptureFailure::Off,
    ];
    clients
        .map(|(name, kind)| {
            ControlRequest::Admission(AdmissionRequest::RequestCode { client: ClientInfo { name: name.into(), kind } })
        })
        .into_iter()
        .chain([
            ControlRequest::Admission(AdmissionRequest::RequestPairing {}),
            ControlRequest::Admission(AdmissionRequest::CodeExchange { message: vec![0xAB; 33] }),
            ControlRequest::Admission(AdmissionRequest::CodeConfirm { confirmation: vec![0x11; 32] }),
            ControlRequest::Admission(AdmissionRequest::Authenticate {
                password: "pw".into(),
                client: ClientInfo { name: "iPad".into(), kind: DeviceKind::Ipad },
            }),
            ControlRequest::FetchPreview {},
            ControlRequest::BeginSession {
                options: SessionOptions {
                    display: display(1180, 2556, DisplayMode::Windowed, 2.0),
                    stream: stream.clone(),
                    full_chroma: true,
                    hdr: false,
                    video_codecs: vec![VideoCodec::Hevc, VideoCodec::H264],
                    audio_codecs: vec![AudioCodec::AacEld, AudioCodec::Opus],
                    captures: vec![CaptureSource::Camera, CaptureSource::Microphone],
                },
                role: SessionRole::Control,
            },
            ControlRequest::BeginSession {
                options: SessionOptions {
                    display: display(1640, 2360, DisplayMode::Extended, 1.15),
                    stream: stream.clone(),
                    full_chroma: false,
                    hdr: true,
                    video_codecs: vec![VideoCodec::Hevc],
                    audio_codecs: vec![AudioCodec::Opus],
                    captures: vec![],
                },
                role: SessionRole::Observe,
            },
            ControlRequest::Leave {},
            ControlRequest::TakeControl {},
            ControlRequest::ResizeDisplay(display(1180, 2556, DisplayMode::FullScreen, 2.0)),
            ControlRequest::ResizeDisplay(display(1640, 2360, DisplayMode::Extended, 1.15)),
            ControlRequest::SetStream(stream),
            ControlRequest::SetStream(StreamOptions {
                max_bitrate: Integer(1_500_000),
                max_fps: Some(Integer(1)),
                frame_spread: Integer(4),
                fits_content: false,
                audio: false,
                porthole: Some(PortholeView { id: "simulators".into(), item: device.into() }),
            }),
            ControlRequest::RequestKeyframe {},
            ControlRequest::Text("Hello, 世界 👋".into()),
            ControlRequest::LeaveTextInput {},
            ControlRequest::Stage(StageRequest::Launcher { cached_icons: vec![] }),
            ControlRequest::Stage(StageRequest::Launcher {
                cached_icons: vec!["/System/Applications/Notes.app".into()],
            }),
            ControlRequest::Stage(StageRequest::OpenApp { path: "/System/Applications/Notes.app".into() }),
            ControlRequest::Stage(StageRequest::ShowWindow { id: 4242 }),
            ControlRequest::Stage(StageRequest::CloseWindow { id: Some(4242) }),
            ControlRequest::Stage(StageRequest::CloseWindow { id: None }),
            ControlRequest::Stage(StageRequest::AppInfo {}),
            ControlRequest::Menu(MenuRequest::Fetch { source: bar.clone() }),
            ControlRequest::Menu(MenuRequest::Press { source: bar, item: path(&[3, 0]) }),
            ControlRequest::Menu(MenuRequest::Fetch { source: dock.clone() }),
            ControlRequest::Menu(MenuRequest::Press { source: dock, item: path(&[0, 1]) }),
            ControlRequest::TouchBar(TouchBarRequest::Fetch {}),
            ControlRequest::TouchBar(TouchBarRequest::Press { pid: 501, path: path(&[0, 1]) }),
            ControlRequest::TouchBar(TouchBarRequest::SetValue { pid: 501, path: path(&[0, 2]), value: 0.5 }),
            ControlRequest::Unlock { password: "pw".into(), target: UnlockTarget::Screen },
            ControlRequest::Unlock { password: "hunter2".into(), target: UnlockTarget::Prompt },
            ControlRequest::SetPasteboard { text: "从手机复制".into() },
        ])
        .chain(failures.map(|reason| ControlRequest::CaptureFailed { source: CaptureSource::Camera, reason }))
        .chain([ControlRequest::CaptureFailed { source: CaptureSource::Microphone, reason: CaptureFailure::Busy }])
        .chain([
            ControlRequest::Agent(AgentCommand::Threads { provider: None }),
            ControlRequest::Agent(AgentCommand::Threads { provider: Some("codex".into()) }),
            ControlRequest::Agent(AgentCommand::Start { provider: "codex".into(), cwd: Some("/tmp".into()) }),
            ControlRequest::Agent(AgentCommand::Start { provider: "claude".into(), cwd: None }),
            ControlRequest::Agent(AgentCommand::Models { provider: "codex".into() }),
        ])
        .chain(thread_actions().into_iter().map(|action| {
            ControlRequest::Agent(AgentCommand::Thread { provider: "codex".into(), id: "thr_1".into(), action })
        }))
        .chain([
            ControlRequest::BridgeDevice(PairingAdvert {
                name: device.into(),
                port: 49152,
                txt: vec![format!("identifier={device}"), "authTag=k3Vq9xZa".into(), "ver=26".into()],
            }),
            ControlRequest::Porthole { id: "simulators".into(), message: SimulatorsRequest::List {}.encode() },
            ControlRequest::Signal(encode_signal(SignalBody::Offer(ice()))),
            ControlRequest::CopyFiles { transfers: vec![1, 2] },
            ControlRequest::Drag(DragRequest::Enter {
                x: 0.25,
                y: 0.5,
                items: vec![
                    DragItem { transfer: 1, name: "报告.pdf".into(), is_folder: false },
                    DragItem { transfer: 2, name: "照片".into(), is_folder: true },
                ],
                frames: vec![
                    CgRect(WireRect { x: 0.25, y: 0.5, width: 0.0625, height: 0.125 }),
                    CgRect(WireRect { x: -0.125, y: 0.5, width: 0.0625, height: 0.125 }),
                ],
            }),
            ControlRequest::Drag(DragRequest::Drop { x: 0.5, y: 0.25 }),
            ControlRequest::Drag(DragRequest::Leave {}),
            ControlRequest::ApprovePrompt {},
        ])
        .collect()
}

fn thread_actions() -> Vec<ThreadAction> {
    vec![
        ThreadAction::Watch {},
        ThreadAction::Unwatch {},
        ThreadAction::Prompt {
            text: "fix it".into(),
            images: vec![vec![0x89, 0x50], vec![]],
            settings: AgentSettings {
                model: Some("gpt-5".into()),
                effort: Some("high".into()),
                options: vec![
                    AgentSettingValue { key: "tier".into(), value: "fast".into() },
                    AgentSettingValue { key: "approval".into(), value: "on-request".into() },
                ],
            },
        },
        ThreadAction::Prompt {
            text: "plan it".into(),
            images: vec![],
            settings: AgentSettings {
                options: vec![AgentSettingValue { key: "permission_mode".into(), value: "plan".into() }],
                ..NO_SETTINGS
            },
        },
        ThreadAction::Answer {
            request: "req_1".into(),
            decision: Decision::AllowAlways,
            text: None,
            answers: vec![vec!["yes".into()], vec!["a".into(), "b".into()]],
        },
        ThreadAction::Answer { request: "req_2".into(), decision: Decision::Deny, text: Some("no".into()), answers: vec![] },
        ThreadAction::Interrupt {},
        ThreadAction::Rename { title: "Fix build".into() },
        ThreadAction::Fork {},
        ThreadAction::Revert { before_item: "item_3".into() },
        ThreadAction::Compact {},
        ThreadAction::Review { target: AgentReviewTarget { kind: ReviewKind::Branch, text: Some("main".into()) } },
        ThreadAction::Review { target: AgentReviewTarget { kind: ReviewKind::Uncommitted, text: None } },
        ThreadAction::FetchImage { path: "/tmp/a.png".into() },
        ThreadAction::TerminalInput { item: "item_4".into(), text: "y\n".into() },
        ThreadAction::Unqueue { prompt: "q_1".into() },
        ThreadAction::TakeOver {},
    ]
}

fn prompt(text: &str, method: Option<UnlockMethod>) -> ControlResponse {
    ControlResponse::AuthPrompt { prompt: Some(AuthPrompt { text: text.into(), method }) }
}

fn responses() -> Vec<ControlResponse> {
    let ann = HostUser {
        name: "Ann".into(),
        picture: None,
        computer_name: "Studio".into(),
        method: UnlockMethod::Password,
    };
    let bar = MenuSource::Bar { pid: 501, index: Integer(2) };
    let dock = MenuSource::Dock { path: "/Applications/Safari.app".into() };
    let rect = |x, y, width, height| WireRect { x, y, width, height };
    let field = TextInputState { frame: CgRect(rect(0.1, 0.2, 0.8, 0.05)), caret: Some(CgRect(rect(0.3, 0.2, 0.0, 0.05))) };
    let authentication = [
        AuthenticationFailure::WrongPassword,
        AuthenticationFailure::Denied,
        AuthenticationFailure::CodesUsedUp,
        AuthenticationFailure::PairingClosed,
        AuthenticationFailure::PasswordLocked,
        AuthenticationFailure::PasswordBusy,
    ];
    let unlock = [UnlockFailure::WrongPassword, UnlockFailure::TooManyAttempts];
    [
        ControlResponse::Hello {
            host: HostInfo {
                computer_name: "Studio".into(),
                platform: HostPlatform::Macos,
                version: "0.1.7".into(),
                features: vec![HostFeature::Launcher],
                agent_providers: vec!["codex".into()],
                controller: None,
                locked: None,
                update: None,
                portholes: vec![simulators_porthole()],
            },
        },
        ControlResponse::Hello {
            host: HostInfo {
                computer_name: "DESKTOP-7Q2".into(),
                platform: HostPlatform::Windows,
                version: "0.1.7".into(),
                features: vec![
                    HostFeature::Launcher,
                    HostFeature::MenuBar,
                    HostFeature::TouchBar,
                    HostFeature::TextInput,
                    HostFeature::Unlock,
                    HostFeature::Audio,
                    HostFeature::Camera,
                    HostFeature::Files,
                    HostFeature::Microphone,
                ],
                agent_providers: vec![],
                controller: Some("iPad".into()),
                locked: None,
                update: Some("0.1.8".into()),
                portholes: vec![],
            },
        },
        ControlResponse::Admission(AdmissionResponse::PairingRequired {}),
        ControlResponse::Admission(AdmissionResponse::PasswordRequired {
            user: HostUser {
                name: "Ann".into(),
                picture: Some(vec![0xFF, 0xD8]),
                computer_name: "Studio".into(),
                method: UnlockMethod::Password,
            },
        }),
        ControlResponse::Admission(AdmissionResponse::PasswordRequired {
            user: HostUser {
                name: "Pixel".into(),
                picture: None,
                computer_name: "Pixel".into(),
                method: UnlockMethod::Pattern,
            },
        }),
        ControlResponse::Admission(AdmissionResponse::PasswordRejected {}),
        ControlResponse::Admission(AdmissionResponse::EnterCode {}),
        ControlResponse::Admission(AdmissionResponse::CodeExchange { message: vec![0xCD; 33] }),
        ControlResponse::Admission(AdmissionResponse::CodeConfirm { confirmation: vec![0x22; 32] }),
        ControlResponse::Admission(AdmissionResponse::CodeRejected { reason: CodeRejection::Wrong }),
        ControlResponse::Admission(AdmissionResponse::CodeRejected { reason: CodeRejection::TooSoon }),
    ]
    .into_iter()
    .chain(authentication.map(|reason| ControlResponse::Admission(AdmissionResponse::Failed { reason })))
    .chain([
        ControlResponse::SessionReady {
            display: size(1180, 2556),
            video_codec: VideoCodec::Hevc,
            audio_codec: AudioCodec::AacEld,
            fixed_display: false,
        },
        ControlResponse::SessionReady {
            display: size(1920, 1080),
            video_codec: VideoCodec::H264,
            audio_codec: AudioCodec::Opus,
            fixed_display: true,
        },
        ControlResponse::Controller { controller: Controller::You {}, shows_window: true },
        ControlResponse::Controller { controller: Controller::Other { name: "iPad".into() }, shows_window: false },
        ControlResponse::Controller { controller: Controller::Nobody {}, shows_window: false },
    ])
    // Every failure, each in the response for a session that can't start; the other responses carry them the same way.
    .chain(failures().into_iter().map(|failure| ControlResponse::SessionFailed { failure }))
    .chain([
        ControlResponse::Display(size(1180, 2556)),
        ControlResponse::Quality(StreamQuality {
            bitrate: Integer(20_000_000),
            fps: Integer(60),
            full_chroma: true,
            scale: 0.75,
            hdr: false,
            size: size(1770, 3834),
        }),
        ControlResponse::MenuBar(MenuBar {
            pid: 501,
            app_name: Some("Safari".into()),
            titles: vec!["Apple".into(), "Safari".into(), "File".into()],
        }),
        ControlResponse::MenuBar(MenuBar { pid: 77, app_name: None, titles: vec![] }),
        ControlResponse::Menu { source: bar, items: vec![menu_item("New Tab")], failure: None },
        ControlResponse::Menu {
            source: MenuSource::Bar { pid: 501, index: Integer(3) },
            items: vec![MenuItem { shortcut: Some("⌘N".into()), ..menu_item("New Window") }],
            failure: None,
        },
        ControlResponse::Menu {
            source: dock.clone(),
            items: vec![
                MenuItem {
                    submenu: Some(vec![MenuItem { mark: Some("✓".into()), ..menu_item("Open at Login") }]),
                    ..menu_item("Options")
                },
                MenuItem { is_enabled: false, ..menu_item("") },
                menu_item("Quit"),
            ],
            failure: None,
        },
        ControlResponse::Menu { source: dock, items: vec![], failure: Some(Failure::NotInDock {}) },
        ControlResponse::Menu {
            source: MenuSource::Bar { pid: 10234, index: Integer(0) },
            items: vec![MenuItem { icon: Some(vec![0x89, 0x50, 0x4E, 0x47]), ..menu_item("Selfie") }],
            failure: None,
        },
        ControlResponse::Launcher(LauncherContents {
            windows: vec![LauncherWindow {
                id: 4242,
                pid: 501,
                title: "Pinnace".into(),
                app_name: "Safari".into(),
                app_path: Some("/Applications/Safari.app".into()),
                width: 1280.0,
                height: 800.0,
            }],
            dock: vec![DockApp {
                path: "/System/Applications/Mail.app".into(),
                name: "Mail".into(),
                is_running: true,
                badge: Some("3".into()),
            }],
            apps: vec![LauncherApp {
                path: "/System/Applications/Notes.app".into(),
                name: "备忘录".into(),
                file_name: "Notes".into(),
            }],
            notice: Some(Failure::ScreenRecording {}),
        }),
        ControlResponse::StageWindow(StageWindow::Shown {}),
        ControlResponse::StageWindow(StageWindow::LaunchFailed {
            failure: Failure::OpenFailed { detail: "The application can’t be opened.".into() },
        }),
        ControlResponse::StageWindow(StageWindow::Awaiting { app_name: "Safari".into() }),
        ControlResponse::StageWindow(StageWindow::NoWindow {}),
        ControlResponse::StageWindow(StageWindow::Closed {}),
        ControlResponse::StageWindow(StageWindow::CloseButton { rect: Some(rect(0.025, 0.015, 0.09, 0.02)) }),
        ControlResponse::StageWindow(StageWindow::CloseButton { rect: None }),
        ControlResponse::ActionFailed { failure: Failure::StillOpen {} },
        ControlResponse::TouchBar {
            pid: 501,
            items: vec![
                TouchBarItem::Buttons(vec![TouchBarButton {
                    path: path(&[0, 0]),
                    title: None,
                    symbol: Some("paintpalette".into()),
                    color: Some(0xFF2600),
                    is_enabled: true,
                    is_selected: true,
                }]),
                TouchBarItem::Slider(TouchBarSlider {
                    path: path(&[0, 1]),
                    title: Some("R".into()),
                    symbol: None,
                    value: 0.5,
                    color: Some(0xFF383C),
                    is_enabled: true,
                }),
            ],
        },
        ControlResponse::TouchBar {
            pid: 501,
            items: vec![
                TouchBarItem::Scrubber {
                    id: path(&[0, 3]),
                    items: vec![TouchBarButton {
                        path: path(&[0, 3, 0]),
                        title: Some("新标签页".into()),
                        symbol: None,
                        color: None,
                        is_enabled: false,
                        is_selected: false,
                    }],
                },
            ],
        },
        ControlResponse::ActionFailed { failure: Failure::Changed {} },
        ControlResponse::TextInput { state: Some(field), focused: true },
        ControlResponse::TextInput { state: None, focused: false },
        ControlResponse::TextInput { state: Some(TextInputState { caret: None, ..field }), focused: false },
        ControlResponse::ScreenLock { user: Some(ann.clone()) },
        ControlResponse::ScreenLock { user: Some(HostUser { method: UnlockMethod::Nothing, ..ann }) },
        ControlResponse::ScreenLock { user: None },
    ])
    .chain(unlock.map(|reason| ControlResponse::UnlockFailed { reason }))
    .chain([
        ControlResponse::CaptureWanted {
            camera: Some(CameraWant { size: size(1280, 720), fps: 30, codecs: vec![VideoCodec::Hevc, VideoCodec::H264] }),
            microphone: false,
        },
        ControlResponse::CaptureWanted { camera: None, microphone: true },
        ControlResponse::RequestCameraKeyframe {},
        ControlResponse::Agent(AgentEvent::Threads { threads: vec![codex_thread()] }),
        ControlResponse::Agent(AgentEvent::Threads {
            threads: vec![AgentThread { read_only: true, in_terminal: true, ..claude_thread() }],
        }),
    ])
    .chain(thread_updates())
    .chain([
        ControlResponse::Agent(AgentEvent::ThreadStarted {
            thread: AgentThread {
                provider: "codex".into(),
                id: "thr_2".into(),
                title: "New".into(),
                cwd: None,
                updated_at: 1_700_000_100,
                app_path: None,
                read_only: true,
                settings: NO_SETTINGS,
                status: status(ThreadState::Idle),
                in_terminal: false,
                capabilities: vec![],
                config_options: vec![],
            },
        }),
        ControlResponse::Agent(AgentEvent::Models {
            provider: "codex".into(),
            models: vec![AgentModel {
                id: "gpt-5".into(),
                name: "GPT-5".into(),
                detail: None,
                is_default: true,
                efforts: vec!["low".into(), "high".into()],
                default_effort: Some("high".into()),
                options: vec![AgentConfigOption {
                    id: "tier".into(),
                    role: AgentOptionRole::Speed,
                    label: None,
                    choices: vec![AgentOptionChoice { id: "fast".into(), name: "Fast".into(), detail: None }],
                    default_value: None,
                }],
            }],
            capabilities: vec![
                AgentCapability::Rename,
                AgentCapability::Fork,
                AgentCapability::Compact,
                AgentCapability::Review,
                AgentCapability::Revert,
                AgentCapability::Images,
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
        }),
        ControlResponse::Agent(AgentEvent::Models {
            provider: "codex".into(),
            models: vec![
                AgentModel {
                    id: "gpt-5".into(),
                    name: "GPT-5".into(),
                    detail: None,
                    is_default: true,
                    efforts: vec!["low".into(), "high".into()],
                    default_effort: Some("high".into()),
                    options: vec![AgentConfigOption {
                        id: "tier".into(),
                        role: AgentOptionRole::Speed,
                        label: None,
                        choices: vec![AgentOptionChoice {
                            id: "fast".into(),
                            name: "Fast".into(),
                            detail: Some("1.5× usage".into()),
                        }],
                        default_value: Some("fast".into()),
                    }],
                },
                AgentModel {
                    id: "gpt-5-mini".into(),
                    name: "GPT-5 mini".into(),
                    detail: Some("Smaller and quicker".into()),
                    is_default: false,
                    efforts: vec![],
                    default_effort: None,
                    options: vec![],
                },
            ],
            capabilities: vec![AgentCapability::TakeOver, AgentCapability::Unqueue],
            config_options: vec![AgentConfigOption {
                id: "sandbox".into(),
                role: AgentOptionRole::Custom,
                label: Some("Sandbox".into()),
                choices: vec![
                    AgentOptionChoice { id: "workspace".into(), name: "Workspace".into(), detail: None },
                    AgentOptionChoice { id: "read-only".into(), name: "Read-only".into(), detail: None },
                ],
                default_value: Some("workspace".into()),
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
        prompt("“Safari”正在尝试自动填充密码。", Some(UnlockMethod::Password)),
        prompt("Wallet", Some(UnlockMethod::Pattern)),
        prompt("字符映射表\n已验证的发布者: Microsoft Windows", None),
        ControlResponse::AuthPrompt { prompt: None },
        ControlResponse::Pasteboard { text: "Copied on the Mac".into(), items: vec![] },
        ControlResponse::Pasteboard { text: String::new(), items: vec![] },
        ControlResponse::Pasteboard {
            text: String::new(),
            items: vec![
                DragItem { transfer: 1 << 31, name: "报告.pdf".into(), is_folder: false },
                DragItem { transfer: (1 << 31) + 1, name: "Photos".into(), is_folder: true },
            ],
        },
        ControlResponse::Porthole {
            id: "simulators".into(),
            message: SimulatorsResponse::Saved { file: "iPhone 18 Pro.png".into() }.encode(),
        },
        ControlResponse::Vibration {
            pattern: Some(VibrationPattern {
                steps: vec![
                    VibrationStep::Tap { intensity: 0.75, sharpness: 1.0 },
                    VibrationStep::Pause { milliseconds: 60 },
                    VibrationStep::Buzz { milliseconds: 300, from: 0.0, to: 0.5, sharpness: 0.25 },
                ],
                repeat_from: None,
            }),
        },
        ControlResponse::Vibration {
            pattern: Some(VibrationPattern {
                steps: vec![
                    VibrationStep::Buzz { milliseconds: 1000, from: 1.0, to: 1.0, sharpness: 0.5 },
                    VibrationStep::Pause { milliseconds: 1000 },
                ],
                repeat_from: Some(0),
            }),
        },
        ControlResponse::Vibration { pattern: None },
        ControlResponse::Signal(encode_signal(SignalBody::Answer(ice()))),
        ControlResponse::Dragging {
            items: vec![DragItem { transfer: HOST_TRANSFERS, name: "Notes.txt".into(), is_folder: false }],
        },
    ])
    .collect()
}

fn ice() -> Ice {
    Ice {
        attempt: "00112233445566778899aabbccddeeff".into(),
        ufrag: "ufrag".into(),
        pwd: "password".into(),
        candidates: vec!["candidate:1 1 udp 1694498815 203.0.113.9 50000 typ srflx raddr 0.0.0.0 rport 0".into()],
        nat: SignalMapping::Independent,
    }
}

fn codex_thread() -> AgentThread {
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
            options: vec![AgentSettingValue { key: "approval".into(), value: "never".into() }],
        },
        status: AgentStatus {
            current: Some(item("item_2", ItemKind::Command, ItemState::Running, "cargo test")),
            ..status(ThreadState::Running)
        },
        in_terminal: false,
        capabilities: vec![
            AgentCapability::Rename,
            AgentCapability::Fork,
            AgentCapability::Compact,
            AgentCapability::Review,
            AgentCapability::Revert,
            AgentCapability::Images,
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

fn claude_thread() -> AgentThread {
    AgentThread {
        provider: "claude".into(),
        id: "f3a9".into(),
        title: "Plan the release".into(),
        cwd: Some("/Users/ann/app".into()),
        updated_at: 1_700_000_050,
        app_path: Some("/Applications/Claude.app".into()),
        read_only: false,
        settings: AgentSettings {
            model: Some("opus".into()),
            effort: None,
            options: vec![AgentSettingValue { key: "permission_mode".into(), value: "acceptEdits".into() }],
        },
        status: AgentStatus { text: Some("Rate limited".into()), ..status(ThreadState::Failed) },
        in_terminal: false,
        capabilities: vec![AgentCapability::TakeOver, AgentCapability::Unqueue],
        config_options: vec![AgentConfigOption {
            id: "permission_mode".into(),
            role: AgentOptionRole::Permissions,
            label: None,
            choices: vec![
                AgentOptionChoice { id: "manual".into(), name: "Manual".into(), detail: None },
                AgentOptionChoice { id: "acceptEdits".into(), name: "Accept edits".into(), detail: None },
                AgentOptionChoice { id: "plan".into(), name: "Plan".into(), detail: None },
                AgentOptionChoice { id: "auto".into(), name: "Auto".into(), detail: None },
            ],
            default_value: Some("manual".into()),
        }],
    }
}

/// A codex thread waiting on a command and a form, then a claude thread reset with the rest of the item kinds and
/// the optional fields set.
fn thread_updates() -> [ControlResponse; 2] {
    let question = AgentQuestion {
        kind: FieldKind::Choice,
        header: "Target".into(),
        text: "Which target?".into(),
        options: vec![AgentChoice { label: "Debug".into(), value: "debug".into(), detail: None, preview: None }],
        multiple: false,
        other: true,
        secret: false,
        required: true,
        preset: None,
        min: None,
        max: None,
        detail: None,
    };
    let form = AgentRequest {
        id: "req_3".into(),
        kind: RequestKind::Question,
        item_id: None,
        text: "Which target?".into(),
        detail: None,
        targets: vec![],
        rule: None,
        decisions: vec![Decision::Allow, Decision::Cancel],
        questions: vec![question.clone()],
        deadline: None,
    };
    let codex = ControlResponse::Agent(AgentEvent::ThreadUpdate {
        thread: AgentThread {
            app_path: None,
            settings: AgentSettings {
                model: Some("gpt-5".into()),
                effort: Some("high".into()),
                options: vec![
                    AgentSettingValue { key: "tier".into(), value: "fast".into() },
                    AgentSettingValue { key: "approval".into(), value: "on-request".into() },
                ],
            },
            status: AgentStatus {
                requests: vec![
                    AgentRequest {
                        id: "call_1".into(),
                        kind: RequestKind::Command,
                        item_id: Some("item_4".into()),
                        text: "rm -rf build".into(),
                        detail: None,
                        targets: vec!["/tmp/build".into()],
                        rule: None,
                        decisions: vec![Decision::Allow, Decision::AllowSession, Decision::Deny],
                        questions: vec![],
                        deadline: None,
                    },
                    form.clone(),
                ],
                usage: Some(AgentUsage { used: 1_200, window: Some(200_000) }),
                goal: Some(AgentGoal { objective: "Ship".into(), status: "active".into(), tokens_used: 10, token_budget: None }),
                ..status(ThreadState::Waiting)
            },
            ..codex_thread()
        },
        reset: false,
        items: vec![
            item("u", ItemKind::User, ItemState::Done, "hi"),
            item("a", ItemKind::Assistant, ItemState::Done, "done"),
            item("r", ItemKind::Reasoning, ItemState::Running, "checking"),
            AgentItem {
                detail: Some("/tmp".into()),
                output: Some("ok".into()),
                exit_code: Some(0),
                ..item("c", ItemKind::Command, ItemState::Done, "swift test")
            },
            AgentItem {
                files: vec!["App.swift".into()],
                images: vec!["/tmp/a.png".into()],
                ..item("e", ItemKind::Edit, ItemState::Done, "Edit")
            },
            AgentItem {
                todos: vec![AgentTodo { text: "Build".into(), state: ItemState::Done }],
                ..item("p", ItemKind::Todo, ItemState::Done, "Plan")
            },
        ],
    });
    let edit = AgentRequest {
        id: "toolu_1".into(),
        kind: RequestKind::Edit,
        item_id: Some("e2".into()),
        text: "Edit App.swift".into(),
        detail: Some("/Users/ann/app".into()),
        targets: vec!["App.swift".into()],
        rule: Some("Edit(App.swift)".into()),
        decisions: vec![Decision::Allow, Decision::AllowAlways, Decision::Deny],
        questions: vec![],
        deadline: Some(1_700_000_060_000),
    };
    let release = AgentChoice {
        label: "Release".into(),
        value: "release".into(),
        detail: Some("Optimized".into()),
        preview: Some("swift build -c release".into()),
    };
    let retries = AgentQuestion {
        kind: FieldKind::Number,
        header: "Retries".into(),
        text: "How many?".into(),
        options: vec![],
        multiple: false,
        other: false,
        secret: false,
        required: false,
        preset: Some("3".into()),
        min: Some(0.0),
        max: Some(10.0),
        detail: Some("0 to 10".into()),
    };
    let claude = ControlResponse::Agent(AgentEvent::ThreadUpdate {
        thread: AgentThread {
            status: AgentStatus {
                requests: vec![
                    edit,
                    AgentRequest {
                        questions: vec![AgentQuestion { options: [question.options, vec![release]].concat(), ..question }, retries],
                        ..form
                    },
                ],
                usage: Some(AgentUsage { used: 52_000, window: None }),
                goal: Some(AgentGoal {
                    objective: "Release 1.0".into(),
                    status: "paused".into(),
                    tokens_used: 52_000,
                    token_budget: Some(200_000),
                }),
                elsewhere: true,
                queued: vec![
                    QueuedPrompt { id: "q_1".into(), text: "Then run the tests".into(), failure: None },
                    QueuedPrompt { id: "q_2".into(), text: "And tag it".into(), failure: Some(Failure::ReadOnly {}) },
                ],
                ..status(ThreadState::Waiting)
            },
            ..claude_thread()
        },
        reset: true,
        items: vec![
            item("l", ItemKind::Plan, ItemState::Pending, "1. Build\n2. Test"),
            AgentItem {
                todos: vec![
                    AgentTodo { text: "Build".into(), state: ItemState::Done },
                    AgentTodo { text: "Test".into(), state: ItemState::Running },
                ],
                ..item("p", ItemKind::Todo, ItemState::Running, "Plan")
            },
            AgentItem { output: Some("timed out".into()), ..item("t", ItemKind::Tool, ItemState::Failed, "web_search") },
            item("d", ItemKind::Command, ItemState::Denied, "rm -rf /"),
            item("n", ItemKind::Notice, ItemState::Done, "Model changed to opus"),
            item("k", ItemKind::Compaction, ItemState::Done, "Context compacted"),
        ],
    });
    [codex, claude]
}

fn failures() -> Vec<Failure> {
    vec![
        Failure::Accessibility {},
        Failure::ScreenRecording {},
        Failure::AudioRecording {},
        Failure::VirtualDisplay {},
        Failure::UnsupportedCodecs {},
        Failure::ScreenLocked {},
        Failure::NoMenuBar {},
        Failure::Changed {},
        Failure::NotInDock {},
        Failure::NotResponding {},
        Failure::NoWindow {},
        Failure::WindowGone {},
        Failure::WindowUnreachable {},
        Failure::CannotMove {},
        Failure::NoCloseButton {},
        Failure::StillOpen {},
        Failure::OpenFailed { detail: "The application can’t be opened.".into() },
        Failure::UnknownProvider { provider: "gemini".into() },
        Failure::ThreadNotFound {},
        Failure::AppNotInstalled { app: "ChatGPT".into() },
        Failure::Other { detail: "plugin crashed".into() },
        Failure::ReadOnly {},
        Failure::RequestGone {},
        Failure::EndedAtHost {},
    ]
}

const SIMULATOR: &str = "6A1C2E0B-5D7F-4E8A-9B3C-2F1D0E4A7C9B";

fn simulators_requests() -> Vec<SimulatorsRequest> {
    use SimulatorControl::*;
    let control = |control| SimulatorsRequest::Control { udid: SIMULATOR.into(), control };
    vec![SimulatorsRequest::List {}, control(Boot), control(Rotate), control(ShutDown), control(FoldOpen)]
}

/// The body last, which `blobs` carries.
fn simulators_responses() -> Vec<SimulatorsResponse> {
    vec![
        SimulatorsResponse::Listed { simulators: vec![], shown: None },
        SimulatorsResponse::Listed {
            simulators: vec![
                SimulatorInfo {
                    udid: SIMULATOR.into(),
                    name: "iPhone 18 Pro".into(),
                    system: "iOS 27.2".into(),
                    is_booted: true,
                    on: vec![SimulatorControl::Record, SimulatorControl::Appearance],
                },
                SimulatorInfo {
                    udid: "0F3A9C52-7B1E-4D2A-8C6F-5E9B1A2D3C4E".into(),
                    name: "iPhone 17".into(),
                    system: "iOS 27.2".into(),
                    is_booted: false,
                    on: vec![],
                },
            ],
            shown: Some(SIMULATOR.into()),
        },
        SimulatorsResponse::Failed { failure: Failure::Changed {} },
        SimulatorsResponse::Saved { file: "iPhone 18 Pro.png".into() },
        SimulatorsResponse::Body {
            udid: SIMULATOR.into(),
            screen: FramedScreen {
                x: 47,
                y: 47,
                width: 1060,
                height: 2304,
                top_left: 82,
                top_right: 82,
                bottom_right: 82,
                bottom_left: 0,
            },
            png: vec![0x89, 0x50],
        },
    ]
}

fn inputs() -> Vec<InputEvent> {
    vec![
        // The left button.
        InputEvent::Pointer { x: 0.25, y: 1.0, buttons: 1 },
        // Files.
        InputEvent::Pointer { x: 0.5, y: 0.75, buttons: 0b1000 },
        InputEvent::Scroll { x: 0.5, y: 0.5, dx: 0.0, dy: -0.125, phase: ScrollPhase::Changed },
        InputEvent::Scroll { x: 0.5, y: 0.5, dx: 0.0, dy: 0.5, phase: ScrollPhase::MomentumBegan },
        InputEvent::Magnify { x: 0.5, y: 0.5, amount: -0.5, phase: MagnifyPhase::Ended },
        // Return.
        InputEvent::Key { keysym: 0xFF0D, down: false },
        InputEvent::Touch { x: 0.25, y: 0.75, finger: 1, phase: TouchPhase::Moved },
    ]
}

fn blobs() -> Vec<Blob> {
    vec![
        Blob::AppIcon { path: "/System/Applications/Notes.app".into(), png: vec![0x89, 0x50, 0x4E, 0x47] },
        Blob::WindowThumbnail { id: 4242, jpeg: vec![0xFF, 0xD8] },
        Blob::Preview { jpeg: vec![] },
        Blob::TouchBarPreview { title: "新标签页".into(), jpeg: vec![0xFF] },
        Blob::AgentImage { path: "/tmp/a.png".into(), data: vec![0x89, 0x50] },
        Blob::Cursor { png: vec![0x89, 0x50] },
        Blob::Porthole { id: "simulators".into(), message: simulators_responses().pop().unwrap().encode() },
    ]
}

fn tunnels() -> Vec<TunnelMessage> {
    vec![
        // lockdownd's port on the device.
        TunnelMessage::Open { stream: 1, port: 62078 },
        TunnelMessage::Data { stream: 1, bytes: b"<?xml".to_vec() },
        TunnelMessage::Close { stream: 1 },
    ]
}

fn files() -> Vec<FileMessage> {
    vec![
        FileMessage::Offer { transfer: 1, size: 1024, is_folder: false, to_downloads: true, name: "a.txt".into() },
        FileMessage::Offer { transfer: 2, size: 4096, is_folder: true, to_downloads: false, name: "照片".into() },
        FileMessage::Data { transfer: 1, bytes: b"pair".to_vec() },
        FileMessage::End { transfer: 1 },
        FileMessage::Cancel { transfer: 2 },
        FileMessage::Took { transfer: 1, bytes: 65536 },
        FileMessage::Kept { transfer: 1, name: "a 2.txt".into() },
        FileMessage::Ask { transfer: HOST_TRANSFERS },
    ]
}

/// A keyframe, with its parameter set before its picture, then the picture after it.
fn video_packets() -> [Vec<u8>; 2] {
    let units = |units: &[&[u8]]| -> Vec<u8> {
        units.iter().flat_map(|unit| [&(unit.len() as u32).to_be_bytes()[..], unit].concat()).collect()
    };
    [
        [
            VideoHeader { keyframe: true, sequence: 0x0A0B_0C0D, sent_at: 0x0102_0304_0506_0708 }.encode(),
            units(&[&[0x40, 0x01, 0x0C], &[0x26, 0x01, 0xAF, 0x09]]),
        ]
        .concat(),
        [VideoHeader { keyframe: false, sequence: 0x0A0B_0C0E, sent_at: 42 }.encode(), units(&[&[0x02, 0x01, 0xD0]])]
            .concat(),
    ]
}

fn report() -> ReceiverReport {
    ReceiverReport {
        bytes: Integer(120_000),
        milliseconds: Integer(250),
        queue_delay: Integer(4),
        capacity: Some(Integer(180_000_000)),
    }
}

fn size(width: i64, height: i64) -> DisplaySize {
    DisplaySize { width: Integer(width), height: Integer(height) }
}

fn path(indices: &[i64]) -> Vec<Integer> {
    indices.iter().copied().map(Integer).collect()
}

fn menu_item(title: &str) -> MenuItem {
    MenuItem { title: title.into(), is_enabled: true, mark: None, shortcut: None, submenu: None, icon: None }
}

fn item(id: &str, kind: ItemKind, state: ItemState, text: &str) -> AgentItem {
    AgentItem {
        id: id.into(),
        kind,
        state,
        text: text.into(),
        detail: None,
        output: None,
        files: vec![],
        images: vec![],
        exit_code: None,
        todos: vec![],
    }
}

fn status(state: ThreadState) -> AgentStatus {
    AgentStatus {
        state,
        current: None,
        text: None,
        requests: vec![],
        usage: None,
        goal: None,
        elsewhere: false,
        queued: vec![],
    }
}

/// Fails unless `examples`, encoded, hold every case of `T`: each starts as a one-entry map from its case's index.
fn assert_every_case<T: DeserializeOwned>(examples: impl Iterator<Item = Vec<u8>>) {
    let seen: BTreeSet<u8> = examples
        .map(|bytes| match bytes.as_slice() {
            [0xA1, index @ 0..=0x17, ..] | [0xA1, 0x18, index, ..] => *index,
            _ => panic!("vectors: {bytes:02x?} is not one case of an enum"),
        })
        .collect();
    let missing: Vec<_> = cases::<T>()
        .iter()
        .enumerate()
        .filter(|(index, _)| !seen.contains(&(*index as u8)))
        .map(|(_, name)| *name)
        .collect();
    assert!(missing.is_empty(), "vectors: no example of {} {missing:?}", std::any::type_name::<T>());
}

/// The names of `T`'s cases in declaration order, which is their order on the wire: what a derived `Deserialize` hands
/// the deserializer as it asks for an enum.
fn cases<T: DeserializeOwned>() -> &'static [&'static str] {
    struct Cases<'a>(&'a mut &'static [&'static str]);

    impl<'de> serde::Deserializer<'de> for Cases<'_> {
        type Error = serde::de::value::Error;

        fn deserialize_enum<V: Visitor<'de>>(
            self,
            _name: &'static str,
            variants: &'static [&'static str],
            _visitor: V,
        ) -> Result<V::Value, Self::Error> {
            *self.0 = variants;
            Err(serde::de::Error::custom("only the case names were wanted"))
        }

        fn deserialize_any<V: Visitor<'de>>(self, _visitor: V) -> Result<V::Value, Self::Error> {
            Err(serde::de::Error::custom("not an enum"))
        }

        serde::forward_to_deserialize_any! {
            bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf option unit unit_struct
            newtype_struct seq tuple tuple_struct map struct identifier ignored_any
        }
    }

    let mut names: &'static [&'static str] = &[];
    let _ = T::deserialize(Cases(&mut names));
    names
}

fn load() -> Value {
    let text = std::fs::read_to_string(VECTORS)
        .unwrap_or_else(|error| panic!("vectors file {VECTORS} is required: {error}"));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("vectors file is not JSON: {error}"))
}

fn field<'a>(value: &'a Value, name: &str) -> &'a Value {
    value.get(name).unwrap_or_else(|| panic!("vectors: missing field `{name}`"))
}

fn entries<'a>(value: &'a Value, name: &str) -> &'a [Value] {
    field(value, name).as_array().unwrap_or_else(|| panic!("vectors: `{name}` is not an array"))
}

fn text<'a>(value: &'a Value, name: &str) -> &'a str {
    field(value, name).as_str().unwrap_or_else(|| panic!("vectors: `{name}` is not a string"))
}

fn hex_field(value: &Value, name: &str) -> Vec<u8> {
    hex::decode(text(value, name)).unwrap_or_else(|error| panic!("vectors: `{name}` is not hex: {error}"))
}
