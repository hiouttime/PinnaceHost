import AVFoundation
import CoreMedia
import Foundation
import os
import PinnaceProtocol
@preconcurrency import ScreenCaptureKit
import SimulatorBridge
import VideoToolbox

private let log = Logger.host("ScreenStreamer")

/// Streams one display to a phone: captures it with ScreenCaptureKit, without the pointer, encodes it as low-latency
/// HEVC, and follows the network with the bitrate.
///
/// The bitrate is what the link is believed to carry, not what the picture needs now, so a sudden scroll is sent as
/// sharp as the link allows. The phone's most is the target: the phone sets it to its level's ceiling on a network
/// whose data costs nothing, and to its floor on a metered one. The bitrate starts at the shared controller's initial value
/// and climbs rapidly until a queue or slow frame shows the link's ceiling, so a LAN reaches the ceiling within half a second
/// without swamping a slower link. It holds while the screen is still, drops in one step to what the phone received
/// once frames queue, follows the link's steady speed, as large frames show it, down as well as up, and climbs back
/// whenever a large frame shows room. How long one frame may take to cross is the phone's `frameSpread`: at one frame
/// interval the encoder keeps every frame close to what the bitrate carries in it, so a sudden scroll blurs rather than
/// lags; above it low-latency rate control spends what motion needs, and a scroll's first frames run to a few
/// intervals. The frame rate follows the bitrate; the video's size and chroma only step down once it has stayed low.
/// For a phone with an HDR screen the video is 10-bit BT.2100 HLG, from ScreenCaptureKit's canonical HDR capture, while
/// anything on the display is HDR (see `HDRContentWatcher`), and names only its BT.2020 primaries (see `encoder(for:)`).
/// Everything runs on `queue`, the session's own, which callers must be on too.
public final class ScreenStreamer: NSObject, SCStreamOutput, SCStreamDelegate, @unchecked Sendable {
  private let displayID: CGDirectDisplayID
  private let queue: DispatchQueue
  private let send: (Channel, Data) -> Void
  private let onQuality: (StreamQuality) -> Void
  /// The encoder couldn't be made, so the stream stopped; the session reports it to the phone.
  private let onFailure: (Failure) -> Void
  /// Video bytes the session has yet to hand to the network.
  private let backlog: () -> Int
  private var stream: SCStream?
  /// `stop()` was called, maybe before the capture had started.
  private var isStopped = false
  /// The part of the display the stream shows, from its top-left corner; see `VirtualDisplay.shownArea`.
  private var area: CGRect
  /// The phone's screen pixels per point of the display as it shows it, which the capture takes no more than (see
  /// `DisplayRequest.scale`). A new value is used from the next `areaChanged`.
  public var clientScale: Double
  private var maxBitrate: Int
  /// The most frames a second the phone wants, at most the capture's 60.
  private var maxFrameRate: Int
  /// How many frame intervals a frame may take to cross the network; see `StreamOptions.frameSpread`.
  private var frameSpread: Int
  /// Send only what the picture needs; see `StreamOptions.fitsContent`.
  private var fitsContent: Bool
  /// The display is a desktop, which the capture shows with its wallpaper; see `DisplayRequest.mode`.
  private var desktop: Bool
  /// The display captured and the wallpaper's apps, for `setDesktop` to make the capture's filter anew.
  private var shown: (display: SCDisplay, wallpaper: [SCRunningApplication])?
  /// The video sent since `start`, for the log.
  private var sent = (start: ContinuousClock.now, bytes: 0)
  /// The phone decodes 4:4:4.
  private let fullChromaAllowed: Bool
  /// The phone's screen shows HDR, so the video may be.
  private let hdrAllowed: Bool
  /// Turns `quality.hdr` on while the display shows HDR content, when `hdrAllowed`.
  private var watcher: HDRContentWatcher?
  /// Network resolution tier (`1.0`, `0.75`, `0.5`), kept separate from `quality.scale` because a 1x non-HiDPI display
  /// already encodes at its native pixel ratio (< 1.0) even at the top tier.
  private var ladderScale = 1.0
  /// The stream's bitrate, moved by the phone's reports by the same rules on every host; see `RateControl` in Host/Core.
  private let rate: RateControl
  private var quality: StreamQuality
  /// The encoder, the size, pixel format and range of the frames it was made for, and whether each frame is flushed
  /// through it. Replacing or clearing it first emits the frames still in the old one, so each reports back and
  /// `encoding` drains. Invalidating with frames in flight may leave some unreported, and each one left counted holds
  /// every later frame.
  private var encoder: (
    session: VTCompressionSession,
    format: (width: Int, height: Int, pixelFormat: OSType, hdr: Bool),
    flushesPerFrame: Bool
  )? {
    didSet {
      guard let old = oldValue?.session else { return }
      VTCompressionSessionCompleteFrames(old, untilPresentationTimeStamp: .invalid)
      VTCompressionSessionInvalidate(old)
    }
  }
  private static let intelGPUEncoder = "com.apple.videotoolbox.videoencoder.hevc.gva"
  #if arch(x86_64)
  /// Set when the default Intel encoder rejects a frame (`kVTPropertyNotSupportedErr`) so the next frame retries `hevc.gva`.
  private var useIntelGPUEncoder = false
  #endif
  private var audio: AudioEncoder?
  /// The Mac's sound, tapped for as long as the stream runs, which also keeps the Mac's own output muted.
  private var systemAudio: SystemAudioTap?
  /// Whether the Mac's sound is encoded and sent; see `StreamOptions.audio`. Off, the sound is still tapped, so the
  /// Mac stays muted, but nothing is encoded.
  private var sendsAudio: Bool
  /// The newest captured frame not yet encoded, held back while the network catches up.
  private var pending: CVPixelBuffer?
  /// When `pending` came from the capture, or nil for a picture sent again, which waited for nothing.
  private var captured: ContinuousClock.Instant?
  /// The last frame encoded, encoded again a few times once the screen stops changing, each pass sharper than the
  /// one before at the same bitrate.
  private var last: (frame: CVPixelBuffer, time: ContinuousClock.Instant, passes: Int)?
  /// Frames in the encoder. At two the next waits in `pending`, so one that never reported back would hold them all.
  private var encoding = 0
  /// The next video packet's `VideoPacket.sequence`.
  private var sequence: UInt32 = 0
  /// When the last frame went to the encoder. Capture always runs at 60 frames a second, and a lower rate is kept by
  /// skipping frames here: changing the capture's rate stalls its queue, which is the session's, for up to 100 ms.
  private var lastEncode = ContinuousClock.now - .seconds(1)
  private var needsKeyframe = true
  /// When the bitrate last allowed the current size and chroma; they step down only once it hasn't for a while.
  private var shapeAllowed = ContinuousClock.now
  /// What the stream did since the log's last line, written there once a second while there is anything to say.
  private var second = Second()
  /// Why the frame in `pending` wasn't encoded when it last could have been. A newer frame replaces it, and the log
  /// counts it under this.
  private var held = Skip.pacing

