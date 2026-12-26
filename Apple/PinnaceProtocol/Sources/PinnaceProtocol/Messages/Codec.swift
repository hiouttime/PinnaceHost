// The messages, the models they carry, and their encoding are the Rust core's (Host/Core/protocol/src/codec), the one
// implementation every app shares: a message or payload writes itself with `encode()`, and `decodeRequest`,
// `decodeResponse` and their counterparts read one, nil for what `Host/Protocol/v1.md` doesn't have. Whoever imports
// this package sees them as its own.
@_exported import PinnaceCore
