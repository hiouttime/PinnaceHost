//! All control samples from v0.1.6:Protocol/vectors/v1.json and their current equivalents.
//! An omitted current field means both encoders write identical bytes.
use pinnace_ffi::codec::*;
use serde::Deserialize;

#[derive(Deserialize)]
struct Vectors {
    request: Vec<Sample>,
    response: Vec<Sample>,
}

#[derive(Deserialize)]
struct Sample {
    legacy: String,
    current: Option<String>,
}

impl Sample {
    fn payloads(&self) -> (Vec<u8>, Vec<u8>) {
        let current = self.current.as_ref().unwrap_or(&self.legacy);
        (hex::decode(&self.legacy).unwrap(), hex::decode(current).unwrap())
    }
}

fn vectors() -> Vectors {
    serde_json::from_str(include_str!("../../../Protocol/vectors/legacy-0.1.6.json")).unwrap()
}

#[test]
fn legacy_requests_keep_their_meaning() {
    let requests = vectors().request;
    assert_eq!(requests.len(), 41);
    let mut stream = None;
    for sample in requests {
        let (old, current) = sample.payloads();
        let expected = decode_request(current).unwrap();
        let actual = decode_legacy_request(old, stream);
        assert_eq!(actual.as_ref(), Some(&expected), "request {}", sample.legacy);
        match expected {
            ControlRequest::BeginSession { options, .. } => stream = Some(options.stream),
            ControlRequest::SetStream(update) => stream = Some(update),
            _ => {}
        }
    }
}

#[test]
fn legacy_replies_match_the_old_encoder() {
    let responses = vectors().response;
    assert_eq!(responses.len(), 23);
    for sample in responses {
        let (old, current) = sample.payloads();
        let response = decode_response(current).unwrap();
        assert_eq!(encode_legacy_response(response), Some(old), "response {}", sample.legacy);
    }
}

#[test]
fn the_same_bytes_can_mean_different_actions() {
    // A provider name in a legacy fetchThreads is text to put on the clipboard today.
    let both = hex::decode("a1181da10065636f646578").unwrap();
    assert_eq!(decode_request(both.clone()), Some(ControlRequest::SetPasteboard { text: "codex".into() }));
    assert_eq!(decode_legacy_request(both, None), Some(ControlRequest::FetchThreads { provider: Some("codex".into()) }));
    assert_eq!(encode_legacy_response(ControlResponse::Pasteboard { text: "private".into() }), None);
    let leave = ControlRequest::Leave {};
    assert!(decode_legacy_request(leave.encode(), None).is_none());
    assert_eq!(decode_legacy_request(hex::decode("a1182ca0").unwrap(), None), Some(leave));
}

#[test]
fn malformed_or_out_of_context_requests_are_rejected() {
    for payload in [
        "a1182da0",       // Unknown case.
        "a1181fa0",       // Missing provider and thread id.
        "a10aa10001",     // No session for this bitrate change.
        "a110a200010180", // A menu path must start with its menu index.
        "a107a0f5",       // Trailing data.
        "a10fa200010002", // Repeated key.
        "a11807a0",       // Non-minimal case index.
        "a10fa10001",     // Missing menu index.
        "a107a10001",     // Extra field.
    ] {
        assert!(decode_legacy_request(hex::decode(payload).unwrap(), None).is_none(), "{payload}");
    }
}

#[test]
fn menu_paths_touch_bar_and_unlocked_state() {
    let decode = |s| decode_legacy_request(hex::decode(s).unwrap(), None).unwrap();
    let encode = |r| hex::encode(encode_legacy_response(r).unwrap());
    assert_eq!(encode(ControlResponse::ScreenLock { user: None }), "a1181da0");
    let source = MenuSource::Bar { pid: 42, index: Integer(3) };
    assert_eq!(decode("a10fa200182a0103"), ControlRequest::FetchMenu { source: source.clone() });
    assert_eq!(
        decode("a110a200182a0183030102"),
        ControlRequest::PressMenuItem { source: source.clone(), item: vec![Integer(1), Integer(2)] }
    );
    assert_eq!(encode(ControlResponse::Menu { source, items: vec![] }), "a10fa300182a01030280");
    assert_eq!(
        decode("a112a200182a018101"),
        ControlRequest::TouchBarItem { pid: 42, path: vec![Integer(1)], action: TouchBarAction::Press {} }
    );
}