  /// Why a captured frame never reached the phone.
  private enum Skip: String, CaseIterable {
    /// It wasn't due yet at the frame rate, the encoder was busy with two, the network was behind, or the encoder
    /// gave it up to keep to the bitrate.
    case pacing, encoder, backlog, dropped
  }

  private struct Second {
    var frames = 0
    var keyframes = 0
    var skipped: [Skip: Int] = [:]
    /// The most video bytes that waited for the network.
    var backlog = 0
    /// The phone's last report: its queue delay in milliseconds, and the link's speed if a frame showed it.
    var delay: Int?
    var link: Int?
    /// How long each picture took, in milliseconds, at each stage it went through.
    var took: [Stage: [Double]] = [:]
  }

  /// Where a picture's time on the Mac goes.
  private enum Stage: String, CaseIterable {
    /// From the display showing it to the capture handing it over, from there to the encoder, and through the encoder.
    case capture, wait, encode
  }
  /// Retries a held frame, encodes a still screen's sharper passes and writes the log, every 8 ms (100 ms when capped
  /// to a few frames a second) while any of them has work; suspended, `isTicking` false, while the screen stays still,
  /// and woken by the next frame.
  private var timer: DispatchSourceTimer?
  private var isTicking = false
  private var isReconfiguring = false
  private var needsReconfigure = false
  /// The simulator screen shown in place of the display, with its surface's size and the way its picture is turned on
  /// it. The display's capture is stopped while one is shown; see `show(_:)`.
  private var device: (screen: DeviceScreen, size: DisplaySize, orientation: SimulatorOrientation)?
  /// Whether the display shows HDR content, as the watcher last reported it, so the display's range returns with it.
  private var displayHDR = false
  private let frames = SimulatorFrames()
  /// Draws the body around a device's screen, which would hold up `queue`.
  private let drawing = DispatchQueue(label: "PinnaceHost.body", qos: .userInitiated)

  private var tickInterval: DispatchTimeInterval {
    quality.fps <= 5 ? .milliseconds(100) : .milliseconds(8)
  }

  public init(
    displayID: CGDirectDisplayID,
    area: CGRect,
    clientScale: Double,
    stream: StreamOptions,
    desktop: Bool,
    fullChromaAllowed: Bool,
    hdrAllowed: Bool,
    queue: DispatchQueue,
    send: @escaping (Channel, Data) -> Void,
    onQuality: @escaping (StreamQuality) -> Void,
    onFailure: @escaping (Failure) -> Void,
    backlog: @escaping () -> Int
  ) {
    self.displayID = displayID
    self.area = area
    self.clientScale = clientScale
    maxBitrate = stream.maxBitrate
    maxFrameRate = min(max(stream.maxFps ?? 60, 1), 60)
    frameSpread = max(stream.frameSpread, 1)
    fitsContent = stream.fitsContent
    sendsAudio = stream.audio
    self.desktop = desktop
    self.fullChromaAllowed = fullChromaAllowed
    self.hdrAllowed = hdrAllowed
    self.queue = queue
    self.send = send
    self.onQuality = onQuality
    self.onFailure = onFailure
    self.backlog = backlog
    rate = RateControl(max: Int64(stream.maxBitrate))
    quality = StreamQuality(
      bitrate: Int(rate.bitrate()), fps: 30, fullChroma: false, scale: 1, hdr: false,
      size: DisplaySize(width: Int(area.width), height: Int(area.height))
    )
    super.init()
    let initial = ladder(for: quality.bitrate)
    ladderScale = initial.tierScale
    quality = initial.quality
  }

