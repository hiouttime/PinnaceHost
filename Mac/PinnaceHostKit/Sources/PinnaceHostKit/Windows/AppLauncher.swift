import AppKit
import ApplicationServices
import OSLog
import PinnaceProtocol

/// Steps of opening, showing and restoring windows are timed at notice level, so they're kept on disk:
/// `log show --last 10m --predicate 'category == "AppLauncher"'`.
private let log = Logger.host("AppLauncher")

/// Lists the Mac's windows and apps for the phone's launcher, and puts the chosen one filling the area of the phone's
/// virtual display.
///
/// Windows are moved with the Accessibility API, whose calls are synchronous IPC to the owning app, so every call runs
/// off the caller's actor.
public struct AppLauncher: Sendable {
  public init() {}

  /// Where a window goes: the usable part of the phone's display, in global coordinates, top-left origin, as
  /// `CGDisplayBounds` gives them, once the display is made ready for the window with the ID passed.
  public typealias WindowArea = @MainActor @Sendable (CGWindowID) async -> CGRect

  /// Opens the app at `path` and puts its front window in the area `room` gives for it, filling it when `fills` is true,
  /// else at its own size.
  @concurrent
  public func open(appAt path: String, in room: WindowArea, fills: Bool) async throws(LaunchError) -> WindowPlacement {
    guard AXIsProcessTrusted() else { throw .notTrusted }
    let appURL = URL(filePath: path)
    guard TargetApp.allows(url: appURL) else { throw .noWindow }
    let start = ContinuousClock.now
    let step = { (name: String) in
      log.notice("Open \(path, privacy: .public): \(name, privacy: .public) at \(ContinuousClock.now - start, privacy: .public)")
    }
    // Whether the app was running is told by its process, not its path: LaunchServices brings forward a running copy with
    // the same bundle identifier wherever it lives, as /Applications/Steam.app does the Steam client in Application Support.
    let running = Set(NSWorkspace.shared.runningApplications.map(\.processIdentifier))
    let configuration = NSWorkspace.OpenConfiguration()
    configuration.activates = true
    let opened: NSRunningApplication
    do {
      opened = try await NSWorkspace.shared.openApplication(at: appURL, configuration: configuration)
    } catch {
      throw .openFailed(error.localizedDescription)
    }
    let pid = opened.processIdentifier
    guard let app = AXUIElement.guestApplication(pid) else { throw .noWindow }
    let wasRunning = running.contains(pid)
    step(wasRunning ? "reopened" : "launched")
    // A running app reopened brings back its windows, or opens one, within 0.4 s as logged, so 2 s is all one that does
    // neither is waited for, as Parallels Desktop with its virtual machine suspended. The wait starts once the app runs:
    // Steam updating itself took 30 s to open.
    let wait: Double = wasRunning ? 2 : 30
    // A cold launch can take many seconds before its first window, and a running app without windows opens one when
    // reopened. An app without a Dock icon, as one in the status bar or in the background, opens no window by being
    // opened, so only one it already has open is shown.
    let hasDockIcon = opened.activationPolicy == .regular
    guard let window = hasDockIcon ? await ownWindow(ofApp: pid, within: wait) : ownWindow(ofApp: pid) else {
      let why = hasDockIcon ? "in \(Int(wait)) s" : "having no Dock icon"
      let listed = app.windows.map { $0.value(kAXSubroleAttribute) as? String ?? "no subrole" }.joined(separator: ", ")
      log.error("\(path, privacy: .public) showed no window of its own, \(why, privacy: .public); AX lists [\(listed, privacy: .public)]")
      throw .noWindow
    }
    step("\(window.isModal ? "modal" : "standard") window of pid \(window.processIdentifier) found")
    return try await place(window, in: room, fills: fills, step: step)
  }

