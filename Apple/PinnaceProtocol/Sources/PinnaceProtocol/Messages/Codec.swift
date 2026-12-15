// The messages, the models they carry, and their encoding are the Rust core's (Host/Core/ffi/src/codec), the one
// implementation every app shares: a message or payload writes itself with `encode()`, and `decodeRequest`,
// `decodeResponse` and their counterparts read one, nil for what `Host/Protocol/v1.md` doesn't have. Whoever imports
// this package sees them as its own.
import Foundation
@_exported import PinnaceCore

/// Each host connection chooses its layout before the first reply. Both layouts have the same
/// preamble, and some requests have the same bytes but completely different meanings.
public struct HostControlCodec: Sendable {
  private let legacy: Bool
  private var stream: StreamOptions?

  public init(legacy: Bool) {
    self.legacy = legacy
  }

  public mutating func decode(_ payload: Data) -> ControlRequest? {
    guard legacy else { return decodeRequest(payload: payload) }
    guard let request = decodeLegacyRequest(payload: payload, stream: stream) else { return nil }
    // A legacy update changes one setting at a time. Keep the rest for this connection only.
    switch request {
    case .beginSession(let options, _): stream = options.stream
    case .setStream(let options): stream = options
    default: break
    }
    return request
  }

  /// A legacy phone has no clipboard message.
  public func encode(_ response: ControlResponse) -> Data? {
    legacy ? encodeLegacyResponse(response: response) : response.encode()
  }

  /// A legacy phone does not know the cursor blob type.
  public func encode(_ blob: Blob) -> Data? {
    if legacy, case .cursor = blob { return nil }
    return blob.encode()
  }
}
