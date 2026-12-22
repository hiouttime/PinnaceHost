import AppKit
import ApplicationServices
import Foundation
import IOKit.pwr_mgt
import Observation
import OSLog
import PinnaceHostKit
import PinnaceProtocol

private let log = Logger.host("AppLauncher")
/// Session ends and how long giving the Mac back takes, at notice level so they're kept on disk:
/// `log show --last 1h --predicate 'category == "Session" OR category == "AppLauncher"'`.
private let sessionLog = Logger.host("Session")

/// Runs the relay and the sessions phones begin over it: who watches the stage and who operates the Mac, the stage
/// itself and its spare, the privacy screen, and keeping the Mac awake. What happens on the stage is `StageWindows`'s,
/// `StagePointer`'s and `FrontAppFeed`'s.
@Observable
final class HostModel {
  /// Which phones may connect; nil when this Mac's key can't be read or made.
  let trust: DeviceTrust?
  private(set) var relayPort: UInt16?
  private(set) var relayFailure: RelayFailure?
  private(set) var activeSessionCount = 0
  /// Displays ColorSync keeps that aren't connected, once there are enough to make apps hang coming forward; else 0.
  private(set) var disconnectedDisplays = 0
  private let launcher = AppLauncher()
  private let agents = AgentHub()
  private let privacyScreen = PrivacyScreen()
  private let pointer = StagePointer()
  /// The pointer's shape, which the operating phone draws: the stream leaves the pointer out.
  @ObservationIgnored private var pointerShape: PointerShape!
  private var keys = KeyInjector()
  /// The display every session shows, made at the size of the first one's phone; the operating session's phone resizes
  /// it.
  private var stage: VirtualDisplay?
  /// The windows shown on the stage.
  @ObservationIgnored private var windows: StageWindows!
  /// The frontmost app's menu bar, Touch Bar and text input, for the phones; made while a display session runs.
  @ObservationIgnored private var frontApp: FrontAppFeed?
  /// Tells the operating phone of the Mac's authentication prompt, which it can answer in place of the Mac.
  @ObservationIgnored private var authPrompt: AuthPromptFeed?
  /// Keeps the Mac's pasteboard and the operating phone's in step; made while a display session runs.
  @ObservationIgnored private var pasteboard: PasteboardFeed?
  /// Makes `stage` while sessions begin without one; they all wait for it.
  private var stageMaking: Task<Void, Never>?
  /// Sessions waiting for `stage`, which leave the set if their phone goes meanwhile.
  private var startingSessions: Set<UUID> = []
  /// The sessions showing `stage`, with their device's key and name, empty when the Mac doesn't know it: the phones word
  /// that themselves.
  private var viewers: [UUID: (key: String, name: String)] = [:]
  /// The one session operating the Mac. The others watch: their input, launches, presses and unlocking are ignored, as
  /// two phones operating at once would fight over the pointer, the keys held and the window shown.
  private var controller: UUID?
  private var pendingResize: DisplayRequest?
  private var isResizingStage = false
  /// The display of the last session to end, kept `spareTime` for the phone to come back to, as after a dropped
  /// connection.
  private var spareDisplay: VirtualDisplay?
  private var spareRelease: Task<Void, Never>?
  /// Where the Mac's pointer was when the first session began, for it to go back to when the last one ends.
  private var pointerHome: CGPoint?
  /// Whether the screen was locked when the first session began, so it is locked again when the last one ends.
  private var relocks = false
  /// The phone whose dropped session keeps the stage for it to come back to, the Mac unlocked if it was: its key, and the
  /// timer ending the hold. Only while there are no viewers; see `startHold`.
  private var held: (key: String, timer: Task<Void, Never>)?
  /// Whether a phone has the stage: a session runs, or a dropped one is held.
  private var hasSessions: Bool { !viewers.isEmpty || held != nil }
  /// Putting the stage away, which the next session waits for: it locks the Mac before the next one reads `relocks`.
  private var teardown: Task<Void, Never>?
  /// Keeps the Mac's displays awake while any phone is connected, a sleeping Mac drawing nothing to capture, and until
  /// the spare display is gone, since WindowServer puts off taking a display away while they sleep: one let go then
  /// would stay until someone woke the Mac. The privacy screen keeps them black meanwhile.
  private var displayAwake: IOPMAssertionID = 0
  /// Keeps the Mac off its input methods where the phone types, as it types with its own: everywhere while any phone is
  /// connected, or on an extended display only while the focused window is on it; see `followKeyboardFocus`.
  @ObservationIgnored private var keyboardLayout: KeyboardLayoutHold?
  /// Reading where the focused window is, for `keyboardLayout`.
  @ObservationIgnored private var keyboardFocus: Task<Void, Never>?
  @ObservationIgnored private var dock: DockHold?
  /// Reports the frontmost app's changes while a display session runs. Made once, so its Accessibility tree writes stay in
  /// order from one session to the next.
  @ObservationIgnored private var focusWatcher: FocusWatcher!
  private var relayServer: RelayServer?
  @ObservationIgnored private var afarResponder: AfarResponder?
  /// Connecting from afar on the same iCloud account via CloudKit + silent APNs pushes; nil in builds without iCloud.
  @ObservationIgnored private(set) var cloudKitChannel: CloudKitSignalChannel?
  /// Embedded userspace Tailscale / Headscale overlay node; nil without this Mac's key.
  @ObservationIgnored private(set) var tailscale: TailscaleAccess?
  /// Connecting from afar through Cloudflare; nil without this Mac's key or a Cloudflare OAuth client in the build.
  @ObservationIgnored private(set) var remote: RemoteAccess?
  /// Optional; installed from the setup window.
  @ObservationIgnored let camera = CameraExtension()
  /// Optional; installed from the setup window.
  @ObservationIgnored let microphone = MicrophoneDriver()
  @ObservationIgnored private let updater: HostUpdater

