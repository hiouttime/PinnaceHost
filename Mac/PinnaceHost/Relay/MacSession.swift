import Dispatch
import Foundation
import os
import PinnaceCore
import PinnaceHostKit
import PinnaceProtocol

private nonisolated let log = Logger.host("MacSession")

/// One phone's session on this Mac: its stream, and what it sends for the Mac to do. The core runs the connection and
/// calls this in order; what belongs to the stage goes on to `HostModel`.
nonisolated final class MacSession: HostSession, @unchecked Sendable {
  /// What the phone does to the Mac, in the order it did.
  enum Act: Sendable {
    /// The phone operates the Mac from now on, or no longer does.
    case operate(Bool)
    case input(InputEvent)
    case text(String)
    /// Files kept in Downloads go on the pasteboard, by name.
    case copyFiles([String])
    case drag(DragRequest)
    /// A finger on the simulator screen the stream showed when it came, at fractions of its picture.
    case touch(DeviceScreen, finger: UInt8, phase: TouchPhase, x: Double, y: Double)
    /// The stream no longer shows this screen, so the fingers still on it are lifted.
    case touchesEnded(DeviceScreen)
  }

  let link: SessionLink
  /// The core's number for the connection.
  let id: UInt64
  private unowned let model: HostModel
  private let options: SessionOptions
  /// The stream's own queue, which confines everything below.
  private let queue: DispatchQueue
  private let streamer: ScreenStreamer
  /// The screen of the simulator the phone's stream asked for (`StreamOptions.porthole`), while that is booted.
  private var device: DeviceScreen?
  /// Set once `streamer.start()` has returned, so a device replaces the display only after the display's capture runs.
  private var capturing = false
  private var ended = false
  /// Handed on by a single task, so a press never overtakes the move before it; a slow request never holds one up.
  private let acts: AsyncStream<Act>.Continuation
  /// What crosses the connection as files, either way. What the phone sends is kept in Downloads.
  let files: HostFiles

  @MainActor init(link: SessionLink, model: HostModel, options: SessionOptions, stage: VirtualDisplay) {
    self.link = link
    self.model = model
    self.options = options
    id = link.id()
    queue = DispatchQueue(label: "PinnaceHost.session.\(id)", qos: .userInteractive)
    streamer = ScreenStreamer(
      displayID: stage.id, area: stage.shownArea, clientScale: options.display.scale, options: options.stream,
      desktop: stage.desktop, fullChromaAllowed: options.fullChroma, hdrAllowed: options.hdr && stage.highDynamicRange,
      queue: queue, link: link,
      pointerSet: { [weak model] in Task { @MainActor in model?.pointerShape.check() } }
    )
    files = HostFiles(link: link, downloads: DownloadsFolder())
    let (stream, acts) = AsyncStream.makeStream(of: Act.self)
    self.acts = acts
    Task { @MainActor [id, weak model] in
      for await act in stream { model?.take(act, from: id) }
    }
  }

  /// The part of the stage the stream shows changed, and so may have the kind of display it is.
  func stageChanged(to area: CGRect, desktop: Bool) {
    queue.async { [self] in
      streamer.setDesktop(desktop)
      streamer.areaChanged(to: area)
    }
  }

  // MARK: - HostSession

  func started() {
    Task { @MainActor [model, link] in await model.sessionStarted(link) }
    queue.async { [self] in
      for porthole in portholes {
        porthole.join(
          id, showing: options.stream.item(of: porthole),
          show: { [weak self] screen in self?.queue.async { [weak self] in self?.show(screen) } },
          send: { [link, id = porthole.info.id] in link.control(response: .porthole(id: id, message: $0)) })
      }
      // The camera and microphone are taken over from any other session; the phone is asked for them while apps read them.
      CameraFeed.shared.claim(
        id, requestKeyframe: { [link] in link.control(response: .requestCameraKeyframe) },
        want: { [link] in link.wantCamera(camera: $0) })
      MicrophoneFeed.shared.claim(id, phoneRecords: options.captures.contains(.microphone)) { [link] in
        link.wantMicrophone(wanted: $0)
      }
    }
    Task { [self] in
      do {
        try await streamer.start()
        queue.async { [self] in
          capturing = true
          streamer.show(device)
        }
      } catch {
        log.error("Capture failed: \(error, privacy: .public)")
        link.fail(failure: Failure(error))
      }
    }
  }

  func operate(operating: Bool) {
    acts.yield(.operate(operating))
  }

  func request(request: ControlRequest) {
    switch request {
    case .resizeDisplay(let display):
      // Taken up by the `stageChanged` the resize leads to.
      queue.async { [self] in streamer.clientScale = display.scale }
    case .requestKeyframe:
      return queue.async { [self] in streamer.requestKeyframe() }
    case .setStream(let options):
      return queue.async { [self] in
        streamer.setStream(options)
        portholes.forEach { $0.show(options.item(of: $0), for: id) }
      }
    case .text(let text):
      acts.yield(.text(text))
      return
    case .copyFiles(let names):
      acts.yield(.copyFiles(names))
      return
    case .drag(let request):
      acts.yield(.drag(request))
      return
    default:
      break
    }
    Task { @MainActor [model, link] in await model.handle(request, from: link) }
  }

  func input(event: InputEvent) {
    guard case .touch(let x, let y, let finger, let phase) = event else {
      acts.yield(.input(event))
      return
    }
    queue.async { [self] in
      if let device { acts.yield(.touch(device, finger: finger, phase: phase, x: x, y: y)) }
    }
  }

  func report(report: ReceiverReport) {
    queue.async { [self] in streamer.report(report) }
  }

  func microphone(packet: Data, lost: UInt32) {
    MicrophoneFeed.shared.play(packet, from: id)
  }

  func camera(packet: Data) {
    if let packet = VideoPacket(packet) { CameraFeed.shared.decode(packet, from: id) }
  }

  func file(message: FileMessage) {
    files.receive(message: message)
  }

  func end(left: Bool) {
    // After `started`, which claims these on the queue too.
    queue.async { [self] in
      ended = true
      streamer.stop()
      CameraFeed.shared.leave(id)
      MicrophoneFeed.shared.leave(id)
      portholes.forEach { $0.leave(id) }
      acts.finish()
    }
    files.stop()
    Task { @MainActor [model, id] in model.endSession(id, left: left) }
  }

  /// Shows a simulator's screen in place of the display, or the display again.
  private func show(_ screen: DeviceScreen?) {
    guard !ended else { return }
    if let device { acts.yield(.touchesEnded(device)) }
    device = screen
    if capturing { streamer.show(screen) }
  }
}

/// The user's Downloads folder, for the core to keep files in.
private nonisolated final class DownloadsFolder: HostDownloads {
  func isOpen() -> Bool { Downloads.isOpen() }
  func keep(path: String, name: String) -> String? { Downloads.keep(URL(filePath: path), as: name) }
}

extension SessionOptions {
  /// What this Mac sends for a request. Intel Macs send SDR 4:2:0 only: VideoToolbox offers no 4:4:4 HEVC there, and
  /// their 10-bit encoders aren't probed. The display is made SDR too, so the picture and the screen agree.
  nonisolated var sentByThisMac: SessionOptions {
    #if arch(x86_64)
    var sent = self
    sent.fullChroma = false
    sent.hdr = false
    return sent
    #else
    return self
    #endif
  }
}