  /// The window the app of `modal` shows within 2 s of that one closing, as its main window once signed in.
  @concurrent
  public func window(after modal: WindowPlacement) async -> CGWindowID? {
    await ownWindow(ofApp: modal.processIdentifier, within: 2)?.windowID
  }

  /// The window app `pid` shows for itself, waited for up to `seconds`. Accessibility lists it by the time the window
  /// server puts it on a Space, so it is looked for then, or when a Space changes, as reopening an app on another Space
  /// does, or when the app itself says a window came forward. Only events about every window come, as none is watched.
  private func ownWindow(ofApp pid: pid_t, within seconds: Double) async -> AXUIElement? {
    await check({ ownWindow(ofApp: pid) }, on: WindowServer.events(for: seconds).merged(withWindowNotificationsOf: pid))
  }

  /// The window app `pid` shows for itself now. An app can show its windows from a helper app it starts, as Steam shows
  /// all of them from Steam Helper, its Chromium browser process, and keeps a single 1×1 window itself.
  private func ownWindow(ofApp pid: pid_t) -> AXUIElement? {
    AXUIElementCreateApplication(pid).ownWindow ?? NSWorkspace.shared.runningApplications.lazy
      .filter { $0.processIdentifier != pid && TargetApp.dockApp(of: $0)?.processIdentifier == pid }
      .firstNonNil { AXUIElementCreateApplication($0.processIdentifier).ownWindow }
  }

  /// Puts window `id` in the area `room` gives for it, like `open(appAt:in:fills:)`.
  @concurrent
  public func show(window id: UInt32, in room: WindowArea, fills: Bool) async throws(LaunchError) -> WindowPlacement {
    guard AXIsProcessTrusted() else { throw .notTrusted }
    guard let app = WindowServer.ownerPID(of: id).flatMap(AXUIElement.guestApplication) else { throw .windowNotFound }
    // A hung app is given up on after 1 s, as the window it would show isn't going to come any sooner.
    AXUIElementSetMessagingTimeout(app, 1)
    let start = ContinuousClock.now
    let step = { (name: String) in
      log.notice("Show window \(id): \(name, privacy: .public) at \(ContinuousClock.now - start, privacy: .public)")
    }
    let window = try await reach(id, of: app)
    step("window found")
    return try await place(window, in: room, fills: fills, step: step)
  }

  /// Window `id` of `app`. Accessibility lists only the windows on each display's current Space, so when it isn't listed
  /// its app is brought forward, which switches to its Space, and it is waited for up to 2 s. A hung app is given up on
  /// at once, as the window isn't going to come any sooner.
  private func reach(_ id: CGWindowID, of app: AXUIElement) async throws(LaunchError) -> AXUIElement {
    let events = WindowServer.events(watching: [id], for: 2)
    guard let listed = app.answeringWindows else { throw .notResponding(AXError.cannotComplete.rawValue) }
    if !listed.contains(where: { $0.windowID == id }) { app.set(kAXFrontmostAttribute, true as CFBoolean) }
    guard let window = await check({ app.window(id) }, on: events) else { throw missingWindow(id, of: app) }
    return window
  }

  /// Presses the close button of window `id`. When `waitForClose` is true (as from the launcher), waits up to 2 s and
  /// returns whether the window closed or ordered out; on the live stream it returns as soon as the press succeeds.
  @concurrent
  public func close(window id: UInt32, waitForClose: Bool = true) async throws(LaunchError) -> Bool {
    guard AXIsProcessTrusted() else { throw .notTrusted }
    guard let app = WindowServer.ownerPID(of: id).flatMap(AXUIElement.guestApplication) else { throw .windowNotFound }
    // A hung app is given up on after 1 s, like `show`.
    AXUIElementSetMessagingTimeout(app, 1)
    guard let current = app.answeringWindows else { throw .notResponding(AXError.cannotComplete.rawValue) }
    guard let window = app.window(id, in: current) else { throw missingWindow(id, of: app) }
    guard let button = window.element(kAXCloseButtonAttribute) else { throw .cannotClose }
    let events = waitForClose ? WindowServer.events(watching: [id], for: 2) : nil
    let pressed = AXUIElementPerformAction(button, kAXPressAction as CFString)
    guard pressed == .success else { throw .notResponding(pressed.rawValue) }
    guard let events else { return true }
    for await event in events where event == .closed(id) || event == .orderedOut(id) {
      return true
    }
    return false
  }