  /// Whether restarting now would cut someone off: a phone other than the one with `key` (any phone, for nil) has a
  /// session, a held one or a watched thread, or a session is starting or ending, or the pairing window is open.
  func isBusy(except key: String?) async -> Bool {
    if !startingSessions.isEmpty || teardown != nil || trust?.isPairingOpen == true { return true }
    if viewers.values.contains(where: { $0.key != key }) || held.map({ $0.key != key }) == true { return true }
    let watching = await agents.watchingSessions
    return watching.contains { relayServer?.admittedKeys[$0] != key }
  }

  init(updater: HostUpdater = HostUpdater()) {
    self.updater = updater
    trust = DeviceIdentity.load(tag: (Bundle.main.bundleIdentifier ?? "PinnaceHost") + ".identity")
      .map(DeviceTrust.init(identity:))
    updater.isBusy = { [weak self] key in await self?.isBusy(except: key) ?? false }
    focusWatcher = FocusWatcher { [weak self] in self?.handleFocus($0) }
    pointerShape = PointerShape { [weak self] png in
      guard let self, let controller else { return }
      relayServer?.send(.cursor(png: png), to: controller)
    }
    windows = StageWindows(
      stage: { [weak self] in self?.stage },
      tellController: { [weak self] in self?.tellController($0) },
      onDisplayChanged: { [weak self] in
        guard let self, let stage else { return }
        relayServer?.areaChanged(to: stage.shownArea)
        frontApp?.followFocus()
      },
      // A window the launcher opens comes onto an extended display after its app came forward.
      onPlaced: { [weak self] in
        self?.frontApp?.followFocus()
        self?.followKeyboardFocus()
      }
    )
    Task { [weak self] in
      await self?.agents.setSender { [weak self] response in
        Task { @MainActor [weak self] in self?.relayServer?.broadcastAdmitted(response) }
      }
    }
    // Accessibility and Screen Recording are asked for in the setup window, not here.
    Task.detached(priority: .utility) { TouchBarSymbols.prepare() }
    relayFailure = trust == nil ? .keyUnavailable : nil
    if let trust {
      startRelay(trust: trust)
      tailscale = TailscaleAccess { [weak self] node in
        self?.relayServer?.setTailnet(node)
      }
      let responder = AfarResponder { [weak self] agent, ufrag, pwd in
        try await self?.relayServer?.answer(agent, remoteUfrag: ufrag, remotePwd: pwd)
      }
      afarResponder = responder
      if let container = trust.containerIdentifier {
        cloudKitChannel = CloudKitSignalChannel(
          containerIdentifier: container,
          deviceKey: trust.identity.key,
          hasSessions: { [weak self] in self?.hasSessions ?? false },
          responder: responder
        )
      }
      remote = RemoteAccess(
        deviceKey: trust.identity.key,
        hasSessions: { [weak self] in self?.hasSessions ?? false },
        responder: responder
      )
    }
    Task {
      let count = await Task.detached(priority: .utility) { VirtualDisplay.disconnectedColorSyncDisplays() }.value
      // The host's own displays account for at most 4, real ones a few more. With 4 an app coming forward right after
      // a display change hung about 1 s, with 181 about 10 s.
      guard count > 16 else { return log.notice("ColorSync keeps \(count) disconnected displays") }
      log.error("ColorSync keeps \(count) disconnected displays; apps coming forward will hang for seconds")
      disconnectedDisplays = count
    }
    // A display coming, going or changing size needs its cover to follow.
    Task {
      for await _ in NotificationCenter.default.notifications(named: NSApplication.didChangeScreenParametersNotification) {
        applyPrivacyScreen()
      }
    }
    Task {
      for await _ in DistributedNotificationCenter.default().notifications(named: ScreenLock.didLock) {
        relayServer?.broadcast(.screenLock(user: await LocalMac.user()))
        // A lock that isn't ours, by the user or the screen saver, ends a hold; the Mac is locked already.
        endHold(because: "screen locked")
      }
    }
    Task {
      for await _ in DistributedNotificationCenter.default().notifications(named: ScreenLock.didUnlock) {
        relayServer?.broadcast(.screenLock(user: nil))
      }
    }
    Task {
      for await _ in NSWorkspace.shared.notificationCenter.notifications(named: NSWorkspace.willSleepNotification) {
        endHold(because: "sleep")
      }
    }
    // Quitting takes the stage with it, and the windows on it would land wherever macOS puts them, the Mac left
    // unlocked and its pointer on a display gone: the sessions end as if their phones had left, starting ones too, and a
    // hold ends with the stage.
    HostAppDelegate.beforeQuit = { [weak self] in
      guard let self, !startingSessions.isEmpty || hasSessions || teardown != nil else { return nil }
      return Task {
        for id in self.startingSessions.union(self.viewers.keys) { await self.endSession(id: id, deliberate: true) }
        self.endHold(because: "quit")
        await self.teardown?.value
      }
    }
  }

