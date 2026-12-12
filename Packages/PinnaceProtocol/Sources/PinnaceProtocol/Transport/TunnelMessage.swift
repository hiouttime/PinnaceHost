import Foundation
import PinnaceCore

extension TunnelMessage {
  /// The payload a tunnel frame carries, `[stream: u32][op: u8][body]` (`Host/Protocol/v1.md`, section 8).
  public func encode() -> Data { encodeTunnel(message: self) }

  /// Reads a tunnel frame, failing on an unknown op or a body of another length than its op's.
  public init(_ payload: Data) throws(WireError) {
    guard let message = decodeTunnel(payload: payload) else { throw .malformed(.tunnel) }
    self = message
  }

  /// The most bytes one `data` carries.
  public static let maxData = 16 << 10
}