  /// Logs what the window server and Accessibility know of window `id`, which Accessibility didn't list, and tells
  /// a window that is gone from one Accessibility can't reach. See them with
  /// `log show --last 10m --predicate 'category == "AppLauncher"'`.
  private func missingWindow(_ id: UInt32, of app: AXUIElement) -> LaunchError {
    let info = WindowServer.info(of: id)
    var raw: CFTypeRef?
    let axError = AXUIElementCopyAttributeValue(app, kAXWindowsAttribute as CFString, &raw)
    let listed = (raw as? [AXUIElement] ?? []).compactMap(\.windowID)
    let running = NSRunningApplication(processIdentifier: app.processIdentifier)
    log.error("""
      Window \(id) of \(running?.bundleIdentifier ?? "pid \(app.processIdentifier)", privacy: .public) not in AX: \
      window server has it \(info != nil), on screen \(info?[kCGWindowIsOnscreen as String] as? Bool ?? false), \
      layer \(info?[kCGWindowLayer as String] as? Int ?? -1), \
      bounds \(String(describing: info?[kCGWindowBounds as String]), privacy: .public); \
      app running \(running != nil), hidden \(running?.isHidden ?? false), frontmost \(running?.isActive ?? false); \
      AX windows error \(axError.rawValue), listed \(listed.map(String.init).joined(separator: ","), privacy: .public)
      """)
    guard info != nil, running != nil else { return .windowNotFound }
    guard axError == .success else { return .notResponding(axError.rawValue) }
    return .windowUnreachable
  }

  /// The window with keyboard focus in an app.
  public struct FocusedWindow: Sendable {
    public enum Kind: Sendable {
      case standard, auxiliary, ignored
    }

    public let id: CGWindowID
    public let kind: Kind
    public let frame: CGRect?
  }

  /// The focused window of `processIdentifier`. The system-wide element's focused application fails while some apps,
  /// such as Microsoft Word, are in front, so the app is asked directly.
  @concurrent
  public func focusedWindow(of processIdentifier: pid_t) async -> FocusedWindow? {
    guard let app = AXUIElement.guestApplication(processIdentifier) else { return nil }
    AXUIElementSetMessagingTimeout(app, 1)
    guard let window = app.element(kAXFocusedWindowAttribute), let id = window.windowID else { return nil }
    let role = window.value(kAXRoleAttribute) as? String
    let subrole = window.value(kAXSubroleAttribute) as? String ?? ""
    let identifier = window.value(kAXIdentifierAttribute) as? String
    // Modeless open/save panels (`NSOpenPanel.begin`) report `AXStandardWindow`, though they are transient dialogs.
    let isDialogPanel = window.isModal
      || identifier == "open-panel" || identifier == "save-panel"
      || (window.element(kAXCancelButtonAttribute) != nil && window.element(kAXFullScreenButtonAttribute) == nil)
    let kind: FocusedWindow.Kind = if role == kAXSheetRole || subrole.isEmpty || subrole == "AXSheet" || subrole == kAXUnknownSubrole {
      .ignored
    } else if subrole == kAXStandardWindowSubrole, !isDialogPanel {
      .standard
    } else {
      .auxiliary
    }
    return FocusedWindow(id: id, kind: kind, frame: window.frame)
  }