  /// Shows session `id` the stage, making it first, or reusing the display a session left a moment ago, and blacks the
  /// Mac's displays out. With `.control` the session operates the Mac from now on, and the one that did watches.
  func beginSession(id: UUID, options: SessionOptions, role: SessionRole, key: String) async throws -> RelayServer.SessionStart {
    guard CGPreflightScreenCaptureAccess() else { throw HostFailure.screenRecording }
    startingSessions.insert(id)
    defer { startingSessions.remove(id) }
    // Another phone's hold ends first, locking the Mac: a phone that didn't hold it has to unlock it.
    if let held, held.key != key { endHold(because: "another phone") }
    // A stage being put away is waited for, so `relocks` is read only once its lock is done.
    await teardown?.value
    spareRelease?.cancel()
    var activity: IOPMAssertionID = 0
    IOPMAssertionDeclareUserActivity("Pinnace" as CFString, kIOPMUserActiveLocal, &activity)
    if displayAwake == 0 {
      IOPMAssertionCreateWithName(
        kIOPMAssertionTypePreventUserIdleDisplaySleep as CFString, IOPMAssertionLevel(kIOPMAssertionLevelOn),
        "Pinnace" as CFString, &displayAwake
      )
    }
    if stage == nil {
      let making = stageMaking ?? Task {
        defer { stageMaking = nil }
        windows.stageWillBeMade()
        if let spareDisplay, spareDisplay.highDynamicRange == options.hdr {
          self.spareDisplay = nil
          await spareDisplay.resize(to: options.display)
          stage = spareDisplay
          return
        }
        // A spare of the other dynamic range, the phone's HDR setting changed since, goes first.
        spareDisplay = nil
        stage = await VirtualDisplay(options.display, highDynamicRange: options.hdr)
      }
      stageMaking = making
      await making.value
    }
    guard let stage else { throw HostFailure.virtualDisplay }
    // The session ended while the stage was made, and `endSession` found nothing to end: left in, the stage would keep
    // the privacy screen up for good, if no other session shows it.
    guard startingSessions.contains(id) else {
      // A stage a hold keeps stays up for the phone that held it.
      if !hasSessions, startingSessions.isEmpty {
        self.stage = nil
        keepSpare(stage)
        applyPrivacyScreen()
      }
      throw CancellationError()
    }
    if !hasSessions {
      pointerHome = CGEvent(source: nil)?.location
      relocks = ScreenLock.isLocked
      startFrontWatch()
    }
    // The phone held for is back: the Mac stays as it is, and its hold ends here, without a lock.
    releaseHold()
    viewers[id] = (key, trust?.displayName(for: key, fallback: "") ?? "")
    activeSessionCount = viewers.count
    // Told to the others now, and to this one with `sessionReady`.
    if role == .control { takeControl(for: id) }
    applyPrivacyScreen()
    return RelayServer.SessionStart(
      displayID: stage.id, display: stage.viewport, area: stage.shownArea,
      highDynamicRange: stage.highDynamicRange, desktop: stage.desktop, controller: controller(seenBy: id),
      showsWindow: windows.showsWindow, closeButton: windows.closeButton, cursor: pointerShape.png
    )
  }

