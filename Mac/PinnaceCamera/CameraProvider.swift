@preconcurrency import CoreMediaIO
import CoreVideo
import Foundation
import IOKit.audio
import OSLog

private let log = Logger(subsystem: Bundle.main.bundleIdentifier ?? "PinnaceCamera", category: "Camera")

/// What apps and the host know the camera by. The IDs are fixed: apps remember a camera by its device ID, and the host
/// finds the sink by it.
enum Camera {
  static let deviceID = UUID(uuidString: "59140CA3-A916-4205-95EB-53F99CD63506")!
  static let sourceID = UUID(uuidString: "36985D5E-51EF-4FC0-A83A-4C23A64B234F")!
  static let sinkID = UUID(uuidString: "8646886B-EC2A-4F65-B08E-98A040282D68")!
  static let width: Int32 = 1280
  static let height: Int32 = 720
  static let fps: Int32 = 30
  /// How long the source keeps the last frame the host wrote before it shows the placeholder.
  static let staleAfter: UInt64 = 500_000_000
  /// Whether apps read the source, for the host, which asks the phone for its camera only then: "1" while they do,
  /// else "0". The device's own running state can't tell, as the host's writing into the sink counts too.
  static let inUse = CMIOExtensionProperty(rawValue: "4cc_used_glob_0000")
  /// The color every frame is tagged with, the host's as well as the placeholder's. A frame's tags must match the
  /// stream's format exactly, or it can't be sent at all.
  static var color: NSDictionary {
    [
      kCVImageBufferYCbCrMatrixKey: kCVImageBufferYCbCrMatrix_ITU_R_709_2,
      kCVImageBufferColorPrimariesKey: kCVImageBufferColorPrimaries_ITU_R_709_2,
      kCVImageBufferTransferFunctionKey: kCVImageBufferTransferFunction_ITU_R_709_2,
    ]
  }
}

/// Lists the one camera. Every callback of the provider, its device and its streams comes on `queue`, as does the
/// device's own work, so their state needs no locks.
final class CameraProvider: NSObject, CMIOExtensionProviderSource, @unchecked Sendable {
  private(set) var provider: CMIOExtensionProvider!
  private var device: CameraDevice!

  init(queue: DispatchQueue) {
    super.init()
    provider = CMIOExtensionProvider(source: self, clientQueue: queue)
    device = CameraDevice(queue: queue)
    do {
      try provider.addDevice(device.device)
    } catch {
      fatalError("Couldn't add the camera: \(error)")
    }
  }

  func connect(to client: CMIOExtensionClient) throws {}

  func disconnect(from client: CMIOExtensionClient) {}

  var availableProperties: Set<CMIOExtensionProperty> { [.providerManufacturer] }

  func providerProperties(forProperties properties: Set<CMIOExtensionProperty>) throws
    -> CMIOExtensionProviderProperties
  {
    let values = CMIOExtensionProviderProperties(dictionary: [:])
    if properties.contains(.providerManufacturer) { values.manufacturer = "Pinnace" }
    return values
  }

  func setProviderProperties(_ providerProperties: CMIOExtensionProviderProperties) throws {}
}

/// The camera, with two streams: first the source apps read, then the sink the host writes the phone's frames into.
/// AVFoundation shows apps only a device's first stream, so the sink stays out of their way. The source passes on
/// each frame from the sink as it comes and draws a placeholder while none has come lately.
final class CameraDevice: NSObject, CMIOExtensionDeviceSource, @unchecked Sendable {
  private(set) var device: CMIOExtensionDevice!
  private var source: CameraStream!
  private var sink: CameraStream!
  private let queue: DispatchQueue
  private let format: CMVideoFormatDescription
  private let pool: CVPixelBufferPool
  /// Draws the placeholder while the source runs.
  private var timer: DispatchSourceTimer?
  /// The host writing into the sink, while it does.
  private var writer: CMIOExtensionClient?
  /// When the last frame from the sink came, in host time nanoseconds.
  private var lastFrame: UInt64 = 0
  private var placeholder = Placeholder(frameWidth: Int(Camera.width), frameHeight: Int(Camera.height))

