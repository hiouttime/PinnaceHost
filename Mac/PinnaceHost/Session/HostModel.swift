import AppKit
import ApplicationServices
import Foundation
import Observation
import OSLog
import PinnaceCore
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
  private let apps = AppLauncher()
  /// The Mac's own displays, Dock and keyboard layout while phones use it.
  private let desk = MacDesk()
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
  /// The simulator screen the operating phone last touched, which may still have fingers on it.
  @ObservationIgnored private var touchedDevice: DeviceScreen?
  /// Makes `stage` while sessions begin without one; they all wait for it.
  private var stageMaking: Task<Void, Never>?
  /// Sessions waiting for `stage`, by their connections; quitting gives them up.
  private var startingSessions: Set<UInt64> = []
  /// The sessions showing `stage`, by their connections.
  private var sessions: [UInt64: MacSession] = [:]
  /// Who operates the Mac, which the core keeps and tells every phone.
  @ObservationIgnored private let viewers = SessionViewers()
  /// The session operating the Mac, once what the last one held is let go. The others watch, and the core hears nothing
  /// from them that acts on the Mac: two phones operating at once would fight over the pointer, the keys held and the
  /// window shown.
  private var controller: MacSession?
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
  /// timer ending the hold. Only while there are no sessions; see `startHold`.
  private var held: (key: String, timer: Task<Void, Never>)?
  /// Whether a phone has the stage: a session runs, or a dropped one is held.
  private var hasSessions: Bool { !sessions.isEmpty || held != nil }
  /// Putting the stage away, which the next session waits for: it locks the Mac before the next one reads `relocks`.
  private var teardown: Task<Void, Never>?
  /// The stage being put away, under the privacy cover until its windows are back, which `teardown` ends.
  private var leavingStage: VirtualDisplay?
  /// Reports the frontmost app's changes while a display session runs. Made once, so its Accessibility tree writes stay in
  /// order from one session to the next.
  @ObservationIgnored private var focusWatcher: FocusWatcher!
  /// The relay, which the core runs; nil without this Mac's key.
  @ObservationIgnored private var host: RelayHost?
  @ObservationIgnored private var listener: RelayListener?
  @ObservationIgnored private nonisolated let bridges = DeviceBridges()
  @ObservationIgnored private var afarResponder: AfarResponder?
  /// The STUN and TURN servers of the person's own.
  @ObservationIgnored let servers = HostServers.load(vault: SealedVault())
  /// Connecting from afar on the same iCloud account via CloudKit + silent APNs pushes; nil in builds without iCloud.
  @ObservationIgnored private(set) var cloudKitChannel: CloudKitSignalChannel?
  /// Embedded userspace Tailscale / Headscale overlay node; nil without this Mac's key.
  @ObservationIgnored private(set) var tailscale: TailscaleAccess?
  /// Connecting from afar through Cloudflare; nil without this Mac's key or a Cloudflare OAuth client in the build.
  @ObservationIgnored private(set) var remote: RemoteAccess?
  /// Whether Tailscale or Cloudflare is on: they relay what can't connect directly, which iCloud doesn't.
  var relays: Bool {
    switch (tailscale?.phase, remote?.phase) {
    case (.on, _), (_, .on): true
    default: false
    }
  }
  /// Optional; installed from the setup window.
  @ObservationIgnored let camera = CameraExtension()
  /// Optional; installed from the setup window or the panel's settings.
  @ObservationIgnored let microphone = MicrophoneDriver()
  @ObservationIgnored private let updater: HostUpdater

  /// Whether restarting now would cut someone off: a phone other than the one with `key` (any phone, for nil) has a
  /// session, a held one or a watched thread, or a session is starting or ending, or the pairing window is open.
  func isBusy(except key: String?) -> Bool {
    if !startingSessions.isEmpty || teardown != nil || trust?.isPairingOpen == true { return true }
    if viewers.hasOther(except: key) || held.map({ $0.key != key }) == true { return true }
    return host?.isWatched(except: key) ?? false
  }

  /// Keeps `ips` from phones, which get the change now rather than at the next listing.
  func hideAddresses(_ ips: Set<String>) {
    LocalMac.hiddenIPs = ips
    listener?.updateAdvert()
    remote?.relist()
    if let trust { Task { await trust.syncAccount() } }
  }

  init(updater: HostUpdater = HostUpdater()) {
    self.updater = updater
    trust = Identity.load(service: (Bundle.main.bundleIdentifier ?? "PinnaceHost") + ".identity")
      .map(DeviceTrust.init(identity:))
    updater.isBusy = { [weak self] key in self?.isBusy(except: key) ?? false }
    focusWatcher = FocusWatcher { [weak self] in self?.handleFocus($0) }
    pointerShape = PointerShape { [weak self] png in self?.controller?.link.blob(blob: .cursor(png: png)) }
    windows = StageWindows(
      stage: { [weak self] in self?.stage },
      tellController: { [weak self] in self?.tellController($0) },
      onDisplayChanged: { [weak self] in
        guard let self else { return }
        stageChanged()
        frontApp?.followFocus()
      },
      // A window the launcher opens comes onto an extended display after its app came forward.
      onPlaced: { [weak self] in
        guard let self else { return }
        frontApp?.followFocus()
        desk.followKeyboardFocus(on: stage)
      },
      onShowsWindow: { [weak self] shows in self?.sessions.values.forEach { $0.link.setShowsWindow(shows: shows) } }
    )
    // Accessibility and Screen Recording are asked for in the setup window, not here.
    Task.detached(priority: .utility) { TouchBarSymbols.prepare() }
    relayFailure = trust == nil ? .keyUnavailable : nil
    // A switch the last run left behind (it quit or crashed while a phone was connected) is given back before any phone
    // can connect.
    MicrophoneFeed.shared.restoreInput()
    if let trust {
      serve(trust)
      tailscale = TailscaleAccess { [weak self] node in
        self?.listener?.setTailnet(node)
      }
      let responder = AfarResponder(servers: servers) { [weak self] agent, ufrag, pwd in
        try await self?.listener?.answer(agent, remoteUfrag: ufrag, remotePwd: pwd)
      }
      afarResponder = responder
      if let container = trust.containerIdentifier {
        cloudKitChannel = CloudKitSignalChannel(
          containerIdentifier: container,
          deviceKey: trust.identity.key(),
          hasSessions: { [weak self] in self?.hasSessions ?? false },
          responder: responder
        )
      }
      remote = RemoteAccess(
        deviceKey: trust.identity.key(),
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
        let user = await LocalMac.user()
        broadcast(.screenLock(user: user))
        // A lock that isn't ours, by the user or the screen saver, ends a hold; the Mac is locked already.
        endHold(because: "screen locked")
      }
    }
    Task {
      for await _ in DistributedNotificationCenter.default().notifications(named: ScreenLock.didUnlock) {
        broadcast(.screenLock(user: nil))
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
        self.startingSessions = []
        for id in self.sessions.keys { self.endSession(id, left: true) }
        self.endHold(because: "quit")
        await self.teardown?.value
        for porthole in portholes { await porthole.finish() }
      }
    }
  }

  /// Begins a session on `link` showing the stage, making it first, or reusing the display a session left a moment ago,
  /// and blacks the Mac's displays out. With `.control` the session operates the Mac from now on, and the one that did
  /// watches.
  func begin(link: SessionLink, options requested: SessionOptions, role: SessionRole) async throws(SessionError) -> BegunSession {
    // What the decoders here play: HEVC video and AAC-ELD sound, the only codecs this Mac encodes.
    guard requested.videoCodecs.contains(.hevc), requested.audioCodecs.contains(.aacEld) else {
      throw .Failed(failure: .unsupportedCodecs)
    }
    guard CGPreflightScreenCaptureAccess() else { throw .Failed(failure: .screenRecording) }
    let (id, key, options) = (link.id(), link.key(), requested.sentByThisMac)
    startingSessions.insert(id)
    defer { startingSessions.remove(id) }
    // Another phone's hold ends first, locking the Mac: a phone that didn't hold it has to unlock it.
    if let held, held.key != key { endHold(because: "another phone") }
    // A stage being put away is waited for, so `relocks` is read only once its lock is done.
    await teardown?.value
    spareRelease?.cancel()
    desk.wake()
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
    guard let stage else { throw .Failed(failure: .virtualDisplay) }
    // Quitting gave the session up while the stage was made.
    guard startingSessions.contains(id) else {
      throw .Failed(failure: .virtualDisplay)
    }
    if !hasSessions {
      pointerHome = CGEvent(source: nil)?.location
      relocks = ScreenLock.isLocked
      startFrontWatch()
    }
    // The phone held for is back: the Mac stays as it is, and its hold ends here, without a lock.
    releaseHold()
    let session = MacSession(link: link, model: self, options: options, stage: stage)
    sessions[id] = session
    activeSessionCount = sessions.count
    link.setShowsWindow(shows: windows.showsWindow)
    applyPrivacyScreen()
    return BegunSession(
      session: session, display: stage.viewport, videoCodec: .hevc, audioCodec: .aacEld,
      controller: viewers.join(link: link, operate: role == .control)
    )
  }

  /// The phone heard its session's start, and gets what the frontmost app shows.
  func sessionStarted(_ link: SessionLink) async {
    await frontApp?.sync(to: link)
  }

  /// Makes `session` the one operating the Mac, or takes the Mac from it. The core tells the phones.
  private func operate(_ session: MacSession, _ operating: Bool) {
    guard operating || controller === session else { return }
    // Whatever the last one held would stay held, under the new one's fingers.
    pointer.releaseButtons()
    keys.releaseModifiers()
    touchedDevice?.end()
    controller = operating ? session : nil
    guard operating else { return pendingResize = nil }
    tellController(.stageWindow(.closeButton(rect: windows.closeButton)))
    pointerShape.handOver()
    // The new one's keyboard follows the input focus is in, which it has not been told of.
    frontApp?.handOverTextInput()
    authPrompt?.handOver()
  }

  /// Sends what only the operating session acts on: its window closing, a window coming in its place, the input focus.
  private func tellController(_ response: ControlResponse) {
    controller?.link.control(response: response)
  }

  /// Sends what every session shows.
  private func broadcast(_ response: ControlResponse) {
    sessions.values.forEach { $0.link.control(response: response) }
  }

  /// Tells every stream that the part of the stage it shows changed, so it crops `SCStream` anew.
  private func stageChanged() {
    guard let stage else { return }
    sessions.values.forEach { $0.stageChanged(to: stage.shownArea, desktop: stage.desktop) }
  }

  private func resize(to display: DisplayRequest) async {
    guard stage != nil else { return }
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
      stageChanged()
      broadcast(.display(stage.viewport))
      frontApp?.followFocus()
    }
  }

  /// Ends session `id`. When the last one ends, its stage is put away: the windows back, and the Mac locked if a phone had
  /// unlocked it. A phone that dropped rather than left (not `left`) holds that Mac for `holdTime` instead.
  func endSession(_ id: UInt64, left: Bool) {
    guard let session = sessions.removeValue(forKey: id) else { return }
    activeSessionCount = sessions.count
    // A phone gone mid-drag or with a modifier down would leave it held, and the Mac's own clicks and typing with it.
    operate(session, false)
    viewers.leave(id: id)
    guard sessions.isEmpty, stage != nil else { return }
    if !left, !ScreenLock.isLocked { return startHold(key: session.link.key()) }
    putStageAway(because: left ? "left" : "dropped")
  }

  /// Takes the stage off the Mac's displays now and the windows back to the Mac's own. The privacy cover stays up until
  /// they are back. `teardown` is what the next session waits for, and it locks the Mac if a phone had unlocked it.
  private func putStageAway(because reason: String) {
    guard let stage else { return }
    let start = ContinuousClock.now
    leavingStage = stage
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
      leavingStage = nil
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
      sessions: { [weak self] in self?.sessions.values.map(\.link) ?? [] },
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
      desk.followKeyboardFocus(on: stage)
      Task { await self.windows.focusChanged() }
    case .window:
      authPrompt?.scheduleLook()
      desk.followKeyboardFocus(on: stage)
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
      guard sessions.isEmpty else { return }
      desk.letSleep()
    }
  }

  private static let spareTime = Duration.seconds(5)

  /// How long a phone that dropped has to come back before its stage is put away, and the Mac locked if it unlocked it.
  private static let holdTime = Duration.seconds(60)

  /// Covers the Mac's own displays, holds its Dock and a plain keyboard layout, while any session or hold runs.
  private func applyPrivacyScreen() {
    desk.apply(
      inUse: hasSessions || leavingStage != nil, stage: stage ?? leavingStage,
      keeping: Set([stage?.id, leavingStage?.id, spareDisplay?.id].compactMap { $0 }), waiting: held != nil
    )
  }

  /// Does what a phone asks once its session began. The core has heard only the operating one's acts on the Mac, and
  /// answered what isn't a session's.
  func handle(_ request: ControlRequest, from link: SessionLink) async {
    switch request {
    case .takeControl:
      viewers.takeControl(id: link.id())
    case .resizeDisplay(let display):
      await resize(to: display)
    case .leaveTextInput:
      await frontApp?.leaveTextInput()
    case .stage(.openApp(let path)):
      await windows.open(appAt: path, reply: link.control(response:))
    case .stage(.showWindow(let windowID)):
      await windows.show(window: windowID, reply: link.control(response:))
    case .stage(.closeWindow(let windowID)):
      do throws(LaunchError) {
        guard let windowID else {
          return try await windows.closeActiveWindow()
        }
        guard try await apps.close(window: windowID) else {
          return link.control(response: .actionFailed(failure: .stillOpen))
        }
        link.control(response: .launcher(await apps.contents()))
      } catch {
        link.control(response: .actionFailed(failure: Failure(error)))
      }
    case .unlock(let password, let target):
      // Checked first, so a wrong password is never typed into the lock screen or the Mac's prompt, and only as often as a
      // new phone's is.
      if let failure = await trust?.core.checkUnlock(key: link.key(), password: password) {
        return link.control(response: .unlockFailed(reason: failure))
      }
      switch target {
      case .screen:
        // Typed, the screen's own unlock goes out to every phone as `screenLock`, however long the Mac takes. Only one
        // that wasn't locked any more is answered here, which no notification would tell.
        guard await ScreenLock.unlock(typing: password) else { return }
        link.control(response: .screenLock(user: nil))
      case .prompt:
        // Typed in, the prompt going away is the answer: `AuthPromptFeed` tells the phone when it does.
        guard await AuthPromptDialog.enterPassword(password) else { return link.control(response: .unlockFailed(reason: .promptGone)) }
      }
    case .menu(.fetch(source: .dock(let path))):
      let source = MenuSource.dock(path: path)
      do throws(MenuBarError) {
        link.control(response: .menu(source: source, items: try await DockMenuReader().items(ofAppAt: path), failure: nil))
      } catch {
        link.control(response: .menu(source: source, items: [], failure: Failure(error)))
      }
    case .menu(.press(source: .dock(let path), let item)):
      await windows.pressDockMenuItem(item, ofAppAt: path, reply: link.control(response:))
    case .menu(let menuRequest):
      guard let response = await frontApp?.menuResponse(to: menuRequest) else { return }
      link.control(response: response)
    case .setPasteboard(let text):
      pasteboard?.write(text)
    case .touchBar(.fetch):
      await frontApp?.fetchTouchBar(for: link)
    case .touchBar(.press(let processIdentifier, let path)):
      await frontApp?.pressTouchBarItem(at: path, in: processIdentifier, for: link)
    case .touchBar(.setValue(let processIdentifier, let path, let value)):
      await frontApp?.setTouchBarValue(value, at: path, in: processIdentifier, for: link)
    case .porthole(let porthole, let message):
      let operating = controller?.id == link.id()
      portholes.first { $0.info.id == porthole }?.receive(message, from: link.id(), operating: operating)
    case .admission, .fetchPreview, .beginSession, .captureFailed, .leave, .bridgeDevice, .agent, .signal,
      .stage(.launcher):
      // The core's own.
      break
    case .requestKeyframe, .setStream, .text:
      // The session's own.
      break
    case .stage(.appInfo):
      // An Android device's page about an app, which a Mac has none of.
      break
    }
  }

  /// Applies what a phone does to the Mac, if it is still the one operating it.
  func take(_ act: MacSession.Act, from id: UInt64) {
    guard let session = sessions[id] else { return }
    if case .operate(let operating) = act { return operate(session, operating) }
    guard session === controller else { return }
    switch act {
    case .operate:
      break
    case .input(.pointer(let x, let y, let buttons)):
      guard let area = stage?.area else { return }
      // A click doesn't always move focus in a way Accessibility tells, so each click looks again.
      if let tap = pointer.move(x: x, y: y, buttons: buttons, in: area, avoiding: windows.titleBarButtons) {
        frontApp?.followFocus(tapped: tap)
      }
    case .input(.scroll(let x, let y, let dx, let dy, let phase)):
      guard let stage else { return }
      pointer.scroll(x: x, y: y, dx: dx, dy: dy, phase: phase, on: stage)
    case .input(.magnify(let x, let y, let amount, let phase)):
      guard let area = stage?.area else { return }
      pointer.magnify(x: x, y: y, amount: amount, phase: phase, in: area)
    case .input(.key(let keysym, let down)):
      keys.key(keysym, down: down)
    case .input(.touch):
      // Comes as `.touch`, with the screen it is on.
      break
    case .touch(let screen, let finger, let phase, let x, let y):
      touchedDevice = screen
      screen.touch(finger: finger, phase: phase, x: x, y: y)
    case .touchesEnded(let screen):
      screen.end()
    case .text(let text):
      keys.type(text)
    }
    // Whatever the pointer is over may set another, scrolled or typed under it as much as moved onto.
    pointerShape.check()
  }

  private func serve(_ trust: DeviceTrust) {
    let host = RelayHost(
      identity: trust.identity, trust: trust.core, servers: servers, agents: MacAgentPlatform(), platform: self
    )
    let listener = RelayListener(key: trust.identity.key())
    (self.host, self.listener) = (host, listener)
    trust.onPairingWindowChanged = { listener.advertise(pairing: $0) }
    Task {
      do {
        try await listener.serve(host, identity: trust.identity) { relayPort = $0 }
        relayPort = nil
      } catch {
        relayFailure = .listener(detail: error.localizedDescription)
      }
    }
  }
}