  /// Makes session `id` the one operating the Mac, and tells every session.
  private func takeControl(for id: UUID) {
    guard viewers[id] != nil, controller != id else { return }
    // Whatever the last one held would stay held, under the new one's fingers.
    pointer.releaseButtons()
    keys.releaseModifiers()
    controller = id
    announceController()
    tellController(.closeButton(rect: windows.closeButton))
    // A session just starting hears of it with `sessionReady`, from `SessionStart.cursor`.
    pointerShape.handOver()
    // The new one's keyboard follows the input focus is in, which it has not been told of.
    frontApp?.handOverTextInput()
    authPrompt?.handOver()
  }

  private func announceController() {
    viewers.keys.forEach { id in
      relayServer?.send(.controller(controller: controller(seenBy: id), showsWindow: windows.showsWindow), to: id)
    }
  }

  private func controller(seenBy id: UUID) -> Controller {
    guard let controller else { return .nobody }
    return controller == id ? .you : .other(name: viewers[controller]?.name ?? "")
  }

  /// Sends what only the operating session acts on: its window closing, a window coming in its place, the input focus.
  private func tellController(_ response: ControlResponse) {
    guard let controller else { return }
    relayServer?.send(response, to: controller)
  }

  func resize(session id: UUID, to display: DisplayRequest) async {
    guard id == controller, stage != nil else { return }
    pendingResize = display
    guard !isResizingStage else { return }
    isResizingStage = true
    defer { isResizingStage = false }
    while let target = pendingResize, let stage {
      pendingResize = nil
      windows.stageWillResize()
      await stage.resize(to: target)
      guard pendingResize == nil else { continue }
      applyPrivacyScreen()
      await windows.stageResized()
      relayServer?.displayResized(to: stage.viewport, area: stage.shownArea, desktop: stage.desktop)
      frontApp?.followFocus()
    }
  }

  /// Ends session `id`. When the last one ends, its stage is put away: the windows back, and the Mac locked if a phone had
  /// unlocked it. A phone that dropped rather than left (not `deliberate`) holds that Mac for `holdTime` instead.
  func endSession(id: UUID, deliberate: Bool) async {
    await agents.endSession(id)
    guard let viewer = viewers.removeValue(forKey: id) else {
      startingSessions.remove(id)
      return
    }
    activeSessionCount = viewers.count
    if controller == id {
      controller = nil
      pendingResize = nil
      // A phone gone mid-drag or with a modifier down would leave it held, and the Mac's own clicks and typing with it.
      pointer.releaseButtons()
      keys.releaseModifiers()
      announceController()
    }
    guard viewers.isEmpty, stage != nil else { return }
    if !deliberate, !ScreenLock.isLocked {
      startHold(key: viewer.key)
      return
    }
    putStageAway(because: deliberate ? "left" : "dropped")
  }

  /// Takes the stage off the Mac's displays now and the windows back to the Mac's own. The privacy cover stays up until
  /// they are back. `teardown` is what the next session waits for, and it locks the Mac if a phone had unlocked it.
  private func putStageAway(because reason: String) {
    guard let stage else { return }
    let start = ContinuousClock.now
    self.stage = nil
    // Left on the stage, kept as the spare, the pointer would keep the Mac's attention on a display nobody sees: the
    // menu bar, the Dock and the windows of apps brought up next would go there. A posted move, unlike a warp, also
    // moves that attention.
    if let pointerHome, let location = CGEvent(source: nil)?.location, CGDisplayBounds(stage.id).contains(location) {
      pointer.move(to: pointerHome)
    }
    pointerHome = nil
    // Under the privacy cover and before the lock, since a locked Mac lists no windows to Accessibility. The focus watch
    // stops first, so a hung app's tree write doesn't hold the windows up; it is awaited after them.
    let releasing = stopFrontWatch()
    teardown = Task {
      defer { teardown = nil }
      let restored = await windows.restoreAll(offStage: CGDisplayBounds(stage.id))
      // Before the cover comes off, so the Mac a phone unlocked is never left open at the desk.
      if relocks, !ScreenLock.isLocked {
        ScreenLock.lock()
        // Asked for, not yet shown: a session that begins meanwhile reads `relocks` only once the lock is.
        for _ in 0..<20 where !ScreenLock.isLocked { try? await Task.sleep(for: .milliseconds(100)) }
      }
      // Kept as the spare only once the windows are back: its five seconds would otherwise run out during a slow restore.
      keepSpare(stage)
      applyPrivacyScreen()
      sessionLog.notice("Stage put away (\(reason, privacy: .public)): \(restored) windows restored; Mac uncovered in \(ContinuousClock.now - start, privacy: .public)")
      await releasing.value
    }
  }