  /// Starts capturing. A display just made takes a moment to be shareable, so this waits up to two seconds for it.
  public func start() async throws {
    let asked = ContinuousClock.now
    var shared: (content: SCShareableContent, display: SCDisplay)?
    var listed: [CGDirectDisplayID] = []
    for _ in 0..<20 where shared == nil {
      let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
      listed = content.displays.map(\.displayID)
      shared = content.displays.first { $0.displayID == displayID }.map { (content, $0) }
      if shared == nil { try await Task.sleep(for: .milliseconds(100)) }
    }
    guard let shared else {
      log.error("ScreenCaptureKit never listed display \(self.displayID); it listed \(listed, privacy: .public)")
      throw StreamerError.displayNotShareable
    }
    // Off a desktop the wallpaper's apps are left out, so windows sit on black, which the video carries for almost
    // nothing. Leaving out apps rather than windows covers the wallpaper windows a display change makes anew, and keeps
    // the capture a full display's: a capture of chosen windows would put a "being viewed" badge in place of every
    // window's buttons. A desktop shows as the Mac shows it, wallpaper and all.
    let wallpaper = shared.content.applications.filter {
      ["com.apple.WindowManager", "com.apple.wallpaper.agent"].contains($0.bundleIdentifier)
    }
    // Made before the capture, so a tap that fails stops the start, and one that is freed with the start unmutes the Mac.
    let tap = SystemAudioTap(queue: queue) { [weak self] buffer in
      guard let self, self.sendsAudio else { return }
      self.audio?.encode(buffer).forEach { self.send(.audio, $0) }
    }
    try tap.start()
    let filter = SCContentFilter(
      display: shared.display, excludingApplications: desktop ? [] : wallpaper, exceptingWindows: []
    )
    let stream = SCStream(filter: filter, configuration: configuration(), delegate: self)
    try stream.addStreamOutput(self, type: .screen, sampleHandlerQueue: queue)
    try await stream.startCapture()
    // A switch restarts the capture in the other range; the frames each side of it are told apart in `encoder(for:)`.
    let watcher = try await hdrAllowed
      ? HDRContentWatcher(displayID: displayID, filter: filter, queue: queue) { [weak self] hdr in
        guard let self, !isStopped else { return }
        displayHDR = hdr
        guard device == nil, hdr != quality.hdr else { return }
        log.notice("HDR content \(hdr ? "showed" : "went", privacy: .public)")
        quality.hdr = hdr
        rate.restarted()
        reconfigure()
        onQuality(quality)
      }
      : nil
    queue.async { [self] in
      // The phone went while the capture started: nothing else would stop it, and the Mac would go on recording.
      guard !isStopped else {
        tap.stop()
        watcher?.stop()
        return stream.stopCapture { _ in }
      }
      self.stream = stream
      // A simulator screen shown before the capture started keeps the display's capture stopped.
      if device != nil { stream.stopCapture { _ in } }
      self.watcher = watcher
      shown = (shared.display, wallpaper)
      if needsReconfigure { reconfigure() }
      systemAudio = tap
      audio = AudioEncoder()
      onQuality(quality)
      let timer = DispatchSource.makeTimerSource(queue: queue)
      let interval = tickInterval
      timer.schedule(deadline: .now() + interval, repeating: interval)
      timer.setEventHandler { [weak self] in self?.tick() }
      self.timer = timer
      wake()
    }
    let base = captureBaseSize()
    log.info(
      "Capturing display \(self.displayID) at \(base.width)x\(base.height) (area \(String(describing: self.area), privacy: .public) pt), \(ContinuousClock.now - asked, privacy: .public) after asking"
    )
  }

  public func stop() {
    isStopped = true
    device?.screen.picture.stop()
    device = nil
    // A suspended source can't be let go of.
    wake()
    timer?.cancel()
    timer = nil
    stream?.stopCapture { _ in }
    stream = nil
    watcher?.stop()
    watcher = nil
    systemAudio?.stop()
    systemAudio = nil
    encoder = nil
  }

  /// Follows the part of the display the stream shows changing.
  public func areaChanged(to area: CGRect) {
    self.area = area
    let previous = quality
    let updated = ladder(for: quality.bitrate)
    ladderScale = updated.tierScale
    quality = updated.quality
    rate.restarted()
    reconfigure()
    if quality != previous { onQuality(quality) }
  }

  /// Shows `screen`'s picture in place of the display's, or the display's again when `screen` is nil. The simulator's
  /// frames are copied out, stood upright and scaled in the format the display's would be, so the encoder and the phone
  /// see only another size. The display's capture stops while a screen is shown and starts again after it.
  public func show(_ screen: DeviceScreen?) {
    guard screen !== device?.screen else { return }
    device?.screen.picture.stop()
    pending = nil
    last = nil
    needsKeyframe = true
    device = screen.map {
      let size = $0.picture.pixelSize
      return ($0, DisplaySize(width: Int(size.width), height: Int(size.height)), $0.picture.orientation)
    }
    quality.hdr = screen == nil && displayHDR
    sourceChanged()
    if let screen {
      stream?.stopCapture { _ in }
      screen.picture.start(on: queue, frame: { [weak self, weak screen] surface in
        guard let self, let screen, device?.screen === screen, let copy = frames.copy(surface) else { return }
        deviceFrame(copy)
      }, turned: { [weak self, weak screen] orientation in
        guard let self, let screen, device?.screen === screen, device?.orientation != orientation else { return }
        device?.orientation = orientation
        sourceChanged()
        sendBody()
        // The simulator may have drawn its last picture before it said that it turned.
        requestKeyframe()
      })
      sendBody()
      return
    }
    guard let stream, let shown else { return }
    needsReconfigure = false
    let filter = displayFilter(shown)
    let next = configuration()
    Task { [weak self] in
      try? await stream.updateContentFilter(filter)
      try? await stream.updateConfiguration(next)
      do {
        try await stream.startCapture()
      } catch {
        log.error("Capture didn't start again: \(error.localizedDescription, privacy: .public)")
        self?.queue.async { [weak self] in self?.onFailure(.other(detail: "The Mac couldn't show its display again")) }
      }
    }
  }

