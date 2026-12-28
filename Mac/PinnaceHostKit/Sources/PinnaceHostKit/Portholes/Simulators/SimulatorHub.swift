import AppKit
import OSLog
import PinnaceProtocol
import SimulatorBridge

private let log = Logger.host("SimulatorHub")

/// The porthole onto the Mac's simulators, for every session: the list a client chooses from, the screen a session's
/// stream shows in place of the display, and what is done to a device besides touching it.
///
/// A simulator runs without a window, and nothing here opens or reads one: DeviceHub may be closed. Pictures, touches,
/// buttons and settings go through CoreSimulator, starting, files and the like through Xcode's `simctl`. CoreSimulator
/// answers synchronously, so everything is confined to `queue`.
public final class SimulatorHub: Porthole, @unchecked Sendable {
  public static let shared = SimulatorHub()

  public let info = simulatorsPorthole()

  /// A session, from its start to its end.
  private struct Viewer {
    /// The simulator its stream asked for, booted or not.
    var wanted: String?
    /// That simulator's screen while it is booted, the lit one of a device that folds. Each session has its own, as a
    /// screen gives its pictures to one.
    var screen: DeviceScreen?
    /// The list it was last sent, nil until it asks for one: from then on it is sent each change.
    var told: SimulatorsResponse?
    let show: @Sendable (DeviceScreen?) -> Void
    let send: @Sendable (SimulatorsResponse) -> Void
  }

  private struct Recording {
    let process: Process
    let session: UInt64
    var isEnding = false
  }

  private let queue = DispatchQueue(label: "PinnaceHost.simulators", qos: .userInitiated)
  /// Looks into Downloads, which may wait for the person at the Mac, off `queue`.
  private let saving = DispatchQueue(label: "PinnaceHost.simulators.saving", qos: .userInitiated)
  private var viewers: [UInt64: Viewer] = [:]
  /// Of the devices that fold and that a session wants, by UDID.
  private var litScreens: [String: LitScreen] = [:]
  /// The UDIDs of those last left half open from here. The device doesn't tell half open from open: one unfolded in
  /// Xcode's own window counts as open.
  private var halfOpen: Set<String> = []
  /// By the simulator's UDID.
  private var recordings: [String: Recording] = [:]
  /// Those waiting for `recordings` to be empty.
  private var finishing: [CheckedContinuation<Void, Never>] = []
  /// Whether CoreSimulator tells of changes, which it does from the first look at the simulators on.
  private var isFollowing = false

  private static var xcode: URL? { NSWorkspace.shared.urlForApplication(withBundleIdentifier: "com.apple.dt.Xcode") }

  // The Darwin notifications a simulator's system listens to, the first two with a state of 0 or 1.
  private static let slowAnimations = "com.apple.UIKit.SimulatorSlowMotionAnimationState"
  private static let enrollment = "com.apple.BiometricKit.enrollmentChanged"
  private static let face = "com.apple.BiometricKit_Sim.pearl."
  private static let finger = "com.apple.BiometricKit_Sim.fingerTouch."

  /// Whether this Mac has Xcode, and with it simulators.
  public var isAvailable: Bool { Self.xcode != nil }

  /// `show` is given the screen of the simulator `udid` whenever it boots, and nil when it shuts down or the session no
  /// longer wants it. Both closures are called on this class's own queue.
  public func join(
    _ id: UInt64, showing udid: String?,
    show: @escaping @Sendable (DeviceScreen?) -> Void, send: @escaping @Sendable (Data) -> Void
  ) {
    queue.async { [self] in
      viewers[id] = Viewer(wanted: udid, show: show, send: { send($0.encode()) })
      if udid != nil { update() }
    }
  }

  public func show(_ udid: String?, for id: UInt64) {
    queue.async { [self] in
      guard let viewer = viewers[id], viewer.wanted != udid else { return }
      viewers[id]?.wanted = udid
      if viewer.screen != nil {
        viewers[id]?.screen = nil
        viewer.show(nil)
      }
      update()
    }
  }