  /// Keeps the stage for `key`'s phone to come back to, as after a dropped connection, with the cover up, for `holdTime`.
  /// The Mac's own keyboard, pointer or trackpad ends it sooner, locking the Mac if the phone unlocked it. That input is
  /// noticed, not stopped: what is typed before the lock shows reaches the stage's front app.
  private func startHold(key: String) {
    let timer = Task { @MainActor [weak self] in
      let start = ContinuousClock.now
      // kCGAnyInputEventType, which Swift doesn't import.
      let anyInput = CGEventType(rawValue: ~0)!
      while !Task.isCancelled {
        try? await Task.sleep(for: .milliseconds(250))
        guard let self else { return }
        let elapsed = ContinuousClock.now - start
        // The Mac's devices last used since the hold began.
        if .seconds(CGEventSource.secondsSinceLastEventType(.hidSystemState, eventType: anyInput)) < elapsed {
          self.endHold(because: "local input")
          return
        }
        if elapsed >= Self.holdTime {
          self.endHold(because: "hold expired")
          return
        }
      }
    }
    held = (key, timer)
    applyPrivacyScreen()
  }

  /// Ends a hold for good: the stage is put away, and the Mac locks again if it was locked for the phone.
  private func endHold(because reason: String) {
    guard held != nil else { return }
    releaseHold()
    putStageAway(because: reason)
  }

  /// Stops the hold's timer, leaving the stage up.
  private func releaseHold() {
    held?.timer.cancel()
    held = nil
  }

  /// Follows the frontmost app while a display session runs, so an idle Mac runs no Touch Bar simulator and turns no app's
  /// Accessibility tree on.
  private func startFrontWatch() {
    frontApp = FrontAppFeed(
      stageArea: { [weak self] in self?.stage?.area },
      // Every caller of these replies runs on the main actor, so the sends stay in the order they were made.
      broadcast: Reply(
        control: { [weak self] response in MainActor.assumeIsolated { self?.relayServer?.broadcast(response) } },
        blob: { [weak self] blob in MainActor.assumeIsolated { self?.relayServer?.broadcast(blob) } }
      ),
      tellController: { [weak self] in self?.tellController($0) }
    )
    authPrompt = AuthPromptFeed(tellController: { [weak self] in self?.tellController($0) })
    pasteboard = PasteboardFeed(tellController: { [weak self] in self?.tellController($0) })
    focusWatcher.start()
  }

  private func handleFocus(_ event: FocusWatcher.Event) {
    switch event {
    // A cold-launched app comes forward before its menus can be read, so its finished launch is read again.
    case .app:
      frontApp?.followFrontmostApp()
      authPrompt?.scheduleLook()
      followKeyboardFocus()
      Task { await self.windows.focusChanged() }
    case .window:
      authPrompt?.scheduleLook()
      followKeyboardFocus()
      Task { await self.windows.focusChanged() }
      frontApp?.scheduleTouchBarSync(delay: .milliseconds(120), capturePreview: true)
    case .title:
      frontApp?.scheduleTouchBarSync(delay: .milliseconds(300), capturePreview: true)
    case .focus:
      authPrompt?.scheduleLook()
      frontApp?.followFocus()
      frontApp?.scheduleTouchBarSync(delay: .milliseconds(90))
    case .uiChanged:
      windows.scheduleControlsSync()
      frontApp?.scheduleTouchBarSync(delay: .milliseconds(90))
    case .text(let element):
      frontApp?.textChanged(in: element)
    }
  }

  /// Stops following the frontmost app. The returned task finishes once the apps' Accessibility trees are off again.
  private func stopFrontWatch() -> Task<Void, Never> {
    frontApp?.stop()
    frontApp = nil
    authPrompt?.stop()
    authPrompt = nil
    pasteboard?.stop()
    pasteboard = nil
    return focusWatcher.stop()
  }

