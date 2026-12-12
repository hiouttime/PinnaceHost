//! The wire format of the apps' messages, from `Host/Protocol/v1.md`: CBOR control messages, binary input events,
//! attachments, video packets and receiver reports, and the pairing code's arithmetic. The core frames payloads and
//! carries them; this reads and writes what is inside, the same way for every app, which calls it through UniFFI.
//! A decoder answers `None` for a payload that isn't exactly what the spec allows, which is a protocol error.

pub mod cbor;
pub mod messages;
pub mod pairing;
pub mod payloads;

pub use messages::*;
pub use pairing::*;
pub use payloads::*;

/// The CBOR of a control frame from the client. The core frames it, deflating it when big. Every message the types
/// can hold has an encoding: the profile leaves out only what they don't derive.
#[uniffi::export]
pub fn encode_request(request: ControlRequest) -> Vec<u8> {
    cbor::to_vec(&request).expect("a message the profile holds")
}

/// A client's control message, or `None` for one the spec doesn't have, or with a field it doesn't.
#[uniffi::export]
pub fn decode_request(payload: Vec<u8>) -> Option<ControlRequest> {
    cbor::from_slice(&payload).ok()
}

#[uniffi::export]
pub fn encode_response(response: ControlResponse) -> Vec<u8> {
    cbor::to_vec(&response).expect("a message the profile holds")
}

#[uniffi::export]
pub fn decode_response(payload: Vec<u8>) -> Option<ControlResponse> {
    cbor::from_slice(&payload).ok()
}

#[uniffi::export]
pub fn encode_input(event: InputEvent) -> Vec<u8> {
    event.encode()
}

#[uniffi::export]
pub fn decode_input(payload: Vec<u8>) -> Option<InputEvent> {
    InputEvent::decode(&payload)
}

#[uniffi::export]
pub fn encode_blob(blob: Blob) -> Vec<u8> {
    blob.encode()
}

#[uniffi::export]
pub fn decode_blob(payload: Vec<u8>) -> Option<Blob> {
    Blob::decode(&payload)
}

#[uniffi::export]
pub fn encode_video_header(header: VideoHeader) -> Vec<u8> {
    header.encode()
}

#[uniffi::export]
pub fn decode_video_header(header: Vec<u8>) -> Option<VideoHeader> {
    VideoHeader::decode(&header)
}

#[uniffi::export]
pub fn encode_receiver_report(report: ReceiverReport) -> Vec<u8> {
    report.encode()
}

#[uniffi::export]
pub fn decode_receiver_report(payload: Vec<u8>) -> Option<ReceiverReport> {
    ReceiverReport::decode(&payload)
}

#[uniffi::export]
pub fn encode_tunnel(message: TunnelMessage) -> Vec<u8> {
    message.encode()
}

#[uniffi::export]
pub fn decode_tunnel(payload: Vec<u8>) -> Option<TunnelMessage> {
    TunnelMessage::decode(&payload)
}