  init(queue: DispatchQueue) {
    self.queue = queue
    var format: CMVideoFormatDescription?
    CMVideoFormatDescriptionCreate(
      allocator: kCFAllocatorDefault, codecType: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
      width: Camera.width, height: Camera.height, extensions: Camera.color, formatDescriptionOut: &format)
    self.format = format!
    var pool: CVPixelBufferPool?
    let attributes: NSDictionary = [
      kCVPixelBufferWidthKey: Camera.width,
      kCVPixelBufferHeightKey: Camera.height,
      kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
      kCVPixelBufferIOSurfacePropertiesKey: [:] as NSDictionary,
    ]
    CVPixelBufferPoolCreate(kCFAllocatorDefault, nil, attributes, &pool)
    self.pool = pool!
    super.init()
    device = CMIOExtensionDevice(
      localizedName: "Pinnace Camera", deviceID: Camera.deviceID, legacyDeviceID: nil,
      source: self)
    let frameDuration = CMTime(value: 1, timescale: Camera.fps)
    let streamFormat = CMIOExtensionStreamFormat(
      formatDescription: self.format, maxFrameDuration: frameDuration, minFrameDuration: frameDuration,
      validFrameDurations: nil)
    source = CameraStream(
      name: "Pinnace Camera", id: Camera.sourceID, direction: .source, format: streamFormat,
      onStart: { [weak self] _ in self?.startSource() }, onStop: { [weak self] in self?.stopSource() })
    sink = CameraStream(
      name: "Pinnace Camera Input", id: Camera.sinkID, direction: .sink, format: streamFormat,
      onStart: { [weak self] client in self?.startSink(client) }, onStop: { [weak self] in self?.writer = nil })
    do {
      try device.addStream(source.stream)
      try device.addStream(sink.stream)
    } catch {
      fatalError("Couldn't add the camera's streams: \(error)")
    }
  }

  var availableProperties: Set<CMIOExtensionProperty> { [.deviceTransportType, .deviceModel, Camera.inUse] }

  func deviceProperties(forProperties properties: Set<CMIOExtensionProperty>) throws -> CMIOExtensionDeviceProperties {
    let values = CMIOExtensionDeviceProperties(dictionary: [:])
    if properties.contains(.deviceTransportType) { values.transportType = kIOAudioDeviceTransportTypeVirtual }
    if properties.contains(.deviceModel) { values.model = "Pinnace" }
    if properties.contains(Camera.inUse) { values.setPropertyState(inUseState, forProperty: Camera.inUse) }
    return values
  }

  private var inUseState: CMIOExtensionPropertyState<AnyObject> {
    CMIOExtensionPropertyState(value: (timer != nil ? "1" : "0") as NSString)
  }

  func setDeviceProperties(_ deviceProperties: CMIOExtensionDeviceProperties) throws {}

  private func startSource() {
    log.info("An app started the camera")
    let timer = DispatchSource.makeTimerSource(flags: .strict, queue: queue)
    timer.schedule(deadline: .now(), repeating: 1 / Double(Camera.fps), leeway: .nanoseconds(0))
    timer.setEventHandler { [weak self] in self?.drawPlaceholderIfStale() }
    timer.resume()
    self.timer = timer
    device.notifyPropertiesChanged([Camera.inUse: inUseState])
  }

  private func stopSource() {
    log.info("The last app stopped the camera")
    timer?.cancel()
    timer = nil
    device.notifyPropertiesChanged([Camera.inUse: inUseState])
  }

  private func startSink(_ client: CMIOExtensionClient) {
    log.info("The host started writing")
    writer = client
    receive(from: client)
  }

  /// Takes the sink's next frame, passing it on to the source while that runs, and asks for the one after.
  private func receive(from client: CMIOExtensionClient) {
    sink.stream.consumeSampleBuffer(from: client) { [weak self] buffer, sequence, _, _, _ in
      guard let self else { return }
      // Handed over whole: the sink is done with a frame once it gave it out.
      nonisolated(unsafe) let buffer = buffer
      self.queue.async {
        guard self.writer === client else { return }
        guard let buffer else {
          // Nothing queued yet: look again shortly rather than spin.
          self.queue.asyncAfter(deadline: .now() + .milliseconds(4)) { self.receive(from: client) }
          return
        }
        let now = Self.hostTime()
        self.lastFrame = now
        if self.timer != nil, let image = CMSampleBufferGetImageBuffer(buffer) { self.send(image, at: now) }
        self.sink.stream.notifyScheduledOutputChanged(
          CMIOExtensionScheduledOutput(sequenceNumber: sequence, hostTimeInNanoseconds: now))
        self.receive(from: client)
      }
    }
  }