  public func receive(_ message: Data, from id: UInt64, operating: Bool) {
    switch decodeSimulatorsRequest(message: message) {
    case .list: list(for: id)
    case .control(let udid, let control) where operating: self.control(udid, control, from: id)
    case .control, nil: break
    }
  }

  /// Sends session `id` the list, now and whenever it changes.
  private func list(for id: UInt64) {
    queue.async { [self] in
      guard let viewer = viewers[id] else { return }
      let list = list(simulators(), for: viewer)
      viewers[id]?.told = list
      viewer.send(list)
    }
  }

  /// Forgets session `id`, and ends the recordings it started.
  public func leave(_ id: UInt64) {
    queue.async { [self] in
      guard viewers.removeValue(forKey: id) != nil else { return }
      recordings.filter { $0.value.session == id }.keys.forEach(endRecording)
      update()
    }
  }

  /// Does `control` to the simulator `udid` for session `id`, which is told of a failure and of a file that was saved.
  private func control(_ udid: String, _ control: SimulatorControl, from id: UInt64) {
    queue.async { [self] in
      // The one shown keeps the connection its buttons are pressed over.
      let shown = viewers[id]?.screen.flatMap { $0.simulator.identifier.uuidString == udid ? $0 : nil }
      guard let simulator = shown?.simulator ?? simulators().first(where: { $0.identifier.uuidString == udid })
      else { return fail("No simulator \(udid)", to: id) }
      // `simctl` doesn't choose between the screens of a device that folds.
      let display = shown.map { ["--display=\($0.picture.number)"] } ?? []
      @Sendable func finished(_ error: String?) {
        if let error { fail(error, to: id) }
      }
      func took(_ done: Bool) {
        guard done else { return fail("\(simulator.name) didn't take \(control)", to: id) }
        update()
      }
      switch control {
      case .boot: simctl(["boot", udid], ended: finished)
      case .shutDown: simctl(["shutdown", udid], ended: finished)
      case .home:
        // Runtimes without the buttons still go home this way, only not from the app switcher.
        guard !simulator.press(.home, times: 1) else { break }
        simctl(["launch", udid, "com.apple.springboard"], ended: finished)
      case .appSwitcher: took(simulator.press(.home, times: 2))
      case .lock: took(simulator.press(.side, times: 1))
      case .volumeUp: took(simulator.press(.volumeUp, times: 1))
      case .volumeDown: took(simulator.press(.volumeDown, times: 1))
      case .actionButton: took(simulator.press(.action, times: 1))
      case .shake: took(simulator.post("com.apple.UIKit.SimulatorShake"))
      case .memoryWarning: took(simulator.warnOfMemory())
      case .appearance: took(simulator.setDark(!simulator.isDark))
      case .textLarger: took(simulator.setTextSize(min(simulator.textSize + 1, 12)))
      case .textSmaller: took(simulator.setTextSize(max(simulator.textSize - 1, 1)))
      case .slowAnimations:
        took(simulator.post(Self.slowAnimations, state: simulator.state(of: Self.slowAnimations) == 0 ? 1 : 0))
      case .biometrics:
        took(simulator.post(Self.enrollment, state: simulator.state(of: Self.enrollment) == 0 ? 1 : 0))
      // A device has a face or a finger to recognize, and leaves the other's alone.
      case .biometricMatch: took(simulator.post(Self.face + "match") && simulator.post(Self.finger + "match"))
      case .biometricMismatch: took(simulator.post(Self.face + "nomatch") && simulator.post(Self.finger + "nomatch"))
      case .rotate:
        guard let screen = shown?.picture ?? simulator.screens().first
        else { return fail("\(simulator.name) can't be turned", to: id) }
        // An open one is made to be held wide, which is sideways to its inner screen.
        took(litScreens[udid] == nil
          ? simulator.turn(to: screen.orientation == .upright ? .topAtRight : .upright)
          : simulator.holdSideways(screen.orientation == (screen.number == 1 ? .upright : .topAtLeft)))
      case .foldClosed, .foldHalf, .foldOpen:
        if control == .foldHalf { halfOpen.insert(udid) } else { halfOpen.remove(udid) }
        // The angles Xcode's own window has for these.
        took(simulator.fold(to: control == .foldClosed ? 0 : control == .foldHalf ? 130 : 180))
      case .screenshot:
        save(simulator.name + ".png", for: id) { [self] file in
          simctl(["io", udid, "screenshot"] + display + [file.path]) { [self] error in
            keep(file, as: simulator.name + ".png", for: id, error: error)
          }
        }
      case .record:
        guard recordings[udid] == nil else { return endRecording(udid) }
        save(simulator.name + ".mov", for: id) { [self] file in
          // Two presses in a row may both have looked into Downloads: the second then ends what the first began.
          guard recordings[udid] == nil else { return endRecording(udid) }
          let process = simctl(["io", udid, "recordVideo"] + display + [file.path]) { [self] error in
            recordings[udid] = nil
            keep(file, as: simulator.name + ".mov", for: id, error: error)
            update()
            guard recordings.isEmpty else { return }
            finishing.forEach { $0.resume() }
            finishing = []
          }
          guard let process else { return }
          recordings[udid] = Recording(process: process, session: id)
          // The session may have ended while Downloads was looked into.
          if viewers[id] == nil { endRecording(udid) }
          update()
        }
      }
    }
  }

