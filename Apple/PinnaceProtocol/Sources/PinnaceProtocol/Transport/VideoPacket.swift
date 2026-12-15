import Foundation
import PinnaceCore

/// One encoded picture: `[flags: u8][sequence: u32 BE][sentAt: u64 BE][NAL units, each after its u32 BE length]`. A
/// keyframe carries its parameter sets before its picture. The core reads and writes the header; the units are checked
/// here, as a picture's bytes are copied one at a time on their way across to the core and back.
public struct VideoPacket: Equatable, Sendable {
  public var keyframe: Bool
  /// 0 for the first packet a sender sends and one more for each after it, wrapping; the camera starts again at 0 at
  /// each `CaptureWanted` that asks for it. Over QUIC, where each packet takes its own stream, it is how the receiver
  /// puts them back in order.
  public var sequence: UInt32
  /// The sender's clock when the picture left the encoder, in microseconds; the two ends' clocks need not agree.
  public var sentAt: UInt64
  /// The NAL units, each after its u32 length, as on the wire.
  public var nalUnits: Data

  public init(keyframe: Bool, sequence: UInt32, sentAt: UInt64, nalUnits: Data) {
    self.keyframe = keyframe
    self.sequence = sequence
    self.sentAt = sentAt
    self.nalUnits = nalUnits
  }

  /// Reads a packet, nil unless its flags are 0 or 1 and one or more NAL units, none empty, fill it exactly.
  public init?(_ payload: Data) {
    let nalUnits = Data(payload.dropFirst(Self.headerLength))
    guard let header = decodeVideoHeader(header: payload.prefix(Self.headerLength)),
          Self.unitRanges(in: nalUnits) != nil
    else { return nil }
    self.init(keyframe: header.keyframe, sequence: header.sequence, sentAt: header.sentAt, nalUnits: nalUnits)
  }

  public func encode() -> Data {
    VideoHeader(keyframe: keyframe, sequence: sequence, sentAt: sentAt).encode() + nalUnits
  }

  /// The NAL units without their lengths; none for units that don't parse, which no decoded packet holds.
  public var units: [Data] {
    (Self.unitRanges(in: nalUnits) ?? []).map { Data(nalUnits[$0]) }
  }

  private static let headerLength = Int(videoHeaderLen())

  /// Where each unit lies in `nalUnits`, past its length; nil unless one or more, none empty, fill it exactly.
  private static func unitRanges(in nalUnits: Data) -> [Range<Data.Index>]? {
    var ranges: [Range<Data.Index>] = []
    var index = nalUnits.startIndex
    repeat {
      guard nalUnits.endIndex - index >= 4 else { return nil }
      let start = index + 4
      let length = nalUnits[index..<start].reduce(0) { $0 << 8 | Int($1) }
      guard length > 0, length <= nalUnits.endIndex - start else { return nil }
      ranges.append(start..<(start + length))
      index = start + length
    } while index < nalUnits.endIndex
    return ranges
  }
}