  /// Sends the client the body around the shown device's screen, turned the way its picture is.
  private func sendBody() {
    guard let device else { return }
    drawing.async { [weak self] in
      let body = DeviceBody.picture(of: device.screen.simulator, around: device.screen.picture, turned: device.orientation)
      guard let body else { return }
      self?.queue.async { [weak self] in
        // Another screen is shown by now, or it turned once more.
        guard let self, self.device?.screen === device.screen, self.device?.orientation == device.orientation else { return }
        send(.blob, body.encode())
      }
    }
  }

  /// On a still screen, which captures nothing new, the last frame goes again as the keyframe.
  public func requestKeyframe() {
    needsKeyframe = true
    pending = pending ?? last?.frame
    wake()
  }

  /// Follows `options`, as the phone allows now. The sound is sent again from the next buffer on, or not at all. A new
  /// spread or `fitsContent` makes the encoder anew, starting from a keyframe, as its rate control and quality floor
  /// are chosen when it is made. A new bitrate, frame rate or spread takes the bitrate down to it at once, or up from
  /// where it is, or to the initial value a new session starts at, climbing as the link shows room; the same ones leave it
  /// where it is, so muting doesn't reset it.
  public func setStream(_ options: StreamOptions) {
    sendsAudio = options.audio
    let fps = min(max(options.maxFps ?? 60, 1), 60)
    let spread = max(options.frameSpread, 1)
    if spread != frameSpread || options.fitsContent != fitsContent { encoder = nil }
    fitsContent = options.fitsContent
    guard (options.maxBitrate, fps, spread) != (maxBitrate, maxFrameRate, frameSpread) else { return }
    let oldFps = quality.fps
    maxBitrate = options.maxBitrate
    maxFrameRate = fps
    frameSpread = spread
    change(rate.setMax(max: Int64(maxBitrate)))
    if quality.fps > oldFps {
      encodePending()
      wake()
    }
  }

  /// Changes whether the display is a desktop (`DisplayRequest.mode`): the wallpaper shows from the next frame on, or goes.
  public func setDesktop(_ desktop: Bool) {
    guard desktop != self.desktop else { return }
    self.desktop = desktop
    guard let shown else { return }
    let filter = displayFilter(shown)
    watcher?.update(filter)
    guard device == nil, let stream else { return }
    Task { try? await stream.updateContentFilter(filter) }
  }

  /// The display's filter, with the wallpaper's apps left out off a desktop; see `start()`.
  private func displayFilter(_ shown: (display: SCDisplay, wallpaper: [SCRunningApplication])) -> SCContentFilter {
    SCContentFilter(display: shown.display, excludingApplications: desktop ? [] : shown.wallpaper, exceptingWindows: [])
  }

  /// Moves the bitrate with the phone's latest report, every quarter second; the rules are `RateControl`'s, in Host/Core.
  public func report(_ report: ReceiverReport, pathQueueMs: UInt32?) {
    second.delay = report.queueDelay
    second.link = report.capacity ?? second.link
    change(rate.report(report: report, pathQueueMs: pathQueueMs))
  }

  // MARK: SCStreamOutput

