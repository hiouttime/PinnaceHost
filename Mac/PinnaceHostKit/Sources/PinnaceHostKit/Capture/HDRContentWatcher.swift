import AppKit
import CoreMedia
import os
@preconcurrency import ScreenCaptureKit

private let log = Logger.host("HDRContentWatcher")

/// Tells when anything on a display is HDR, without looking at its picture. ScreenCaptureKit's HDR capture marks each
/// frame's surface with the headroom its content takes: below the display's potential headroom while it shows SDR alone
/// (4 against 5 on Pinnace's display), and the potential itself from the frame anything HDR or EDR shows, a paused video
/// too. A 64×64 capture at 10 frames a second costs about half a percent of a core, where a screenshot a second searched
/// for bright pixels cost 11% and took colored menu bar icons for HDR.
///
/// HDR content counts as gone a second after it went: closing a page with an HDR video dropped it for 0.6 s before it
/// showed again for 1.3 s, and following each would restart the capture twice more. Photos holds the headroom for some
/// 15 s after going back from an HDR photo to its grid, with nothing HDR left on screen; that is followed as it is.
final class HDRContentWatcher: NSObject, SCStreamOutput, @unchecked Sendable {
  private static let linger = Duration.seconds(1)
  private let stream: SCStream
  private let potentialHeadroom: Double
  private let report: (Bool) -> Void
  /// When HDR content last went, nil while it shows.
  private var went: ContinuousClock.Instant? = .now - linger

  /// Watches what `filter` captures of display `displayID`, telling `report` on `queue`, frame by frame, whether HDR
  /// content shows; nil when the display can't show HDR.
  init?(
    displayID: CGDirectDisplayID, filter: SCContentFilter, queue: DispatchQueue, report: @escaping (Bool) -> Void
  ) async throws {
    let potential = await MainActor.run {
      NSScreen.screens.first { $0.displayID == displayID }?.maximumPotentialExtendedDynamicRangeColorComponentValue ?? 1
    }
    guard potential > 1 else {
      log.error("Display \(displayID) has no headroom for HDR; its video stays SDR")
      return nil
    }
    let configuration = SCStreamConfiguration()
    configuration.width = 64
    configuration.height = 64
    configuration.minimumFrameInterval = CMTime(value: 1, timescale: 10)
    configuration.showsCursor = false
    configuration.captureDynamicRange = .hdrCanonicalDisplay
    configuration.pixelFormat = kCVPixelFormatType_ARGB2101010LEPacked
    configuration.colorSpaceName = CGColorSpace.itur_2100_HLG
    stream = SCStream(filter: filter, configuration: configuration, delegate: nil)
    potentialHeadroom = Double(potential)
    self.report = report
    super.init()
    try stream.addStreamOutput(self, type: .screen, sampleHandlerQueue: queue)
    try await stream.startCapture()
  }

  /// Follows the stream's own filter changing, so content it leaves out never counts.
  func update(_ filter: SCContentFilter) {
    Task { [stream] in try? await stream.updateContentFilter(filter) }
  }

  func stop() {
    stream.stopCapture { _ in }
  }

  func stream(_ stream: SCStream, didOutputSampleBuffer sample: CMSampleBuffer, of type: SCStreamOutputType) {
    let now = ContinuousClock.now
    // A still display still sends frames, about ten a second, without a picture: its content is the last picture's.
    if let surface = sample.imageBuffer.flatMap({ CVPixelBufferGetIOSurface($0)?.takeUnretainedValue() }),
       let headroom = IOSurfaceCopyValue(surface, "IOSurfaceContentHeadroom" as CFString) as? Double {
      went = headroom >= potentialHeadroom ? nil : went ?? now
    }
    report(went.map { now - $0 < Self.linger } ?? true)
  }
}