/// What the core asks of this Mac for the phones it connects.
extension HostModel: HostPlatform {
  func describe(key: String) async -> HostInfo {
    HostInfo(
      computerName: LocalMac.name, platform: .macos,
      version: HostUpdater.currentVersion,
      features: [.launcher, .menuBar, .touchBar, .textInput, .unlock, .audio, .camera, .files]
        + (MicrophoneFeed.isInstalled ? [.microphone] : []),
      agentProviders: [],
      controller: viewers.operatingName(key: key),
      locked: await locked(),
      update: updater.availableVersion,
      portholes: portholes.filter(\.isAvailable).map(\.info)
    )
  }

  func isOnAccount(key: String) async -> Bool {
    await trust?.isOnAccount(key) ?? false
  }

  func user() async -> HostUser {
    await LocalMac.user()
  }

  func locked() async -> HostUser? {
    ScreenLock.isLocked ? await LocalMac.user() : nil
  }

  func preview() async -> Data {
    await ScreenPreview.capture()
  }

  func launcher(cachedIcons: [String], reply: HostReply) async {
    let start = ContinuousClock.now
    let contents = await apps.contents()
    reply.control(response: .launcher(contents))
    log.notice("Launcher listed \(contents.windows.count) windows, \(contents.apps.count) apps in \(ContinuousClock.now - start, privacy: .public)")
    // The window previews, slower to capture and larger, come after the icons, and each window shows its app's icon
    // until its own arrives.
    await icons(paths: missingIcons(contents: contents, cached: cachedIcons), reply: reply)
    await apps.thumbnails(contents.windows.map(\.id)) { reply.blob(blob: .windowThumbnail(id: $0, jpeg: $1)) }
    log.notice("Launcher sent its pictures by \(ContinuousClock.now - start, privacy: .public)")
  }

  func icons(paths: [String], reply: HostReply) async {
    await apps.icons(paths) { reply.blob(blob: .appIcon(path: $0, png: $1)) }
  }

  func update(key: String, report: UpdateReport) async {
    await updater.installFromClient(requester: key) { report.send(stage: $0) }
  }

  nonisolated func bridge(bridge: HostBridge, advert: PairingAdvert) {
    bridges.offer(bridge, advert: advert)
  }

  nonisolated func tunnel(id: UInt64, message: TunnelMessage) {
    bridges.receive(message, from: id)
  }

  nonisolated func unbridge(id: UInt64) {
    bridges.leave(id)
  }
}