  public func stream(_ stream: SCStream, didOutputSampleBuffer sample: CMSampleBuffer, of type: SCStreamOutputType) {
    // Frames still queued when the stream stopped, after an encoder failure or `stop()`, go nowhere, and so do a simulator's
    // while it is shown.
    guard !isStopped, device == nil else { return }
    switch type {
    case .screen:
      let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: false)
        as? [[SCStreamFrameInfo: Any]]
      // Frames that only say nothing changed carry no picture.
      guard attachments?.first?[.status] as? Int == SCFrameStatus.complete.rawValue, let frame = sample.imageBuffer
      else { return }
      if let shown = attachments?.first?[.displayTime] as? UInt64 {
        let late = CMClockGetTime(CMClockGetHostTimeClock()) - CMClockMakeHostTimeFromSystemUnits(shown)
        second.took[.capture, default: []].append(late.seconds * 1000)
      }
      // ScreenCaptureKit labels its 4:2:0 sRGB frames BT.709, and the encoder would convert them by that label to the
      // sRGB it declares; unlabelled, every frame is encoded as it is.
      CVBufferRemoveAttachment(frame, kCVImageBufferTransferFunctionKey)
      offer(frame)
    default:
      break
    }
  }

  public func stream(_ stream: SCStream, didStopWithError error: any Error) {
    log.error("Capture stopped: \(error.localizedDescription, privacy: .public)")
  }

  // MARK: Encoding

  /// Takes `frame` as the newest picture, encoded now unless the network or the encoder is behind.
  private func offer(_ frame: CVPixelBuffer) {
    if pending != nil { second.skipped[held, default: 0] += 1 }
    pending = frame
    captured = .now
    encodePending()
    wake()
  }

  /// A picture copied from a shown simulator screen. A change of its size is a new source size.
  private func deviceFrame(_ copy: CVPixelBuffer) {
    let size = DisplaySize(width: CVPixelBufferGetWidth(copy), height: CVPixelBufferGetHeight(copy))
    if size != device?.size {
      device?.size = size
      sourceChanged()
    }
    offer(copy)
  }

  /// Follows the size of the source changing (the display's or a simulator screen's): tier and quality are worked out again.
  private func sourceChanged() {
    let updated = ladder(for: quality.bitrate)
    ladderScale = updated.tierScale
    quality = updated.quality
    rate.restarted()
    onQuality(quality)
  }

  private func tick() {
    let now = ContinuousClock.now
    let elapsed = (now - sent.start) / .seconds(1)
    if elapsed >= 1 {
      if second.frames > 0 || !second.skipped.isEmpty {
        let skipped = Skip.allCases.compactMap { reason in second.skipped[reason].map { "\($0) \(reason.rawValue)" } }
        let line = [
          "\(quality.summary) of \(maxBitrate / 1000) max\(fitsContent ? ", fitting content" : "")",
          "sent \(Int(Double(sent.bytes) * 8 / elapsed / 1000)) kbps in \(second.frames) frames, \(second.keyframes) key",
          "skipped \(skipped.isEmpty ? "none" : skipped.joined(separator: ", "))",
          "backlog up to \(second.backlog >> 10) KB",
          "delay \(second.delay.map { "\($0) ms" } ?? "not reported"), link \(second.link.map { "\($0 / 1000) kbps" } ?? "not shown")",
          "p50/p95 ms: \(Stage.allCases.compactMap { stage in second.took[stage].map { "\(stage.rawValue) \(Self.spread($0))" } }.joined(separator: ", "))",
        ].joined(separator: "; ")
        log.notice("\(line, privacy: .public)")
      }
      second = Second()
      sent = (now, 0)
    }
    // A still screen gets sharper passes, one only when fitting content, and none while throttled to a few frames a second.
    // A pass waits for the backlog to clear rather than queue behind video the link hasn't taken.
    let passes = quality.fps <= 5 ? 0 : (fitsContent ? 1 : 3)
    if pending == nil, let last, last.passes < passes, now - last.time > .milliseconds(200), backlog() < backlogLimit {
      self.last?.passes += 1
      self.last?.time = .now
      pending = last.frame
    }
    encodePending()
    guard pending == nil, (last?.passes ?? passes) >= passes, second.frames == 0, second.skipped.isEmpty else { return }
    isTicking = false
    timer?.suspend()
  }

  /// The median and the 95th percentile of `times`, which holds at least one, as the log shows them: `4.1/9.8`.
  private static func spread(_ times: [Double]) -> String {
    let sorted = times.sorted()
    return String(format: "%.1f/%.1f", sorted[(sorted.count - 1) / 2], sorted[(sorted.count - 1) * 95 / 100])
  }

  private func wake() {
    guard !isTicking, let timer else { return }
    isTicking = true
    // The second the log measures starts again; the time asleep sent nothing.
    sent = (.now, 0)
    timer.resume()
  }

  /// Video the network stack hasn't taken yet, past which frames are held back: at least 256 KB, or a 32nd of a second
  /// of video at the current bitrate.
  private var backlogLimit: Int { max(256 << 10, quality.bitrate / 256) }

  /// Encodes the newest frame unless the network is behind: then frames are skipped, never queued, so what the phone
  /// sees stays current.
  private func encodePending() {
    let now = ContinuousClock.now
    guard let frame = pending else { return }
    let waiting = backlog()
    second.backlog = max(second.backlog, waiting)
    // At the capture's full 60 fps `SCStream` already paces frames at 1/60 s, so gating again at 13.3 ms only turns
    // slight compositor jitter into beat-frequency holds. The backlog is video the network stack hasn't taken yet, so
    // it builds only when the Mac can't hand pictures over; a queue in the network shows in the phone's reports.
    let pace = quality.fps >= 15 ? 0.8 / Double(quality.fps) : 0.98 / Double(quality.fps)
    let hold: Skip? = if quality.fps < 60 && now - lastEncode < .seconds(pace) { .pacing }
      else if encoding >= 2 { .encoder }
      else if waiting >= backlogLimit { .backlog }
      else { nil }
    if let hold {
      held = hold
      return
    }
    pending = nil
    if let captured { second.took[.wait, default: []].append((now - captured) / .milliseconds(1)) }
    captured = nil
    lastEncode = now
    if last?.frame !== frame { last = (frame, .now, 0) }
    let picture = if let device { frames.upright(frame, from: device.orientation, size: quality.size) } else { frame }
    guard let picture else {
      second.skipped[.dropped, default: 0] += 1
      return
    }
    guard let encoder = encoder(for: picture) else { return }
    let keyframe = needsKeyframe
    needsKeyframe = false
    encoding += 1
    let pts = CMClockGetTime(CMClockGetHostTimeClock())
    let entered = ContinuousClock.now
    VTCompressionSessionEncodeFrame(
      encoder, imageBuffer: picture, presentationTimeStamp: pts,
      duration: .invalid, frameProperties: keyframe ? [kVTEncodeFrameOptionKey_ForceKeyFrame: true] as CFDictionary : nil,
      infoFlagsOut: nil
    ) { [weak self] status, _, sample in
      let took = (ContinuousClock.now - entered) / .milliseconds(1)
      let packet = sample.flatMap(VideoPacket.init(encoded:))
      // The encoder drops a frame, without an error, when it can't fit the bitrate.
      let dropped = status == noErr && sample == nil
      self?.queue.async { [weak self] in
        guard let self else { return }
        encoding -= 1
        guard !dropped else {
          second.skipped[.dropped, default: 0] += 1
          needsKeyframe = needsKeyframe || keyframe
          return
        }
        guard status == noErr, var packet else {
          #if arch(x86_64)
          if status == kVTPropertyNotSupportedErr, !useIntelGPUEncoder {
            log.notice("Default HEVC encoder failed with \(status); switching to Intel GPU encoder")
            useIntelGPUEncoder = true
            self.encoder = nil
            needsKeyframe = true
            return
          }
          #endif
          log.error("Encoding failed: \(status)")
          needsKeyframe = true
          return
        }
        // Numbered as it leaves, in the order it is sent: two pictures may be in the encoder at once.
        packet.sequence = sequence
        sequence &+= 1
        second.frames += 1
        second.took[.encode, default: []].append(took)
        if packet.keyframe { second.keyframes += 1 }
        let encoded = packet.encode()
        sent.bytes += encoded.count
        rate.sent(bytes: Int64(encoded.count))
        send(.video, encoded)
      }
    }
    // `hevc.gva` holds two frames before it emits the first, so each frame is flushed through it to come out now.
    if self.encoder?.flushesPerFrame == true { VTCompressionSessionCompleteFrames(encoder, untilPresentationTimeStamp: pts) }
  }

  /// The encoder for frames like `frame`, made anew when their size, format or range changes. Its first frame is a
  /// keyframe, which carries the new parameter sets.
  private func encoder(for frame: CVPixelBuffer) -> VTCompressionSession? {
    let format = (
      width: CVPixelBufferGetWidth(frame),
      height: CVPixelBufferGetHeight(frame),
      pixelFormat: CVPixelBufferGetPixelFormatType(frame),
      // ScreenCaptureKit hands an SDR frame its sRGB color space and an HDR one only an ICC profile. Frames still
      // queued from before a switch, and 4:4:4 frames, whose pixel format is the same in both, tell only by this.
      hdr: CVImageBufferGetColorSpace(frame) == nil
    )
    if let encoder, encoder.format == format { return encoder.session }
    guard let session = makeSession(width: format.width, height: format.height) else {
      log.error("No HEVC encoder for \(format.width)x\(format.height)")
      // Without an encoder every frame would be dropped in silence, so the phone is told and the stream stops.
      onFailure(.other(detail: "The Mac couldn't start its video encoder"))
      stop()
      return nil
    }
    let fullChroma = format.pixelFormat == kCVPixelFormatType_444YpCbCr10BiPlanarFullRange
    [
      kVTCompressionPropertyKey_RealTime: true,
      kVTCompressionPropertyKey_AllowFrameReordering: false,
      // Main 4:4:4 10 has no constant; anything else encodes 4:4:4 frames as 4:2:0.
      kVTCompressionPropertyKey_ProfileLevel: fullChroma ? "HEVC_Main44410_AutoLevel" as CFString
        : format.hdr ? kVTProfileLevel_HEVC_Main10_AutoLevel : kVTProfileLevel_HEVC_Main_AutoLevel,
      kVTCompressionPropertyKey_MaxKeyFrameInterval: 36_000,
      kVTCompressionPropertyKey_ExpectedFrameRate: quality.fps,
      kVTCompressionPropertyKey_AverageBitRate: quality.bitrate,
      kVTCompressionPropertyKey_DataRateLimits: rateLimits(quality),
      kVTCompressionPropertyKey_ColorPrimaries: format.hdr
        ? kCVImageBufferColorPrimaries_ITU_R_2020 : kCVImageBufferColorPrimaries_ITU_R_709_2,
      // ScreenCaptureKit's own matrix, which it keeps to in HDR whatever it is asked for.
      kVTCompressionPropertyKey_YCbCrMatrix: kCVImageBufferYCbCrMatrix_ITU_R_709_2,
    ].forEach { VTSessionSetProperty(session, key: $0.key, value: $0.value as CFTypeRef) }
    // SDR declares the sRGB curve it is captured in: declared BT.709, the phone shows its middle tones up to 9 levels
    // lighter. HDR declares none, and the phone takes BT.2020 for HLG: told HLG, normal rate control ignores
    // `DataRateLimits`, and opens a fast scroll with a frame of nine intervals.
    if !format.hdr {
      VTSessionSetProperty(session, key: kVTCompressionPropertyKey_TransferFunction, value: kCVImageBufferTransferFunction_sRGB)
    }
    // Text at QP 22 already looks right; below it the encoder only spends more. On a still screen and on scrolling text
    // this saved 12 to 17% of the bits, and nothing on a picture changing all over, which needs all it gets anyway.
    if fitsContent { VTSessionSetProperty(session, key: kVTCompressionPropertyKey_MinAllowedFrameQP, value: 22 as CFNumber) }
    VTCompressionSessionPrepareToEncodeFrames(session)
    var encoderID: Unmanaged<CFTypeRef>?
    VTSessionCopyProperty(session, key: kVTCompressionPropertyKey_EncoderID, allocator: nil, valueOut: &encoderID)
    let id = encoderID?.takeRetainedValue() as? String
    log.info(
      "Encoder \(id ?? "?", privacy: .public) \(format.width)x\(format.height) \(fullChroma ? "4:4:4" : "4:2:0", privacy: .public) \(format.hdr ? "HDR" : "SDR", privacy: .public) at \(self.quality.bitrate) bps, frames over \(self.frameSpread) intervals\(self.fitsContent ? ", fitting content" : "", privacy: .public)"
    )
    encoder = (session, format, id == Self.intelGPUEncoder)
    return session
  }

  /// A session for frames `width` by `height`. Apple silicon takes low-latency rate control when a frame may take more
  /// than one interval to cross, as it spends what motion needs; at one it takes normal rate control, the only one that
  /// keeps to `rateLimits`. Intel's HEVC refuses low-latency rate control, so an Intel Mac runs without it, and takes
  /// the default encoder first, the T2's `hevc.ave` where there is one, which emits each frame as it comes. The Intel
  /// GPU's `hevc.gva` refuses to emit before it holds two frames, so each frame is flushed through it, at 50 to 60 ms a
  /// frame: it is for Macs without a T2, and for a default encoder that can't be made or whose encodes fail with
  /// `kVTPropertyNotSupportedErr` (crbug 580153607).
  private func makeSession(width: Int, height: Int) -> VTCompressionSession? {
    #if arch(x86_64)
    let intelGPU: [CFString: Any] = [kVTVideoEncoderSpecification_EncoderID: Self.intelGPUEncoder as CFString]
    return (useIntelGPUEncoder ? [intelGPU, [:]] : [[:], intelGPU])
      .firstNonNil { createSession(width: width, height: height, specification: $0) }
    #else
    return createSession(
      width: width, height: height,
      specification: frameSpread > 1 ? [kVTVideoEncoderSpecification_EnableLowLatencyRateControl: true] : [:]
    )
    #endif
  }

  private func createSession(width: Int, height: Int, specification: [CFString: Any]) -> VTCompressionSession? {
    var session: VTCompressionSession?
    let status = VTCompressionSessionCreate(
      allocator: nil, width: Int32(width), height: Int32(height), codecType: kCMVideoCodecType_HEVC,
      encoderSpecification: specification as CFDictionary,
      imageBufferAttributes: nil, compressedDataAllocator: nil, outputCallback: nil, refcon: nil,
      compressionSessionOut: &session
    )
    return status == noErr ? session : nil
  }

  // MARK: Quality

  private func change(_ step: RateStep) {
    let now = ContinuousClock.now
    let bitrate = Int(step.bitrate)
    var candidate = ladder(for: bitrate)
    // A smaller picture or 4:2:0 restarts the capture and looks worse for longer than a short dip in the network, so
    // they wait until the bitrate has stayed low for five seconds. Going back up is at once.
    if candidate.tierScale >= ladderScale && (candidate.quality.fullChroma || !quality.fullChroma) { shapeAllowed = now }
    if step.measured && now - shapeAllowed < .seconds(5) {
      let heldTier = max(candidate.tierScale, ladderScale)
      let heldChroma = candidate.quality.fullChroma || quality.fullChroma
      if heldTier != candidate.tierScale || heldChroma != candidate.quality.fullChroma {
        candidate = ladder(for: bitrate, forcingTierScale: heldTier, forcingFullChroma: heldChroma)
      }
    }
    let next = candidate.quality
    guard next != quality || candidate.tierScale != ladderScale else { return }
    let oldFps = quality.fps
    let reshaped = (next.fullChroma, candidate.tierScale) != (quality.fullChroma, ladderScale)
    if reshaped { rate.restarted() }
    log.notice("\(self.quality.summary, privacy: .public) → \(next.summary, privacy: .public)\(reshaped ? ", restarting the capture" : "", privacy: .public): \(step.because, privacy: .public)")
    ladderScale = candidate.tierScale
    quality = next
    if (oldFps <= 5) != (next.fps <= 5), let timer {
      let interval = tickInterval
      timer.schedule(deadline: .now() + interval, repeating: interval)
    }
    if let encoder {
      VTSessionSetProperty(encoder.session, key: kVTCompressionPropertyKey_AverageBitRate, value: next.bitrate as CFNumber)
      VTSessionSetProperty(encoder.session, key: kVTCompressionPropertyKey_DataRateLimits, value: rateLimits(next))
      VTSessionSetProperty(encoder.session, key: kVTCompressionPropertyKey_ExpectedFrameRate, value: next.fps as CFNumber)
    }
    if reshaped { reconfigure() }
    onQuality(next)
  }

  /// Keeps any `frameSpread` frame intervals to half of what `quality.bitrate` carries in them, so with the bitrate
  /// following the link a frame crosses it within about that many. Normal rate control only learns of a fast fling from
  /// the frame that overshoots: at the full share a fling of 250 px a frame opened at twice it, and Safari and Music at
  /// up to 4.4 times; at half, test flings stayed within 1.5 times. It doesn't cap a keyframe or a stream declared HLG;
  /// low-latency rate control ignores `DataRateLimits` altogether, and opens a fast scroll with frames of 3 to 4
  /// intervals at 90 Mbps.
  private func rateLimits(_ quality: StreamQuality) -> CFArray {
    let window = Double(frameSpread) / Double(quality.fps)
    return [NSNumber(value: Double(quality.bitrate) / 16 * window), NSNumber(value: window)] as CFArray
  }

  /// Pixel size and capture rectangle of `area` on the virtual display, which may still be changing mode: its native
  /// pixels, or as many as the phone shows where that is fewer. A shown simulator screen's pixels, upright, instead.
  private func captureBaseSize() -> (width: Int, height: Int, sourceRect: CGRect) {
    if let device {
      let size = device.size
      return device.orientation.isSideways ? (size.height, size.width, .zero) : (size.width, size.height, .zero)
    }
    let sourceRect = area.intersection(CGRect(origin: .zero, size: CGDisplayBounds(displayID).size))
    let native = CGDisplayCopyDisplayMode(displayID).map { max(1, $0.pixelWidth / max($0.width, 1)) } ?? 2
    let scale = min(Double(native), clientScale)
    return (
      width: max(2, Int((sourceRect.width * scale).rounded()) & ~1),
      height: max(2, Int((sourceRect.height * scale).rounded()) & ~1),
      sourceRect: sourceRect
    )
  }

  /// What to send at `bitrate`: below about 3 Mbps 30 frames a second, below 1.5 Mbps a smaller picture, and full
  /// chroma scaled by encoded pixel area (~16 Mbps at 4 MP, ~4 Mbps on small viewports).
  private func ladder(
    for bitrate: Int,
    forcingTierScale: Double? = nil,
    forcingFullChroma: Bool? = nil
  ) -> (quality: StreamQuality, tierScale: Double) {
    let base = captureBaseSize()
    let areaRatio = min(1.0, Double(base.width * base.height) / 4_000_000)
    // Thresholds assume at least 30 fps; when capped lower (such as 1 fps in Picture in Picture) each frame carries
    // `30 / maxFrameRate` times as many bits, keeping the current resolution and chroma from stepping down and
    // restarting capture without promoting them above what the unthrottled link earned.
    let capped = maxFrameRate < 30
    let budget = capped ? bitrate * 30 / max(maxFrameRate, 1) : bitrate
    let tier: Double = switch budget {
    case (ladderScale == 1 ? 1_500_000 : 2_000_000)...: 1.0
    case (ladderScale >= 0.75 ? 700_000 : 1_000_000)...: 0.75
    default: 0.5
    }
    let tierScale = forcingTierScale ?? (capped ? min(tier, ladderScale) : tier)
    let chromaDown = max(2_500_000, Int((10_000_000 * areaRatio).rounded()))
    let chromaUp = max(4_000_000, Int((16_000_000 * areaRatio).rounded()))
    let chroma = budget >= (quality.fullChroma ? chromaDown : chromaUp)
    // A simulator's picture is 4:2:0, the only chroma it has.
    let fullChroma = fullChromaAllowed && device == nil
      && (forcingFullChroma ?? (capped ? (quality.fullChroma && chroma) : chroma))
    let size = DisplaySize(
      width: max(2, Int(Double(base.width) * tierScale) & ~1),
      height: max(2, Int(Double(base.height) * tierScale) & ~1)
    )
    return (
      StreamQuality(
        bitrate: bitrate,
        fps: Int(frameRate(fps: UInt32(quality.fps), bitrate: Int64(budget), maxFps: UInt32(maxFrameRate))),
        fullChroma: fullChroma, scale: tierScale, hdr: quality.hdr, size: size
      ),
      tierScale
    )
  }

  private func reconfigure() {
    needsReconfigure = true
    guard !isReconfiguring, device == nil, let stream else { return }
    needsReconfigure = false
    isReconfiguring = true
    let next = configuration()
    Task { [weak self] in
      try? await stream.updateConfiguration(next)
      self?.queue.async { [weak self] in
        guard let self else { return }
        isReconfiguring = false
        needsKeyframe = true
        if needsReconfigure { reconfigure() }
      }
    }
  }

  private func configuration() -> SCStreamConfiguration {
    let configuration = SCStreamConfiguration()
    let base = captureBaseSize()
    configuration.width = quality.size.width
    configuration.height = quality.size.height
    configuration.sourceRect = base.sourceRect
    configuration.minimumFrameInterval = CMTime(value: 1, timescale: 60)
    configuration.pixelFormat = switch (quality.fullChroma, quality.hdr) {
    case (true, _): kCVPixelFormatType_444YpCbCr10BiPlanarFullRange
    case (false, true): kCVPixelFormatType_420YpCbCr10BiPlanarFullRange
    case (false, false): kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
    }
    // HLG in Display P3 comes out black wherever a color lies beyond P3, as Messages' sent bubbles and the glass over them
    // do on an HDR display; BT.2100 holds them.
    configuration.colorSpaceName = quality.hdr ? CGColorSpace.itur_2100_HLG : CGColorSpace.sRGB
    if quality.hdr { configuration.captureDynamicRange = .hdrCanonicalDisplay }
    // The phone draws the pointer where its finger put it, as `Blob.cursor` shapes it: one in the video would trail by
    // the whole round trip, and moving it alone would cost a frame.
    configuration.showsCursor = false
    configuration.queueDepth = 5
    return configuration
  }
}

private extension StreamQuality {
  /// As the log shows it: `30000 kbps 60 fps 4:4:4 2324x2008`.
  var summary: String {
    String(format: "%d kbps %d fps %@ %dx%d", bitrate / 1000, fps, fullChroma ? "4:4:4" : "4:2:0", size.width, size.height)
  }
}

public enum StreamerError: Error, CustomStringConvertible {
  case displayNotShareable
  case audioTapUnavailable

  public var description: String {
    switch self {
    case .displayNotShareable: "ScreenCaptureKit can't share the virtual display"
    case .audioTapUnavailable: "The Mac's sound can't be tapped"
    }
  }

  /// The case a client words for the person.
  public var failure: Failure {
    switch self {
    case .displayNotShareable: .virtualDisplay
    case .audioTapUnavailable: .audioRecording
    }
  }
}