  /// Ends every recording and returns once their files are kept: `simctl` would go on recording after the host quits.
  public func finish() async {
    await withCheckedContinuation { finished in
      queue.async { [self] in
        guard !recordings.isEmpty else { return finished.resume() }
        finishing.append(finished)
        recordings.keys.forEach(endRecording)
      }
    }
  }

  /// The simulators that run or once did, booted ones first. The rest are the models Xcode comes with, which its own
  /// window leaves out too; where nothing was ever booted they are all there is.
  private func simulators() -> [Simulator] {
    guard let xcode = Self.xcode else { return [] }
    if !isFollowing {
      isFollowing = true
      Simulator.followSimulators(ofXcode: xcode, queue: queue) { [weak self] in self?.update() }
    }
    let all = Simulator.simulators(ofXcode: xcode)
    let used = all.filter { $0.isBooted || $0.wasUsed }
    return (used.isEmpty ? all : used).sorted { one, other in
      if one.isBooted != other.isBooted { return one.isBooted }
      let order = one.name.localizedStandardCompare(other.name)
      if order != .orderedSame { return order == .orderedAscending }
      return (one.system, one.identifier.uuidString) < (other.system, other.identifier.uuidString)
    }
  }

  private func list(_ simulators: [Simulator], for viewer: Viewer) -> SimulatorsResponse {
    .listed(
      simulators: simulators.map {
        let udid = $0.identifier.uuidString
        let on: [(control: SimulatorControl, isOn: Bool)] = $0.isBooted
          ? [
            (.record, recordings[udid] != nil),
            (.appearance, $0.isDark),
            (.biometrics, $0.state(of: Self.enrollment) != 0),
            (.slowAnimations, $0.state(of: Self.slowAnimations) != 0),
          ] : []
        let pose = litScreens[udid]?.number.map {
          $0 == 1 ? SimulatorControl.foldClosed : halfOpen.contains(udid) ? .foldHalf : .foldOpen
        }
        return SimulatorInfo(
          udid: udid, name: $0.name, system: $0.system, isBooted: $0.isBooted,
          on: on.filter(\.isOn).map(\.control) + [pose].compactMap(\.self))
      },
      shown: viewer.screen == nil ? nil : viewer.wanted)
  }