  /// Moves an off-stage or oversized auxiliary panel (such as Quick Look or an open dialog) into `area`, shrinking it
  /// only when it exceeds `area`, and re-applying once if an opening animation pulls it back.
  @concurrent
  public func fitAuxiliary(window id: CGWindowID, of processIdentifier: pid_t, in area: CGRect) async {
    let app = AXUIElementCreateApplication(processIdentifier)
    AXUIElementSetMessagingTimeout(app, 1)
    guard let window = app.window(id) else { return }
    let sizable = window.isSettable(kAXSizeAttribute) == true
    let place = {
      guard let current = window.frame, !current.isEmpty else { return }
      let size = sizable
        ? CGSize(width: min(current.width, area.width), height: min(current.height, area.height))
        : current.size
      let target = CGRect(origin: self.origin(of: size, centeredIn: area), size: size)
      if sizable, size != current.size {
        window.setFrame(target)
      } else {
        var point = target.origin
        if let position = AXValueCreate(.cgPoint, &point) { window.set(kAXPositionAttribute, position) }
      }
      AXUIElementPerformAction(window, kAXRaiseAction as CFString)
    }
    place()
    try? await Task.sleep(for: .milliseconds(250))
    if window.frame.map({ !area.insetBy(dx: -2, dy: -2).contains($0) }) == true { place() }
  }

