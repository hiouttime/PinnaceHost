import CoreMedia
import PinnaceCore
import Foundation

extension VideoPacket {
  /// The packet for a picture as VideoToolbox's HEVC encoder gave it, sequence 0 for the sender to number, sent now.
  /// A keyframe gets its parameter sets put before it.
  public init?(encoded sample: CMSampleBuffer) {
    guard let data = try? sample.dataBuffer?.dataBytes(), let format = sample.formatDescription else { return nil }
    let keyframe = sample.sampleAttachments.first?[.notSync] as? Bool != true
    var nalUnits = Data()
    if keyframe {
      var count = 0
      CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
        format, parameterSetIndex: 0, parameterSetPointerOut: nil, parameterSetSizeOut: nil,
        parameterSetCountOut: &count, nalUnitHeaderLengthOut: nil
      )
      for index in 0..<count {
        var pointer: UnsafePointer<UInt8>?
        var size = 0
        CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
          format, parameterSetIndex: index, parameterSetPointerOut: &pointer, parameterSetSizeOut: &size,
          parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil
        )
        guard let pointer else { continue }
        withUnsafeBytes(of: UInt32(size).bigEndian) { nalUnits.append(contentsOf: $0) }
        nalUnits.append(pointer, count: size)
      }
    }
    self.init(
      keyframe: keyframe, sequence: 0, sentAt: clock_gettime_nsec_np(CLOCK_UPTIME_RAW) / 1000, nalUnits: nalUnits.isEmpty ? data : nalUnits + data
    )
  }
}