  private func drawPlaceholderIfStale() {
    let now = Self.hostTime()
    guard now - lastFrame > Camera.staleAfter else { return }
    var image: CVPixelBuffer?
    CVPixelBufferPoolCreatePixelBuffer(kCFAllocatorDefault, pool, &image)
    guard let image else { return }
    placeholder.draw(into: image)
    send(image, at: now)
  }

  /// Sends a frame to the apps reading the source. Its tags are set to the camera's, as the host's arrive with more
  /// than the format has, such as chroma siting, and must match it exactly; one of another size is dropped.
  private func send(_ image: CVPixelBuffer, at now: UInt64) {
    CVBufferRemoveAllAttachments(image)
    CVBufferSetAttachments(image, Camera.color, .shouldPropagate)
    var timing = CMSampleTimingInfo(
      duration: CMTime(value: 1, timescale: Camera.fps),
      presentationTimeStamp: CMTime(value: CMTimeValue(now), timescale: 1_000_000_000), decodeTimeStamp: .invalid)
    var buffer: CMSampleBuffer?
    let status = CMSampleBufferCreateForImageBuffer(
      allocator: kCFAllocatorDefault, imageBuffer: image, dataReady: true, makeDataReadyCallback: nil, refcon: nil,
      formatDescription: format, sampleTiming: &timing, sampleBufferOut: &buffer)
    guard status == noErr, let buffer else {
      return log.error("Couldn't make a frame of the camera's format: \(status)")
    }
    source.stream.send(buffer, discontinuity: [], hostTimeInNanoseconds: now)
  }

  private static func hostTime() -> UInt64 {
    UInt64(CMClockGetTime(CMClockGetHostTimeClock()).convertScale(1_000_000_000, method: .default).value)
  }
}

/// One of the camera's streams, the same for both directions but for who starts it: an app the source, the host the
/// sink.
final class CameraStream: NSObject, CMIOExtensionStreamSource, @unchecked Sendable {
  private(set) var stream: CMIOExtensionStream!
  private let format: CMIOExtensionStreamFormat
  private let onStart: (CMIOExtensionClient) -> Void
  private let onStop: () -> Void
  /// The client last let start the stream, which `startStream` is for.
  private var client: CMIOExtensionClient?

  init(
    name: String, id: UUID, direction: CMIOExtensionStream.Direction, format: CMIOExtensionStreamFormat,
    onStart: @escaping (CMIOExtensionClient) -> Void, onStop: @escaping () -> Void
  ) {
    self.format = format
    self.onStart = onStart
    self.onStop = onStop
    super.init()
    stream = CMIOExtensionStream(
      localizedName: name, streamID: id, direction: direction, clockType: .hostTime, source: self)
  }

  var formats: [CMIOExtensionStreamFormat] { [format] }

  var availableProperties: Set<CMIOExtensionProperty> {
    stream.direction == .sink
      ? [.streamActiveFormatIndex, .streamFrameDuration, .streamSinkBufferQueueSize,
        .streamSinkBuffersRequiredForStartup]
      : [.streamActiveFormatIndex, .streamFrameDuration]
  }

  func streamProperties(forProperties properties: Set<CMIOExtensionProperty>) throws -> CMIOExtensionStreamProperties {
    let values = CMIOExtensionStreamProperties(dictionary: [:])
    if properties.contains(.streamActiveFormatIndex) { values.activeFormatIndex = 0 }
    if properties.contains(.streamFrameDuration) { values.frameDuration = format.minFrameDuration }
    // The host keeps only the newest frame queued: an older one is late already.
    if properties.contains(.streamSinkBufferQueueSize) { values.sinkBufferQueueSize = 1 }
    if properties.contains(.streamSinkBuffersRequiredForStartup) { values.sinkBuffersRequiredForStartup = 1 }
    return values
  }

  func setStreamProperties(_ streamProperties: CMIOExtensionStreamProperties) throws {}

  func authorizedToStartStream(for client: CMIOExtensionClient) -> Bool {
    self.client = client
    return true
  }

  func startStream() throws {
    guard let client else { return }
    onStart(client)
  }

  func stopStream() throws {
    onStop()
  }
}