  /// Keeps `display` `spareTime` for the phone to come back to, then lets the displays sleep if no session is left.
  private func keepSpare(_ display: VirtualDisplay) {
    // A spare from an earlier session goes now, while the displays are still kept awake.
    spareDisplay = display
    spareRelease?.cancel()
    spareRelease = Task {
      try? await Task.sleep(for: Self.spareTime)
      guard !Task.isCancelled else { return }
      spareDisplay = nil
      guard viewers.isEmpty else { return }
      IOPMAssertionRelease(displayAwake)
      displayAwake = 0
    }
  }

  private static let spareTime = Duration.seconds(5)

  /// How long a phone that dropped has to come back before its stage is put away, and the Mac locked if it unlocked it.
  private static let holdTime = Duration.seconds(60)

  /// Covers the Mac's own displays, the pointer clear over them, and holds its Dock and a plain keyboard layout, while any
  /// session or hold runs, unless the stage is an extended display.
  private func applyPrivacyScreen() {
    keyboardFocus?.cancel()
    guard hasSessions else {
      privacyScreen.uncover()
      holdKeyboardLayout(false)
      dock?.release()
      dock = nil
      return
    }
    // An extended display leaves the Mac's own in view, and its Dock as the user keeps it, as a second screen does.
    guard stage?.mode != .extended else {
      dock?.release()
      dock = nil
      followKeyboardFocus()
      return privacyScreen.uncover()
    }
    holdKeyboardLayout(true)
    if dock == nil { dock = DockHold() }
    privacyScreen.cover(keeping: Set([stage?.id, spareDisplay?.id].compactMap { $0 }), waiting: viewers.isEmpty)
  }

  /// Holds a plain keyboard layout, or gives the Mac back the input source it had.
  private func holdKeyboardLayout(_ on: Bool) {
    guard on != (keyboardLayout != nil) else { return }
    keyboardLayout?.release()
    keyboardLayout = on ? KeyboardLayoutHold() : nil
  }

  /// On an extended display the Mac's own keyboard types on the Mac's own displays, so the plain layout is held only
  /// while the focused window is on the stage, where the phone types.
  private func followKeyboardFocus() {
    keyboardFocus?.cancel()
    guard let stage, stage.mode == .extended else { return }
    guard let app = TargetApp.frontmost else { return holdKeyboardLayout(false) }
    keyboardFocus = Task {
      let window = await launcher.focusedWindow(of: app.processIdentifier)
      guard !Task.isCancelled else { return }
      let frame = window.flatMap { WindowServer.frame(of: $0.id) }
      holdKeyboardLayout(frame.map { CGDisplayBounds(stage.id).contains(CGPoint(x: $0.midX, y: $0.midY)) } == true)
    }
  }

