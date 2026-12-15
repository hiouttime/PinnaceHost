import CoreMedia
import Foundation
import OSLog
import PinnaceHostKit
import PinnaceProtocol
import VideoToolbox

nonisolated private let log = Logger.host("Camera")

/// The phone's camera on the Mac: decodes the pictures of the one session that has it into the camera extension's
/// sink. The newest session to start takes the camera over. Its phone is asked for pictures only while apps read the
/// camera, and for none once they stop or another session takes it over. Confined to its own queue; its methods may be
/// called from any.
nonisolated final class CameraFeed: @unchecked Sendable {
  static let shared = CameraFeed()
  /// What the host asks of a phone's camera: the size apps see “Pinnace Camera” at.
  static let want = CameraWant(
    size: DisplaySize(width: CameraSink.width, height: CameraSink.height), fps: 30, codecs: [.hevc])

  private let queue = DispatchQueue(label: "PinnaceHost.camera", qos: .userInteractive)
  private var owner: Owner?
  private var sink: CameraSink?
  private var decoder: CameraDecoder?
  /// Set while the owner's phone is asked for pictures.
  private var asked = false
  /// Set once a keyframe was asked for, until one comes, so a run of pictures that can't be decoded asks only once.
  private var askedForKeyframe = false

  private struct Owner {
    let id: UUID
    let requestKeyframe: @Sendable () -> Void
    let want: @Sendable (CameraWant?) -> Void
  }

  /// Gives the camera to session `id`, if the extension's camera is among the Mac's. `requestKeyframe` runs when a
  /// picture can't be decoded; `want` asks the session's phone for the camera's pictures, or for none.
  func claim(
    _ id: UUID, requestKeyframe: @escaping @Sendable () -> Void, want: @escaping @Sendable (CameraWant?) -> Void
  ) {
    queue.async { [self] in
      guard let sink = sink ?? CameraSink(queue: queue, inUseChanged: { [weak self] in self?.update() }) else {
        log.notice("No camera to give session \(id.uuidString, privacy: .public): the extension's isn't on the Mac")
        return
      }
      if asked { owner?.want(nil) }
      owner = Owner(id: id, requestKeyframe: requestKeyframe, want: want)
      self.sink = sink
      asked = false
      askedForKeyframe = false
      decoder?.invalidate()
      decoder = CameraDecoder(
        output: { [weak self] image in
          // Handed over whole: the decoder doesn't touch a picture once it gave it out.
          nonisolated(unsafe) let image = image
          self?.queue.async { [weak self] in self?.write(image, from: id) }
        },
        failure: { [weak self] in self?.queue.async { [weak self] in self?.failed(from: id) } })
      log.info("Session \(id.uuidString, privacy: .public) has the camera")
      update()
    }
  }

  /// Decodes a picture from session `id`'s phone, dropped unless that session has the camera, as one that was taken
  /// over may still send a few.
  func decode(_ packet: VideoPacket, from id: UUID) {
    queue.async { [self] in
      guard owner?.id == id, let decoder else { return }
      if packet.keyframe { askedForKeyframe = false }
      if !decoder.decode(packet) { failed(from: id) }
    }
  }

  /// Session `id` ended: the camera shows its placeholder again, if that session had it.
  func leave(_ id: UUID) {
    queue.async { [self] in
      guard owner?.id == id else { return }
      log.info("Session \(id.uuidString, privacy: .public) no longer has the camera")
      owner = nil
      asked = false
      decoder?.invalidate()
      decoder = nil
      sink = nil
    }
  }

  /// Asks the owner's phone for pictures once apps start reading the camera, and for none once they all stop.
  private func update() {
    guard let owner, let sink, sink.inUse != asked else { return }
    asked.toggle()
    log.info("Apps \(self.asked ? "started" : "stopped", privacy: .public) reading the camera")
    // Pictures after a new ask start with a keyframe; any still coming from before go nowhere.
    decoder?.waitForKeyframe()
    owner.want(asked ? Self.want : nil)
  }

  private func write(_ image: CVPixelBuffer, from id: UUID) {
    guard owner?.id == id else { return }
    sink?.write(image)
  }

  private func failed(from id: UUID) {
    guard let owner, owner.id == id else { return }
    decoder?.waitForKeyframe()
    guard !askedForKeyframe else { return }
    askedForKeyframe = true
    owner.requestKeyframe()
  }
}