  /// Gives each session the screen of the simulator it wants once that is booted, another when a device that folds lights
  /// its other one, takes it away once the device isn't booted, and sends the list to those that follow it. Called on
  /// every change CoreSimulator tells of, of which a boot has several.
  private func update() {
    guard viewers.values.contains(where: { $0.wanted != nil || $0.told != nil }) else {
      litScreens = [:]
      return
    }
    let simulators = simulators()
    let booted = simulators.filter(\.isBooted).map(\.identifier.uuidString)
    litScreens = litScreens.filter { udid, _ in
      booted.contains(udid) && viewers.values.contains { $0.wanted == udid }
    }
    for (id, var viewer) in viewers {
      let device = simulators.first { $0.isBooted && $0.identifier.uuidString == viewer.wanted }
      if let device, let screen = screen(of: device, insteadOf: viewer.screen) {
        log.notice(
          "Showing screen \(screen.picture.number) of \(device.name, privacy: .public) to \(id, privacy: .public)")
        viewer.screen = screen
        viewer.show(screen)
      } else if device == nil, viewer.screen != nil {
        viewer.screen = nil
        viewer.show(nil)
      }
      let list = list(simulators, for: viewer)
      if let told = viewer.told, told != list {
        viewer.told = list
        viewer.send(list)
      }
      viewers[id] = viewer
    }
  }

  /// The screen of `device` to show from now on, nil when that is `shown` or isn't known yet.
  private func screen(of device: Simulator, insteadOf shown: DeviceScreen?) -> DeviceScreen? {
    let udid = device.identifier.uuidString
    let lit = litScreens[udid]
    if let shown, lit == nil || lit?.number == shown.picture.number { return nil }
    let screens = device.screens()
    guard screens.count > 1 else { return screens.first.map { DeviceScreen(simulator: device, picture: $0) } }
    guard let lit else {
      litScreens[udid] = LitScreen(of: screens, on: queue) { [weak self] in self?.update() }
      return nil
    }
    // The device stays the same object, which keeps the connection its touches go over.
    return screens.first { $0.number == lit.number }
      .map { DeviceScreen(simulator: shown?.simulator ?? device, picture: $0) }
  }

  private func fail(_ detail: String, to id: UInt64) {
    log.error("\(detail, privacy: .public)")
    viewers[id]?.send(.failed(failure: .other(detail: detail)))
  }

  /// `simctl` ends a recording's file on an interrupt; a second one would cut it short.
  private func endRecording(_ udid: String) {
    guard let recording = recordings[udid], !recording.isEnding else { return }
    recordings[udid]?.isEnding = true
    recording.process.interrupt()
  }

  /// Gives `make` a place to write a file to, if Downloads will take it.
  private func save(_ name: String, for id: UInt64, _ make: @escaping @Sendable (URL) -> Void) {
    saving.async { [self] in
      let isOpen = Downloads.isOpen()
      queue.async { [self] in
        guard isOpen else { return fail("Downloads can't be opened on the Mac", to: id) }
        make(FileManager.default.temporaryDirectory.appending(path: "Pinnace-\(UUID().uuidString)-\(name)"))
      }
    }
  }

  /// Moves what `simctl` wrote into Downloads. A recording's file is whole even when its device shut down under it.
  private func keep(_ file: URL, as name: String, for id: UInt64, error: String?) {
    guard FileManager.default.fileExists(atPath: file.path), let kept = Downloads.keep(file, as: name) else {
      return fail(error ?? "\(name) couldn't be saved in Downloads", to: id)
    }
    viewers[id]?.send(.saved(file: kept))
  }

  /// Runs `simctl`, and calls `ended` on `queue` with what it said if it failed.
  @discardableResult
  private func simctl(_ arguments: [String], ended: @escaping @Sendable (String?) -> Void) -> Process? {
    guard let developer = Self.xcode?.appending(path: "Contents/Developer") else {
      ended("Xcode is gone")
      return nil
    }
    let process = Process()
    process.executableURL = developer.appending(path: "usr/bin/simctl")
    process.arguments = arguments
    process.environment = ProcessInfo.processInfo.environment.merging(["DEVELOPER_DIR": developer.path]) { $1 }
    let errors = Pipe()
    process.standardOutput = FileHandle.nullDevice
    process.standardError = errors
    process.terminationHandler = { [queue] process in
      let said = String(decoding: errors.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
      let failed = process.terminationStatus != 0
      queue.async { ended(failed ? said.trimmingCharacters(in: .whitespacesAndNewlines) : nil) }
    }
    do {
      try process.run()
    } catch {
      ended(error.localizedDescription)
      return nil
    }
    return process
  }
}