  /// Answers the phone's requests once its session is ready.
  func handleControl(_ request: ControlRequest, from id: UUID, reply: Reply) async {
    switch request {
    // A Dock menu shows on the Mac as it is read, so only the operating phone opens one.
    case .leaveTextInput, .openApp, .showWindow, .closeWindow, .pressMenuItem, .touchBarItem,
      .unlock, .fetchMenu(source: .dock), .setPasteboard:
      guard id == controller else { return }
    case .thread(_, _, .watch), .thread(_, _, .unwatch), .thread(_, _, .fetchImage):
      break
    case .startThread, .thread:
      // Headless admitted connections act directly; in a display session only the operating phone acts.
      if viewers[id] != nil { guard id == controller else { return } }
    case .takeControl:
      return takeControl(for: id)
    default:
      break
    }
    switch request {
    case .fetchLauncher(let cachedIcons):
      let start = ContinuousClock.now
      let contents = await launcher.contents()
      reply(.launcher(contents: contents))
      log.notice("Launcher listed \(contents.windows.count) windows, \(contents.apps.count) apps in \(ContinuousClock.now - start, privacy: .public)")
      // The icons, in the launcher's order from the top: the windows' apps, the Dock, the grid. The window previews,
      // slower to capture and larger, come after, and each window shows its app's icon until its own arrives.
      var seen = Set(cachedIcons)
      let paths = contents.windows.compactMap(\.appPath) + contents.dock.map(\.path) + contents.apps.map(\.path)
      let missing = paths.filter { seen.insert($0).inserted }
      await launcher.icons(missing) { reply.blob(.appIcon(path: $0, png: $1)) }
      log.notice("Launcher sent \(missing.count) icons by \(ContinuousClock.now - start, privacy: .public)")
      await launcher.thumbnails(contents.windows.map(\.id)) { reply.blob(.windowThumbnail(id: $0, jpeg: $1)) }
      log.notice("Launcher sent window previews by \(ContinuousClock.now - start, privacy: .public)")
    case .leaveTextInput:
      await frontApp?.leaveTextInput()
    case .openApp(let path):
      await windows.open(appAt: path, reply: reply.control)
    case .showWindow(let windowID):
      await windows.show(window: windowID, reply: reply.control)
    case .closeWindow(let windowID):
      do throws(LaunchError) {
        guard let windowID else {
          return try await windows.closeActiveWindow()
        }
        guard try await launcher.close(window: windowID) else {
          return reply(.closeFailed(failure: .stillOpen))
        }
        reply(.launcher(contents: await launcher.contents()))
      } catch {
        reply(.closeFailed(failure: Failure(error)))
      }
    case .unlock(let password, let target):
      // Checked first, so a wrong password is never typed into the lock screen or the Mac's prompt, and only as often as a
      // new phone's is.
      guard let key = viewers[id]?.key, let isRight = await trust?.unlockPassword(password, isRightFrom: key) else {
        return reply(.unlockFailed(reason: .tooManyAttempts))
      }
      guard isRight else { return reply(.unlockFailed(reason: .wrongPassword)) }
      switch target {
      case .screen:
        // Typed, the screen's own unlock goes out to every phone as `screenLock`, however long the Mac takes. Only one
        // that wasn't locked any more is answered here, which no notification would tell.
        guard await ScreenLock.unlock(typing: password) else { return }
        reply(.screenLock(user: nil))
      case .prompt:
        // Typed in, the prompt going away is the answer: `AuthPromptFeed` tells the phone when it does.
        guard await AuthPromptDialog.enterPassword(password) else { return reply(.unlockFailed(reason: .promptGone)) }
      }
    case .fetchMenu(source: .dock(let path)):
      do throws(MenuBarError) {
        reply(.menu(source: .dock(path: path), items: try await DockMenuReader().items(ofAppAt: path)))
      } catch {
        reply(.menuFailed(failure: Failure(error)))
      }
    case .pressMenuItem(source: .dock(let path), let item):
      await windows.pressDockMenuItem(item, ofAppAt: path, reply: reply.control)
    case .setPasteboard(let text):
      pasteboard?.write(text)
    case .fetchTouchBar:
      await frontApp?.fetchTouchBar(reply: reply)
    case .touchBarItem(let processIdentifier, let path, .press):
      await frontApp?.pressTouchBarItem(at: path, in: processIdentifier, reply: reply)
    case .touchBarItem(let processIdentifier, let path, .setValue(let value)):
      await frontApp?.setTouchBarValue(value, at: path, in: processIdentifier, reply: reply)
    case .fetchThreads(let provider):
      let listed = await agents.threads(provider: provider)
      reply(.threads(threads: listed.threads))
      for (failedProvider, failure) in listed.failures {
        reply(.threadError(provider: failedProvider, id: nil, failure: failure))
      }
      let iconPaths = Array(Set(listed.threads.compactMap(\.appPath)))
      if !iconPaths.isEmpty {
        await launcher.icons(iconPaths) { reply.blob(.appIcon(path: $0, png: $1)) }
      }
    case .startThread(let provider, let cwd):
      await agentAction(provider, reply: reply) {
        reply(.threadStarted(thread: try await $0.start(cwd: cwd)))
      }
    case .fetchModels(let provider):
      await agentAction(provider, reply: reply) {
        reply(.models(provider: provider, models: try await $0.models()))
      }
    case .thread(let provider, let threadID, .watch):
      await agents.watch(sessionID: id, provider: provider, id: threadID, send: reply.control)
    case .thread(let provider, let threadID, .unwatch):
      await agents.unwatch(sessionID: id, provider: provider, id: threadID)
    case .thread(let provider, let threadID, let action):
      await agentAction(provider, id: threadID, reply: reply) { plugin in
        switch action {
        case .watch, .unwatch:
          break
        case .prompt(let text, let images, let settings):
          try await plugin.send(threadID, text: text, images: images, settings: settings)
        case .answer(let requestID, let decision, let text, let answers):
          try await plugin.answer(threadID, request: requestID, decision: decision, text: text, answers: answers)
        case .interrupt:
          try await plugin.interrupt(threadID)
        case .rename(let title):
          try await plugin.rename(threadID, title: title)
        case .fork:
          reply(.threadStarted(thread: try await plugin.fork(threadID)))
        case .revert(let beforeItem):
          try await plugin.revert(threadID, beforeItem: beforeItem)
        case .compact:
          try await plugin.compact(threadID)
        case .review(let target):
          reply(.threadStarted(thread: try await plugin.review(threadID, target: target)))
        case .fetchImage(let path):
          reply.blob(.agentImage(path: path, data: try await plugin.image(threadID, path: path)))
        case .terminalInput(let item, let text):
          try await plugin.input(threadID, item: item, text: text)
        }
      }
    default:
      guard let response = await frontApp?.menuResponse(to: request) else { return }
      reply(response)
    }
  }