/// Decodes the phone's HEVC camera pictures, one packet at a time, as the phone decodes the Mac's screen. Confined to
/// the feed's queue.
nonisolated private final class CameraDecoder {
  private var parameterSets: [UInt8: Data] = [:]
  private var session: VTDecompressionSession?
  private var format: CMVideoFormatDescription?
  /// Set after a picture couldn't be decoded: the pictures after it refer to it, so they wait for the next keyframe.
  private var waitsForKeyframe = true
  private let output: @Sendable (CVPixelBuffer) -> Void
  private let failure: @Sendable () -> Void

  /// `output` and `failure` run on a VideoToolbox thread.
  init(output: @escaping @Sendable (CVPixelBuffer) -> Void, failure: @escaping @Sendable () -> Void) {
    self.output = output
    self.failure = failure
  }

  /// Decodes one picture. Returns false when the stream needs a keyframe to go on.
  func decode(_ packet: VideoPacket) -> Bool {
    guard packet.keyframe || !waitsForKeyframe else { return true }
    let units = packet.units
    for unit in units {
      let type = (unit.first! >> 1) & 0x3F
      // VPS, SPS, PPS: a change, after the phone turned, needs a new decoder.
      if (32...34).contains(type), parameterSets[type] != unit {
        parameterSets[type] = unit
        invalidate()
      }
    }
    let pictures = units.filter { ($0.first! >> 1) & 0x3F < 32 }
    guard !pictures.isEmpty else { return true }
    var sample = Data(capacity: pictures.reduce(0) { $0 + 4 + $1.count })
    pictures.forEach { unit in
      withUnsafeBytes(of: UInt32(unit.count).bigEndian) { sample.append(contentsOf: $0) }
      sample.append(unit)
    }
    guard let session = session ?? makeSession(), let format,
      let block = try? CMBlockBuffer(length: sample.count),
      (try? sample.withUnsafeBytes { try block.replaceDataBytes(with: $0) }) != nil,
      let buffer = try? CMSampleBuffer(
        dataBuffer: block, formatDescription: format, numSamples: 1, sampleTimings: [], sampleSizes: [sample.count])
    else {
      waitsForKeyframe = true
      return false
    }
    let output = output
    let failure = failure
    let status = VTDecompressionSessionDecodeFrame(
      session, sampleBuffer: buffer, flags: [._EnableAsynchronousDecompression, ._1xRealTimePlayback], infoFlagsOut: nil
    ) { status, _, image, _, _ in
      guard status == noErr, let image else {
        log.error("Decoding the camera failed: \(status)")
        return failure()
      }
      output(image)
    }
    if status == kVTInvalidSessionErr { invalidate() }
    waitsForKeyframe = status != noErr
    return status == noErr
  }

  /// Skips pictures until the next keyframe, after one failed to decode.
  func waitForKeyframe() {
    waitsForKeyframe = true
  }

  func invalidate() {
    session.map(VTDecompressionSessionInvalidate)
    session = nil
    format = nil
  }

  private func makeSession() -> VTDecompressionSession? {
    guard let vps = parameterSets[32], let sps = parameterSets[33], let pps = parameterSets[34] else { return nil }
    var format: CMVideoFormatDescription?
    let described = vps.withUnsafeBytes { vps in
      sps.withUnsafeBytes { sps in
        pps.withUnsafeBytes { pps in
          CMVideoFormatDescriptionCreateFromHEVCParameterSets(
            allocator: nil, parameterSetCount: 3,
            parameterSetPointers: [vps, sps, pps].map { $0.bindMemory(to: UInt8.self).baseAddress! },
            parameterSetSizes: [vps.count, sps.count, pps.count], nalUnitHeaderLength: 4, extensions: nil,
            formatDescriptionOut: &format)
        }
      }
    }
    guard described == noErr, let format else {
      log.error("Camera HEVC format description failed: \(described)")
      return nil
    }
    // The sink's own format, so scaling into it is all that is left.
    let attributes = [
      kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
      kCVPixelBufferIOSurfacePropertiesKey: [String: Any](),
    ] as CFDictionary
    var session: VTDecompressionSession?
    let created = VTDecompressionSessionCreate(
      allocator: nil, formatDescription: format, decoderSpecification: nil, imageBufferAttributes: attributes,
      outputCallback: nil, decompressionSessionOut: &session)
    guard created == noErr, let session else {
      log.error("Camera VTDecompressionSessionCreate failed: \(created)")
      return nil
    }
    let dimensions = CMVideoFormatDescriptionGetDimensions(format)
    log.info("Decoding the camera at \(dimensions.width)x\(dimensions.height)")
    self.format = format
    self.session = session
    return session
  }
}
