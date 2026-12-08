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
  private var keys = KeyInjector()
  /// The display every session shows, made at the size of the first one's phone; the operating session's phone resizes
  /// it.
  private var stage: VirtualDisplay?
  /// The windows shown on the stage.
  @ObservationIgnored private var windows: StageWindows!
  /// The frontmost app's menu bar, Touch Bar and text input, for the phones.
  @ObservationIgnored private var frontApp: FrontAppFeed!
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
  private var pendingResize: DisplaySize?
  private var isResizingStage = false
  /// The display of the last session to end, kept `spareTime` for the phone to come back to, as after a dropped
  /// connection.
  private var spareDisplay: VirtualDisplay?
  private var spareRelease: Task<Void, Never>?
  /// Where the Mac's pointer was when the first session began, for it to go back to when the last one ends.
  private var pointerHome: CGPoint?
  /// Whether the screen was locked when the first session began, so it is locked again when the last one ends.
  private var relocks = false
  /// Keeps the Mac's displays awake while any phone is connected, a sleeping Mac drawing nothing to capture, and until
  /// the spare display is gone, since WindowServer puts off taking a display away while they sleep: one let go then
  /// would stay until someone woke the Mac. The privacy screen keeps them black meanwhile.
  private var displayAwake: IOPMAssertionID = 0
  /// Keeps the Mac off its input methods while any phone is connected: the phone types with its own.
  @ObservationIgnored private var keyboardLayout: KeyboardLayoutHold?
  @ObservationIgnored private var dock: DockHold?
  @ObservationIgnored private var focusWatcher: FocusWatcher?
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

  init() {
    trust = DeviceIdentity.load(tag: (Bundle.main.bundleIdentifier ?? "PinnaceHost") + ".identity")
      .map(DeviceTrust.init(identity:))
    windows = StageWindows(
      stage: { [weak self] in self?.stage },
      tellController: { [weak self] in self?.tellController($0) },
      onDisplayChanged: { [weak self] in
        guard let self, let stage else { return }
        relayServer?.areaChanged(to: stage.areaSize)
        frontApp.followFocus()
      },
      onPlaced: { [weak self] in self?.frontApp.followFocus() }
    )
    frontApp = FrontAppFeed(
      stageArea: { [weak self] in self?.stage?.area },
      hasSessions: { [weak self] in self?.viewers.isEmpty == false },
      // Every caller of these replies runs on the main actor, so the sends stay in the order they were made.
      broadcast: Reply(
        control: { [weak self] response in MainActor.assumeIsolated { self?.relayServer?.broadcast(response) } },
        blob: { [weak self] blob in MainActor.assumeIsolated { self?.relayServer?.broadcast(blob) } }
      ),
      tellController: { [weak self] in self?.tellController($0) }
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
          hasSessions: { [weak self] in (self?.activeSessionCount ?? 0) > 0 },
          responder: responder
        )
      }
      remote = RemoteAccess(
        deviceKey: trust.identity.key,
        hasSessions: { [weak self] in (self?.activeSessionCount ?? 0) > 0 },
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
        relayServer?.broadcast(.screenLocked(user: await LocalMac.user()))
      }
    }
    Task {
      for await _ in DistributedNotificationCenter.default().notifications(named: ScreenLock.didUnlock) {
        relayServer?.broadcast(.screenUnlocked)
      }
    }
    // A cold-launched app comes forward before its menus can be read, so its finished launch is read again.
    [NSWorkspace.didActivateApplicationNotification, NSWorkspace.didLaunchApplicationNotification].forEach { name in
      Task {
        for await _ in NSWorkspace.shared.notificationCenter.notifications(named: name) {
          await frontApp.followFrontmostApp()
        }
      }
    }
    focusWatcher = FocusWatcher { [weak self] event in
      guard let self else { return }
      switch event {
      case .window:
        Task { await self.windows.focusChanged() }
        frontApp.scheduleTouchBarSync(delay: .milliseconds(120), capturePreview: true)
      case .title:
        frontApp.scheduleTouchBarSync(delay: .milliseconds(300), capturePreview: true)
      case .focus:
        frontApp.followFocus()
        frontApp.scheduleTouchBarSync(delay: .milliseconds(90))
      case .uiChanged:
        windows.scheduleControlsSync()
        frontApp.scheduleTouchBarSync(delay: .milliseconds(90))
      case .text(let element):
        frontApp.textChanged(in: element)
      }
    }
    // Quitting takes the stage with it, and the windows on it would land wherever macOS puts them, the Mac left
    // unlocked and its pointer on a display gone: the sessions end as if their phones had left.
    HostAppDelegate.beforeQuit = { [weak self] in
      guard let self else { return }
      for id in viewers.keys { await endSession(id: id) }
    }
  }

  /// Shows session `id` the stage, making it first, or reusing the display a session left a moment ago, and blacks the
  /// Mac's displays out. With `.control` the session operates the Mac from now on, and the one that did watches.
  func beginSession(id: UUID, options: SessionOptions, role: SessionRole, key: String) async throws -> RelayServer.SessionStart {
    guard CGPreflightScreenCaptureAccess() else { throw HostFailure.screenRecording }
    spareRelease?.cancel()
    var activity: IOPMAssertionID = 0
    IOPMAssertionDeclareUserActivity("Pinnace" as CFString, kIOPMUserActiveLocal, &activity)
    if displayAwake == 0 {
      IOPMAssertionCreateWithName(
        kIOPMAssertionTypePreventUserIdleDisplaySleep as CFString, IOPMAssertionLevel(kIOPMAssertionLevelOn),
        "Pinnace" as CFString, &displayAwake
      )
    }
    startingSessions.insert(id)
    defer { startingSessions.remove(id) }
    if stage == nil {
      let making = stageMaking ?? Task {
        defer { stageMaking = nil }
        if let spareDisplay, spareDisplay.highDynamicRange == options.hdr {
          self.spareDisplay = nil
          await spareDisplay.resize(to: options.display)
          stage = spareDisplay
          return
        }
        // A spare of the other dynamic range, the phone's HDR setting changed since, goes first.
        spareDisplay = nil
        windows.stageWillBeMade()
        stage = await VirtualDisplay(options.display, highDynamicRange: options.hdr)
      }
      stageMaking = making
      await making.value
    }
    guard let stage else { throw HostFailure.virtualDisplay }
    // If something else reconfigures the display and the stage has to shrink to what it really shows, the phone
    // hears the new size and aspect; a picture matching only part of it would stretch and misplace touches.
    stage.onGeometryChanged = { [weak self] display, areaSize in
      self?.relayServer?.displayResized(to: display, areaSize: areaSize)
    }
    // The session ended while the stage was made, and `endSession` found nothing to end: left in, the stage would keep
    // the privacy screen up for good, if no other session shows it.
    guard startingSessions.contains(id) else {
      if viewers.isEmpty, startingSessions.isEmpty {
        self.stage = nil
        keepSpare(stage)
        applyPrivacyScreen()
      }
      throw CancellationError()
    }
    if viewers.isEmpty {
      pointerHome = CGEvent(source: nil)?.location
      relocks = ScreenLock.isLocked
    }
    viewers[id] = (key, trust?.displayName(for: key, fallback: "") ?? "")
    activeSessionCount = viewers.count
    // Told to the others now, and to this one with `sessionReady`.
    if role == .control { takeControl(for: id) }
    applyPrivacyScreen()
    return RelayServer.SessionStart(
      displayID: stage.id, menuBarHeight: stage.menuBarHeight, display: stage.viewport, areaSize: stage.areaSize,
      highDynamicRange: stage.highDynamicRange, controller: controller(seenBy: id), showsWindow: windows.showsWindow,
      closeButton: windows.closeButton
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
    // The new one's keyboard follows the input focus is in, which it has not been told of.
    frontApp.handOverTextInput()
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

  func resize(session id: UUID, to geometry: DisplaySize) async {
    guard id == controller, stage != nil else { return }
    pendingResize = geometry
    guard !isResizingStage else { return }
    isResizingStage = true
    defer { isResizingStage = false }
    while let target = pendingResize, let stage {
      pendingResize = nil
      windows.stageWillResize()
      await stage.resize(to: target)
      guard pendingResize == nil else { continue }
      await windows.stageResized()
      relayServer?.displayResized(to: stage.viewport, areaSize: stage.areaSize)
      frontApp.followFocus()
    }
  }

  /// Once the last session ends, gives the Mac back at once, then puts back the windows shown, and keeps the stage
  /// `spareTime` for the phone to come back to.
  func endSession(id: UUID) async {
    await agents.endSession(id)
    guard viewers.removeValue(forKey: id) != nil else {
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
    guard viewers.isEmpty, let stage else { return }
    let start = ContinuousClock.now
    // Before the cover comes off, so the Mac a phone unlocked is never left open at the desk.
    if relocks, !ScreenLock.isLocked { ScreenLock.lock() }
    self.stage = nil
    windows.stageClosed()
    keepSpare(stage)
    // Before the window goes back, which takes seconds: the cover takes every click and the pointer stays hidden.
    applyPrivacyScreen()
    // Left on the stage, kept as the spare, the pointer would keep the Mac's attention on a display nobody sees: the
    // menu bar, the Dock and the windows of apps brought up next would go there. A posted move, unlike a warp, also
    // moves that attention.
    if let pointerHome, let location = CGEvent(source: nil)?.location, CGDisplayBounds(stage.id).contains(location) {
      pointer.move(to: pointerHome)
    }
    pointerHome = nil
    sessionLog.notice("Session \(id.uuidString, privacy: .public) ended; Mac uncovered in \(ContinuousClock.now - start, privacy: .public)")
    let restored = await windows.restoreAll(offStage: CGDisplayBounds(stage.id))
    guard restored > 0 else { return }
    sessionLog.notice("Session \(id.uuidString, privacy: .public) \(restored) windows restored in \(ContinuousClock.now - start, privacy: .public)")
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

  /// Covers the Mac's own displays, the pointer clear over them, while any session runs.
  private func applyPrivacyScreen() {
    guard !viewers.isEmpty else {
      privacyScreen.uncover()
      keyboardLayout?.release()
      keyboardLayout = nil
      dock?.release()
      dock = nil
      return
    }
    let keeping = Set([stage?.id, spareDisplay?.id].compactMap { $0 })
    privacyScreen.cover(keeping: keeping)
    if keyboardLayout == nil { keyboardLayout = KeyboardLayoutHold() }
    if dock == nil { dock = DockHold() }
  }

  /// Answers the phone's requests once its session is ready.
  func handleControl(_ request: ControlRequest, from id: UUID, reply: Reply) async {
    switch request {
    // A Dock menu shows on the Mac as it is read, so only the operating phone opens one.
    case .leaveTextInput, .openApp, .showWindow, .closeWindow, .pressMenuItem, .pressTouchBarItem, .setTouchBarValue,
      .unlock, .fetchDockMenu, .pressDockMenuItem:
      guard id == controller else { return }
    case .sendPrompt, .answerRequest, .interruptThread, .renameThread, .forkThread, .revertThread, .compactThread,
      .startReview, .sendTerminalInput, .startThread:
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
      await frontApp.leaveTextInput()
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
    case .unlock(let password):
      // Checked first, so a wrong password is never typed and the lock screen doesn't shake at the Mac, and only as
      // often as a new phone's is.
      guard let key = viewers[id]?.key, let isRight = await trust?.unlockPassword(password, isRightFrom: key) else {
        return reply(.unlockFailed(reason: .tooManyAttempts))
      }
      guard isRight else { return reply(.unlockFailed(reason: .wrongPassword)) }
      // Typed, the screen's own unlock goes out to every phone as `screenUnlocked`, however long the Mac takes. Only one
      // that wasn't locked any more is answered here, which no notification would tell.
      guard await ScreenLock.unlock(typing: password) else { return }
      reply(.screenUnlocked)
    case .fetchDockMenu(let path):
      do throws(MenuBarError) {
        reply(.dockMenu(path: path, items: try await DockMenuReader().items(ofAppAt: path)))
      } catch {
        reply(.menuFailed(failure: Failure(error)))
      }
    case .pressDockMenuItem(let path, let item):
      await windows.pressDockMenuItem(item, ofAppAt: path, reply: reply.control)
    case .fetchTouchBar:
      await frontApp.fetchTouchBar(reply: reply)
    case .pressTouchBarItem(let processIdentifier, let path):
      await frontApp.pressTouchBarItem(at: path, in: processIdentifier, reply: reply)
    case .setTouchBarValue(let processIdentifier, let path, let value):
      await frontApp.setTouchBarValue(value, at: path, in: processIdentifier, reply: reply)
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
    case .watchThread(let provider, let threadID):
      await agents.watch(sessionID: id, provider: provider, id: threadID, send: reply.control)
    case .unwatchThread(let provider, let threadID):
      await agents.unwatch(sessionID: id, provider: provider, id: threadID)
    case .startThread(let provider, let cwd):
      await agentAction(provider, reply: reply) {
        reply(.threadStarted(thread: try await $0.start(cwd: cwd)))
      }
    case .sendPrompt(let provider, let threadID, let text, let images, let settings):
      await agentAction(provider, id: threadID, reply: reply) {
        try await $0.send(threadID, text: text, images: images, settings: settings)
      }
    case .answerRequest(let provider, let threadID, let requestID, let decision, let text, let answers):
      await agentAction(provider, id: threadID, reply: reply) {
        try await $0.answer(threadID, request: requestID, decision: decision, text: text, answers: answers)
      }
    case .interruptThread(let provider, let threadID):
      await agentAction(provider, id: threadID, reply: reply) { try await $0.interrupt(threadID) }
    case .renameThread(let provider, let threadID, let title):
      await agentAction(provider, id: threadID, reply: reply) { try await $0.rename(threadID, title: title) }
    case .forkThread(let provider, let threadID):
      await agentAction(provider, id: threadID, reply: reply) {
        reply(.threadStarted(thread: try await $0.fork(threadID)))
      }
    case .revertThread(let provider, let threadID, let beforeItem):
      await agentAction(provider, id: threadID, reply: reply) { try await $0.revert(threadID, beforeItem: beforeItem) }
    case .compactThread(let provider, let threadID):
      await agentAction(provider, id: threadID, reply: reply) { try await $0.compact(threadID) }
    case .startReview(let provider, let threadID, let target):
      await agentAction(provider, id: threadID, reply: reply) {
        reply(.threadStarted(thread: try await $0.review(threadID, target: target)))
      }
    case .sendTerminalInput(let provider, let threadID, let item, let text):
      await agentAction(provider, id: threadID, reply: reply) { try await $0.input(threadID, item: item, text: text) }
    case .fetchModels(let provider):
      await agentAction(provider, reply: reply) {
        reply(.models(provider: provider, models: try await $0.models()))
      }
    case .fetchItemImage(let provider, let threadID, let path):
      await agentAction(provider, id: threadID, reply: reply) {
        reply.blob(.agentImage(path: path, data: try await $0.image(threadID, path: path)))
      }
    default:
      guard let response = await frontApp.menuResponse(to: request) else { return }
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
        frontApp.followFocus(tapped: tap)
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
          features: [.launcher, .menuBar, .touchBar, .textInput, .unlock, .audio, .camera, .agents],
          controller: operating?.key == key ? nil : operating?.name,
          locked: ScreenLock.isLocked ? await LocalMac.user() : nil,
          agentProviders: installed.isEmpty ? nil : installed
        )
      },
      onBeginSession: { [weak self] id, options, role, key in
        guard let self else { throw CancellationError() }
        return try await self.beginSession(id: id, options: options, role: role, key: key)
      },
      onResize: { [weak self] id, geometry in await self?.resize(session: id, to: geometry) },
      onEndSession: { [weak self] id in await self?.endSession(id: id) },
      onInput: { [weak self] id, input in self?.handleInput(input, from: id) },
      onControl: { [weak self] id, request, reply in await self?.handleControl(request, from: id, reply: reply) },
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