  /// Does an action on a provider's thread, or on the provider itself when `id` is nil. A failure goes to the phone as the
  /// thread's error; the thread's own changes come through its watch.
  private func agentAction(
    _ provider: String, id: String? = nil, reply: Reply, _ action: (any AgentPlugin) async throws -> Void
  ) async {
    do {
      try await action(try await agents.plugin(provider))
    } catch {
      reply(.threadError(provider: provider, id: id, failure: Failure(error)))
    }
  }

  /// Applies the phone's input to the Mac, from the phone operating it only.
  func handleInput(_ input: RelayInput, from id: UUID) {
    guard id == controller else { return }
    switch input {
    case .event(.pointer(let x, let y, let buttons)):
      guard let area = stage?.area else { return }
      // A click doesn't always move focus in a way Accessibility tells, so each click looks again.
      if let tap = pointer.move(x: x, y: y, buttons: buttons, in: area, avoiding: windows.titleBarButtons) {
        frontApp?.followFocus(tapped: tap)
      }
    case .event(.scroll(let x, let y, let dx, let dy, let phase)):
      guard let stage else { return }
      pointer.scroll(x: x, y: y, dx: dx, dy: dy, phase: phase, on: stage)
    case .event(.magnify(let x, let y, let amount, let phase)):
      guard let area = stage?.area else { return }
      pointer.magnify(x: x, y: y, amount: amount, phase: phase, in: area)
    case .event(.key(let keysym, let down)):
      keys.key(keysym, down: down)
    case .text(let text):
      keys.type(text)
    }
    // Whatever the pointer is over may set another, scrolled or typed under it as much as moved onto.
    pointerShape.check()
  }

  private func startRelay(trust: DeviceTrust) {
    // A relay that can't start says why through onStateChange.
    let server = RelayServer(
      trust: trust,
      capabilities: { [weak self] key in
        // A device coming back, as after a dropped connection, takes over from itself without being asked.
        let operating = self?.controller.flatMap { self?.viewers[$0] }
        let installed = await self?.agents.installedProviders() ?? []
        return HostInfo(
          computerName: LocalMac.name, platform: .macos,
          version: HostUpdater.currentVersion,
          features: [.launcher, .menuBar, .touchBar, .textInput, .unlock, .audio, .camera, .files]
            + (MicrophoneFeed.isInstalled ? [.microphone] : []),
          agentProviders: installed,
          controller: operating?.key == key ? nil : operating?.name,
          locked: ScreenLock.isLocked ? await LocalMac.user() : nil,
          update: self?.updater.availableVersion
        )
      },
      onBeginSession: { [weak self] id, options, role, key in
        guard let self else { throw CancellationError() }
        return try await self.beginSession(id: id, options: options, role: role, key: key)
      },
      onResize: { [weak self] id, display in await self?.resize(session: id, to: display) },
      onEndSession: { [weak self] id, deliberate in await self?.endSession(id: id, deliberate: deliberate) },
      onInput: { [weak self] id, input in self?.handleInput(input, from: id) },
      onControl: { [weak self] id, request, reply in await self?.handleControl(request, from: id, reply: reply) },
      onUpdate: { [weak self] key, report in await self?.updater.installFromClient(requester: key, report: report) },
      onStateChange: { [weak self] port, failure in
        self?.relayPort = port
        self?.relayFailure = failure
      }
    )
    relayServer = server
    server.start()
  }
}

/// Why a session couldn't begin, sent to the phone as a `Failure` case.
nonisolated enum HostFailure: Error, CustomStringConvertible {
  case screenRecording
  case virtualDisplay

  var failure: Failure {
    switch self {
    case .screenRecording: .screenRecording
    case .virtualDisplay: .virtualDisplay
    }
  }

  var message: LocalizedStringResource { failure.message }

  var description: String {
    switch self {
    case .screenRecording: "Pinnace Host lacks the Screen & System Audio Recording permission"
    case .virtualDisplay: "Couldn't make the session's virtual display"
    }
  }
}