  /// The windows on screen whose centers are in `bounds` and whose apps list them to Accessibility, so `restore(_:to:)`
  /// can move them: the windows a person sees there, not the menu bars and helper windows apps keep there too.
  @concurrent
  public func windowsShown(in bounds: CGRect) async -> [WindowPlacement] {
    let shown = (CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID)
      as? [[String: Any]] ?? []).compactMap { info -> (id: CGWindowID, owner: pid_t)? in
      guard info[kCGWindowLayer as String] as? Int == 0, let id = info[kCGWindowNumber as String] as? CGWindowID,
            let owner = info[kCGWindowOwnerPID as String] as? pid_t, let frame = WindowServer.frame(in: info),
            bounds.contains(CGPoint(x: frame.midX, y: frame.midY))
      else { return nil }
      return (id, owner)
    }
    return Dictionary(grouping: shown, by: \.owner).flatMap { owner, windows in
      let app = AXUIElementCreateApplication(owner)
      AXUIElementSetMessagingTimeout(app, 1)
      let listed = Set((app.answeringWindows ?? []).compactMap(\.windowID))
      return windows.filter { listed.contains($0.id) }.map {
        WindowPlacement(processIdentifier: owner, windowID: $0.id, frame: nil)
      }
    }
  }

  /// Puts the window of `placement` off the phone's display: out of full screen, at `home`, or else centered on the main
  /// display at its size, then full screen or minimized again as it was before it came.
  @concurrent
  public func restore(_ placement: WindowPlacement, to home: CGRect?) async {
    let id = placement.windowID
    let start = ContinuousClock.now
    let step = { (name: String) in
      log.notice("Restore window \(id): \(name, privacy: .public) at \(ContinuousClock.now - start, privacy: .public)")
    }
    let app = AXUIElementCreateApplication(placement.processIdentifier)
    AXUIElementSetMessagingTimeout(app, 1)
    let window: AXUIElement
    do throws(LaunchError) {
      window = try await reach(id, of: app)
    } catch {
      // A hung app's window stays where it is, and the next window to go back doesn't wait on it.
      return step("\(error.description), left as it is")
    }
    // Put in full screen from the phone, it can't move until it has left.
    if window.value(fullScreenAttribute) as? Bool == true {
      guard await window.setFullScreen(false) else { return step("full screen exit didn't settle in 3 s, left as it is") }
      step("left full screen")
    }
    let display = CGDisplayBounds(CGMainDisplayID())
    guard let frame = home ?? WindowServer.frame(of: id).map({ fitted($0.size, in: display) }) else { return step("gone") }
    let tries = await window.setFrame(frame) { self.matches(id, frame) }
    step(tries.map { "\(frame) set \($0) times" } ?? "\(frame) set 6 times, at \(String(describing: WindowServer.frame(of: id)))")
    if placement.wasMinimized { window.set(kAXMinimizedAttribute, true as CFBoolean) }
    if placement.wasFullScreen { window.set(fullScreenAttribute, true as CFBoolean) }
  }

  /// Moves the window into `area`, filling it when `fills` is true, else at its own size no larger than `area` and
  /// centered in it, and brings it forward. It doesn't go full screen: with the Mac's
  /// displays sharing their Spaces, full screen switches the Space of every display, the covered ones too, with an
  /// animation of about a second on the way in and again on the way out. Each step is passed to `step` to be logged
  /// with the time since the launch began.
  private func place(
    _ window: AXUIElement, in room: WindowArea, fills: Bool, step: (String) -> Void
  ) async throws(LaunchError) -> WindowPlacement {
    // Brought forward, and later restored, through the process that owns the window, which may be a helper of the app
    // opened.
    let processIdentifier = window.processIdentifier
    let app = AXUIElementCreateApplication(processIdentifier)
    // Found again by its ID alone, to be filled, followed and put back.
    guard let windowID = window.windowID else { throw .cannotMove }
    // Asked before the window moves, so the display is already the size it needs when it arrives.
    let area = await room(windowID)
    let isInArea = { window.frame.map { area.contains(CGPoint(x: $0.midX, y: $0.midY)) } ?? false }
    let wasFullScreen = window.value(fullScreenAttribute) as? Bool == true
    let wasMinimized = window.value(kAXMinimizedAttribute) as? Bool == true

    // Already on the phone's display, full screen or shown earlier in the session: it only comes forward.
    if isInArea(), !wasMinimized {
      if fills, !wasFullScreen { await fill(window, in: area, step: step) }
      AXUIElementPerformAction(window, kAXRaiseAction as CFString)
      app.set(kAXFrontmostAttribute, true as CFBoolean)
      step("window \(windowID) already here, raised")
      return WindowPlacement(
        processIdentifier: processIdentifier, windowID: windowID, frame: nil, isModal: window.isModal
      )
    }

    if wasMinimized {
      let events = WindowServer.events(watching: [windowID], for: 1)
      window.set(kAXMinimizedAttribute, false as CFBoolean)
      let restored = await check({ window.value(kAXMinimizedAttribute) as? Bool == false ? true : nil }, on: events) {
        $0 == .orderedIn(windowID)
      }
      step(restored != nil ? "unminimized" : "still minimized after 1 s")
    }
    // A full-screen window can't move: it leaves its Space first.
    if wasFullScreen {
      step(await window.setFullScreen(false) ? "left full screen" : "full screen exit didn't settle in 3 s")
    }
    let placement = WindowPlacement(
      processIdentifier: processIdentifier, windowID: windowID, frame: window.frame, wasFullScreen: wasFullScreen,
      wasMinimized: wasMinimized, isModal: window.isModal
    )

    // Size, position, then size again: a window larger than its old display is clamped on the way over.
    let target = fills ? area : window.frame.map { fitted($0.size, in: area) } ?? area
    guard await window.setFrame(target, until: isInArea) != nil else {
      log.error("""
        Window \(windowID) of pid \(processIdentifier) didn't move into \(String(describing: area), privacy: .public): \
        at \(String(describing: window.frame), privacy: .public), position settable \
        \(String(describing: window.isSettable(kAXPositionAttribute))), size settable \
        \(String(describing: window.isSettable(kAXSizeAttribute)))
        """)
      throw .cannotMove
    }
    step("window \(windowID) moved to the phone's display")
    // Sized again once there: a size set while it was still on its old display was clamped to that display.
    if fills { await fill(window, in: area, step: step) }
    AXUIElementPerformAction(window, kAXRaiseAction as CFString)
    app.set(kAXFrontmostAttribute, true as CFBoolean)
    step("raised")
    return placement
  }

  /// Makes the window `placement` put on the phone's display fill `area` again, as the display changed size under it
  /// (`resized`) or its app laid it out again, and returns the size its app kept when it answered and refused `area`.
  @concurrent
  @discardableResult
  public func fill(_ placement: WindowPlacement, in area: CGRect, resized: Bool = false) async -> CGSize? {
    guard resized ? !matches(placement.windowID, area) : !isPlaced(placement.windowID, in: area) else { return nil }
    let start = ContinuousClock.now
    let step = { (name: String) in
      log.notice("Fill window \(placement.windowID): \(name, privacy: .public) at \(ContinuousClock.now - start, privacy: .public)")
    }
    guard let window = await answeringWindow(placement.windowID, of: placement.processIdentifier, step: step) else {
      return nil
    }
    return await fill(window, in: area, step: step)
  }

  /// Title-bar buttons of one window, relative to its top-left corner.
  public struct WindowButtons: Sendable, Equatable {
    /// Every window button (close, minimize, zoom, full-screen), kept clear of direct pointer moves and clicks.
    public let blocked: [CGRect]
    /// The traffic-light cluster to tap on the phone when the close button is enabled; nil when absent or blocked by a sheet.
    public let closeCluster: CGRect?
  }

  /// Title-bar buttons of window `id`, relative to its top-left corner; when `wait` is true, waits up to 10 s if its
  /// app is busy after moving.
  @concurrent
  public func windowButtons(of id: CGWindowID, wait: Bool = false) async -> WindowButtons? {
    let step = { (name: String) in log.notice("Title bar buttons of window \(id): \(name, privacy: .public)") }
    guard let pid = WindowServer.ownerPID(of: id),
          let window = await answeringWindow(id, of: pid, wait: wait, step: step),
          let origin = window.frame?.origin
    else { return nil }
    let local = { (button: AXUIElement?) -> CGRect? in
      guard let rect = button?.frame?.offsetBy(dx: -origin.x, dy: -origin.y), !rect.isEmpty else { return nil }
      return rect
    }
    let closeElement = window.element(kAXCloseButtonAttribute)
    let close = local(closeElement)
    let others = [kAXMinimizeButtonAttribute, kAXZoomButtonAttribute, kAXFullScreenButtonAttribute]
      .compactMap { local(window.element($0)) }
    let hasSheet = (window.value(kAXChildrenAttribute) as? [AXUIElement] ?? []).contains {
      $0.value(kAXRoleAttribute) as? String == kAXSheetRole
    }
    let canClose = closeElement?.value(kAXEnabledAttribute) as? Bool == true && !hasSheet
    let cluster = canClose ? close.map { red in
      others.filter { hypot($0.midX - red.midX, $0.midY - red.midY) < 80 }.reduce(red) { $0.union($1) }
    } : nil
    let found = WindowButtons(blocked: [close].compactMap { $0 } + others, closeCluster: cluster)
    if wait { step("\(found.blocked.count) found, close \(found.closeCluster != nil)") }
    return found
  }

  /// Window `id` of `processIdentifier` once its app answers. Right after its window first comes to the phone's display
  /// an app is often too busy to answer for seconds, as it lays the window out again for Retina, so `wait` asks again
  /// for up to 10 s.
  private func answeringWindow(
    _ id: CGWindowID, of processIdentifier: pid_t, wait: Bool = true, step: (String) -> Void = { _ in }
  ) async -> AXUIElement? {
    guard let app = AXUIElement.guestApplication(processIdentifier) else { return nil }
    AXUIElementSetMessagingTimeout(app, 1)
    let start = ContinuousClock.now
    var windows = app.answeringWindows
    while windows == nil, wait, ContinuousClock.now - start < .seconds(10) {
      try? await Task.sleep(for: .milliseconds(100))
      windows = app.answeringWindows
    }
    guard let windows else {
      if wait { step("app didn't answer in 10 s") }
      return nil
    }
    guard let window = app.window(id, in: windows) else {
      if wait { step("not listed by its app") }
      return nil
    }
    return window
  }

  /// Sizes `window`, already on the phone's display, until it matches `area`, as the window server shows it. Accessibility
  /// reports the frame asked for at once, while Chromium and Electron apps such as magpie apply it a moment later, if at
  /// all. Returns the size its app kept when it answered and refused `area`: centered when smaller, or from the top-left
  /// corner when larger so the display can make room.
  @discardableResult
  private func fill(_ window: AXUIElement, in area: CGRect, step: (String) -> Void) async -> CGSize? {
    guard let id = window.windowID, !matches(id, area) else { return nil }
    // A fixed-size window, such as a settings window, would never take the size. Only a refusal says so: an app too busy
    // to answer leaves it unknown, and it is still asked.
    let sizable = window.isSettable(kAXSizeAttribute)
    if sizable != false, let tries = await window.setFrame(area, until: { self.matches(id, area) }) {
      step("window \(id) filled the display, frame set \(tries) times")
      return nil
    }
    // Its app keeps its own size, as for a settings window, Photo Booth's keeping its aspect ratio or Parallels Desktop's
    // Control Center its height. An app that never answered may still take the size once it does, so its window is left
    // to be filled again.
    guard (sizable ?? window.isSettable(kAXSizeAttribute)) != nil, let size = WindowServer.frame(of: id)?.size else {
      step("window \(id) at \(String(describing: WindowServer.frame(of: id))) after 6 sets, wanted \(area)")
      return nil
    }
    let frame = CGRect(origin: origin(of: size, centeredIn: area), size: size)
    let tries = await window.setFrame(frame) { self.isAt(id, frame.origin) }
    step(tries.map { "window \(id) keeps its size \(size), placed in \($0) sets" }
      ?? "window \(id) at \(String(describing: WindowServer.frame(of: id))) after 6 sets, wanted \(frame)")
    return size
  }

  /// Whether window `id` already fits inside `area` where `fill` puts it: filling `area`, or kept smaller by its app and
  /// centered in it.
  private func isPlaced(_ id: CGWindowID, in area: CGRect) -> Bool {
    WindowServer.frame(of: id).map {
      $0.width <= area.width + 1 && $0.height <= area.height + 1
        && isAt($0.origin, origin(of: $0.size, centeredIn: area))
    } ?? false
  }

  /// Where a window of `size` goes in `area`: centered along each side it is shorter than, and from the area's start along
  /// each it isn't, the display making room for the rest.
  private func origin(of size: CGSize, centeredIn area: CGRect) -> CGPoint {
    CGPoint(
      x: size.width < area.width - 1 ? (area.midX - size.width / 2).rounded() : area.minX,
      y: size.height < area.height - 1 ? (area.midY - size.height / 2).rounded() : area.minY
    )
  }

  /// A frame of `size`, no larger than `area`, where `origin(of:centeredIn:)` puts it.
  private func fitted(_ size: CGSize, in area: CGRect) -> CGRect {
    let size = CGSize(width: min(size.width, area.width), height: min(size.height, area.height))
    return CGRect(origin: origin(of: size, centeredIn: area), size: size)
  }

  /// Whether window `id` fills `area` from its top-left corner, as the window server shows it.
  private func matches(_ id: CGWindowID, _ area: CGRect) -> Bool {
    WindowServer.frame(of: id).map {
      isAt($0.origin, area.origin) && abs($0.width - area.width) <= 1 && abs($0.height - area.height) <= 1
    } ?? false
  }

  private func isAt(_ id: CGWindowID, _ point: CGPoint) -> Bool {
    WindowServer.frame(of: id).map { isAt($0.origin, point) } ?? false
  }

  private func isAt(_ a: CGPoint, _ b: CGPoint) -> Bool {
    abs(a.x - b.x) <= 1 && abs(a.y - b.y) <= 1
  }
}
