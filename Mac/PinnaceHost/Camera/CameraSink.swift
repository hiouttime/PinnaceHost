import CoreMedia
import CoreMediaIO
import CoreVideo
import OSLog
import PinnaceHostKit
import VideoToolbox

nonisolated private let log = Logger.host("Camera")

/// Writes pictures into the camera extension's sink, which its source passes on to the apps using “Pinnace Camera”.
/// Each picture is scaled into the camera's 1280×720 4:2:0, letterboxed when its shape differs, as a phone held upright
/// sends a tall one. Confined to the queue it is made with; stops writing when released.
nonisolated final class CameraSink {
  /// The camera's device ID and size, as the extension's `Camera` has them.
  static let deviceID = "59140CA3-A916-4205-95EB-53F99CD63506"
  static let width = 1280
  static let height = 720

  private let device: CMIOObjectID
  private let stream: CMIOStreamID
  private let buffers: CMSimpleQueue
  private let pool: CVPixelBufferPool
  private let transfer: VTPixelTransferSession
  /// Removed with the queue it was added with, as CMIO matches both.
  private let inUseListener: (queue: DispatchQueue, block: CMIOObjectPropertyListenerBlock)
  private var format: CMVideoFormatDescription?

  /// Nil until the extension's camera shows among the Mac's devices, which may take a moment after launch, or when its
  /// sink can't be opened. `inUseChanged` runs on `queue` whenever apps start or stop reading the camera.
  init?(queue: DispatchQueue, inUseChanged: @escaping () -> Void) {
    guard let device = Self.objects(of: CMIOObjectID(kCMIOObjectSystemObject), kCMIOHardwarePropertyDevices)
      .first(where: { Self.uid(of: $0)?.caseInsensitiveCompare(Self.deviceID) == .orderedSame })
    else { return nil }
    // The sink is the device's second stream; the first is the source apps read.
    let streams = Self.objects(of: device, kCMIODevicePropertyStreams)
    guard streams.count == 2 else {
      log.error("The camera has \(streams.count) streams, not a source and a sink")
      return nil
    }
    var buffers: Unmanaged<CMSimpleQueue>?
    let copied = CMIOStreamCopyBufferQueue(streams[1], { _, _, _ in }, nil, &buffers)
    guard copied == noErr, let buffers else {
      log.error("Couldn't open the camera's sink: \(copied)")
      return nil
    }
    var pool: CVPixelBufferPool?
    let attributes: NSDictionary = [
      kCVPixelBufferWidthKey: Self.width,
      kCVPixelBufferHeightKey: Self.height,
      kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
      kCVPixelBufferIOSurfacePropertiesKey: [:] as NSDictionary,
    ]
    CVPixelBufferPoolCreate(kCFAllocatorDefault, nil, attributes, &pool)
    var transfer: VTPixelTransferSession?
    VTPixelTransferSessionCreate(allocator: kCFAllocatorDefault, pixelTransferSessionOut: &transfer)
    guard let pool, let transfer else { return nil }
    VTSessionSetProperty(transfer, key: kVTPixelTransferPropertyKey_ScalingMode, value: kVTScalingMode_Letterbox)
    // The camera's stream is BT.709, as the extension tags every frame: pictures in any other color, as a phone's in
    // P3 may be, are converted to it.
    [
      kVTPixelTransferPropertyKey_DestinationColorPrimaries: kCVImageBufferColorPrimaries_ITU_R_709_2,
      kVTPixelTransferPropertyKey_DestinationTransferFunction: kCVImageBufferTransferFunction_ITU_R_709_2,
      kVTPixelTransferPropertyKey_DestinationYCbCrMatrix: kCVImageBufferYCbCrMatrix_ITU_R_709_2,
    ].forEach { VTSessionSetProperty(transfer, key: $0.key, value: $0.value) }
    let started = CMIODeviceStartStream(device, streams[1])
    guard started == noErr else {
      log.error("Couldn't start the camera's sink: \(started)")
      return nil
    }
    self.device = device
    stream = streams[1]
    self.buffers = buffers.takeRetainedValue()
    self.pool = pool
    self.transfer = transfer
    inUseListener = (queue, { _, _ in inUseChanged() })
    var address = Self.inUseAddress
    CMIOObjectAddPropertyListenerBlock(device, &address, queue, inUseListener.block)
    log.info("Writing into the camera's sink")
  }

  deinit {
    var address = Self.inUseAddress
    CMIOObjectRemovePropertyListenerBlock(device, &address, inUseListener.queue, inUseListener.block)
    CMIODeviceStopStream(device, stream)
    VTPixelTransferSessionInvalidate(transfer)
  }

  /// Whether apps read the camera now, as the extension's `Camera.inUse` says.
  var inUse: Bool {
    var address = Self.inUseAddress
    var value: Unmanaged<CFString>?
    var used: UInt32 = 0
    let status = CMIOObjectGetPropertyData(
      device, &address, 0, nil, UInt32(MemoryLayout<Unmanaged<CFString>?>.size), &used, &value)
    guard status == noErr, let value else { return false }
    return value.takeRetainedValue() as String == "1"
  }

  /// Puts `image` in the sink, dropped while the one before it is still queued: the extension takes the newest only.
  func write(_ image: CVPixelBuffer) {
    guard CMSimpleQueueGetCount(buffers) < CMSimpleQueueGetCapacity(buffers) else { return }
    var scaled: CVPixelBuffer?
    CVPixelBufferPoolCreatePixelBuffer(kCFAllocatorDefault, pool, &scaled)
    guard let scaled else { return }
    let transferred = VTPixelTransferSessionTransferImage(transfer, from: image, to: scaled)
    guard transferred == noErr else { return log.error("Couldn't scale a camera picture: \(transferred)") }
    if format == nil {
      CMVideoFormatDescriptionCreateForImageBuffer(
        allocator: kCFAllocatorDefault, imageBuffer: scaled, formatDescriptionOut: &format)
    }
    guard let format else { return }
    var timing = CMSampleTimingInfo(
      duration: .invalid, presentationTimeStamp: CMClockGetTime(CMClockGetHostTimeClock()), decodeTimeStamp: .invalid)
    var buffer: CMSampleBuffer?
    CMSampleBufferCreateReadyWithImageBuffer(
      allocator: kCFAllocatorDefault, imageBuffer: scaled, formatDescription: format, sampleTiming: &timing,
      sampleBufferOut: &buffer)
    guard let buffer else { return }
    // The queue takes the reference; whoever dequeues it releases it.
    CMSimpleQueueEnqueue(buffers, element: Unmanaged.passRetained(buffer).toOpaque())
  }

  private static func address(_ selector: Int) -> CMIOObjectPropertyAddress {
    CMIOObjectPropertyAddress(
      mSelector: CMIOObjectPropertySelector(selector), mScope: CMIOObjectPropertyScope(kCMIOObjectPropertyScopeGlobal),
      mElement: CMIOObjectPropertyElement(kCMIOObjectPropertyElementMain))
  }

  /// The extension's `4cc_used_glob_0000`: selector 'used', global scope, main element.
  private static var inUseAddress: CMIOObjectPropertyAddress { address(0x7573_6564) }

  /// The objects an object lists under `selector`, such as the system's devices or a device's streams.
  private static func objects(of object: CMIOObjectID, _ selector: Int) -> [CMIOObjectID] {
    var address = address(selector)
    var size: UInt32 = 0
    guard CMIOObjectGetPropertyDataSize(object, &address, 0, nil, &size) == noErr, size > 0 else { return [] }
    var objects = [CMIOObjectID](repeating: 0, count: Int(size) / MemoryLayout<CMIOObjectID>.size)
    var used: UInt32 = 0
    guard CMIOObjectGetPropertyData(object, &address, 0, nil, size, &used, &objects) == noErr else { return [] }
    return objects
  }

  private static func uid(of device: CMIOObjectID) -> String? {
    var address = address(kCMIODevicePropertyDeviceUID)
    var uid: Unmanaged<CFString>?
    var used: UInt32 = 0
    let status = CMIOObjectGetPropertyData(
      device, &address, 0, nil, UInt32(MemoryLayout<Unmanaged<CFString>?>.size), &used, &uid)
    guard status == noErr, let uid else { return nil }
    return uid.takeRetainedValue() as String
  }
}
