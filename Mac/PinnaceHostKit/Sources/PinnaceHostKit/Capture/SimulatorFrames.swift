import CoreGraphics
import CoreVideo
import IOSurface
import PinnaceProtocol
import SimulatorBridge
import VideoToolbox

/// Copies the pictures a simulator's screen draws, and turns and scales them to the picture the encoder takes. The
/// simulator draws its next picture into the same surface, so each one is copied out before the next arrives. Used on
/// the session's queue only.
final class SimulatorFrames {
  private struct Format: Hashable {
    let width: Int
    let height: Int
    let pixelFormat: OSType
  }

  private let transfer: VTPixelTransferSession?
  private let rotation: VTPixelRotationSession?
  private var pools: [Format: CVPixelBufferPool] = [:]

  init() {
    var session: VTPixelTransferSession?
    VTPixelTransferSessionCreate(allocator: nil, pixelTransferSessionOut: &session)
    transfer = session
    var turning: VTPixelRotationSession?
    VTPixelRotationSessionCreate(nil, &turning)
    rotation = turning
  }

  /// The picture on `surface`, copied out.
  func copy(_ surface: IOSurfaceRef) -> CVPixelBuffer? {
    var surfaceBuffer: Unmanaged<CVPixelBuffer>?
    CVPixelBufferCreateWithIOSurface(nil, surface, nil, &surfaceBuffer)
    guard let wrapped = surfaceBuffer?.takeRetainedValue(), let transfer else { return nil }
    let format = Format(
      width: CVPixelBufferGetWidth(wrapped), height: CVPixelBufferGetHeight(wrapped),
      pixelFormat: kCVPixelFormatType_32BGRA
    )
    guard let target = buffer(format) else { return nil }
    VTPixelTransferSessionTransferImage(transfer, from: wrapped, to: target)
    return target
  }

  /// `source`, whose top is where `orientation` says, stood upright and scaled to `size`, as the 4:2:0 picture the
  /// encoder takes. It is tagged sRGB with BT.709 primaries and matrix, as the display's frames are, and carries no
  /// transfer curve: the encoder declares sRGB for SDR itself.
  func upright(_ source: CVPixelBuffer, from orientation: SimulatorOrientation, size: DisplaySize) -> CVPixelBuffer? {
    guard let source = turned(source, from: orientation) else { return nil }
    let format = Format(width: size.width, height: size.height, pixelFormat: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange)
    guard let transfer, let target = buffer(format) else { return nil }
    if let space = CGColorSpace(name: CGColorSpace.sRGB) {
      CVBufferSetAttachment(target, kCVImageBufferCGColorSpaceKey, space, .shouldPropagate)
    }
    CVBufferSetAttachment(target, kCVImageBufferColorPrimariesKey, kCVImageBufferColorPrimaries_ITU_R_709_2, .shouldPropagate)
    CVBufferSetAttachment(target, kCVImageBufferYCbCrMatrixKey, kCVImageBufferYCbCrMatrix_ITU_R_709_2, .shouldPropagate)
    VTPixelTransferSessionTransferImage(transfer, from: source, to: target)
    return target
  }

  private func turned(_ source: CVPixelBuffer, from orientation: SimulatorOrientation) -> CVPixelBuffer? {
    if orientation == .upright { return source }
    let width = CVPixelBufferGetWidth(source), height = CVPixelBufferGetHeight(source)
    let format = Format(
      width: orientation.isSideways ? height : width, height: orientation.isSideways ? width : height,
      pixelFormat: kCVPixelFormatType_32BGRA
    )
    guard let rotation, let target = buffer(format) else { return nil }
    let turn = switch orientation {
    case .upright: kVTRotation_0
    case .upsideDown: kVTRotation_180
    case .topAtLeft: kVTRotation_CW90
    case .topAtRight: kVTRotation_CCW90
    }
    VTSessionSetProperty(rotation, key: kVTPixelRotationPropertyKey_Rotation, value: turn)
    return VTPixelRotationSessionRotateImage(rotation, source, target) == noErr ? target : nil
  }

  /// A buffer of `format` from its pool, which holds it again once nothing else keeps it.
  private func buffer(_ format: Format) -> CVPixelBuffer? {
    if pools[format] == nil {
      let attributes: [CFString: Any] = [
        kCVPixelBufferWidthKey: format.width,
        kCVPixelBufferHeightKey: format.height,
        kCVPixelBufferPixelFormatTypeKey: format.pixelFormat,
        kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary,
      ]
      var pool: CVPixelBufferPool?
      CVPixelBufferPoolCreate(nil, nil, attributes as CFDictionary, &pool)
      pools[format] = pool
    }
    guard let pool = pools[format] else { return nil }
    var buffer: CVPixelBuffer?
    CVPixelBufferPoolCreatePixelBuffer(nil, pool, &buffer)
    return buffer
  }
}

extension SimulatorOrientation {
  var isSideways: Bool { self == .topAtLeft || self == .topAtRight }
}
