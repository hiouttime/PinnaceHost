import AppKit
import Foundation
import OSLog
import PinnaceHostKit
import PinnaceProtocol

private let log = Logger.host("AppLauncher")

/// The windows shown on the stage, the display every session sees: putting one there, keeping it filling the stage,
/// following the windows it opens, and where each goes back to when the last session ends.
final class StageWindows {
  private let launcher = AppLauncher()
  /// The stage, while there is one.
  private let stage: () -> VirtualDisplay?
  /// Sends what only the operating session acts on: its window closing, a window coming in its place, or its close button.
  private let tellController: (ControlResponse) -> Void
  /// The stage's points changed to make room for a window, so every stream crops the display anew.
  private let onDisplayChanged: () -> Void
  /// A window was put on the stage, and the input focus may be on the stage with it.
  private let onPlaced: () -> Void
  /// Told when the stage begins or stops showing a window.
  private let onShowsWindow: (Bool) -> Void

  /// The window shown on the stage.
  private var placement: WindowPlacement? {
    didSet { if (oldValue == nil) != (placement == nil) { onShowsWindow(placement != nil) } }
  }
  /// The windows shown before the current one. They stay on the stage, behind the current one, so showing one again only
  /// brings it forward; all go back when the last session ends.
  private var kept: [WindowPlacement] = []
  /// Where windows go back to: every window's frame just before the stage was last made or the spare taken for it, as
  /// making it brings back the windows macOS remembers on a display with its ID, and each window's before it was last put
  /// on the stage from the phone.
  private var homes: [CGWindowID: CGRect] = [:]
  /// Every window that existed when the last one was put on the stage: a window not among them is new.
  private var windowsAtPlacement: Set<CGWindowID>?
  /// Another app whose window is awaited on the stage.
  private var follow: (pid: pid_t, task: Task<Void, Never>)?
  /// Launches under way, which move windows and focus themselves.
  private var launching = 0
  /// Looks for the shown window closing, while the stage shows one.
  private var placementWatch: Task<Void, Never>?
  /// Keeps a newly shown window filling the stage while its app settles there.
  private var settling: Task<Void, Never>?
  /// Room the shown window took on the stage beyond the minimum its app lists, as its app kept it larger than that.
  /// Kept until another window is shown or the phone turns, so the stage doesn't shrink and grow again with each of
  /// its app's layouts.
  private var extraRoom = CGSize.zero
  /// Room a focused auxiliary panel takes on the stage while it is up: an open panel is at least 829 pt wide, more than a
  /// phone held upright, and would leave its buttons off the edge.
  private var panelRoom = CGSize.zero
  /// Title-bar buttons of the placed standard window, relative to its top-left corner.
  private var placedButtons: AppLauncher.WindowButtons?
  /// Title-bar buttons of a focused auxiliary window (such as Quick Look), relative to its top-left corner.
  private var auxiliary: (id: CGWindowID, buttons: AppLauncher.WindowButtons)?
  private var auxiliaryWatch: Task<Void, Never>?
  private var controlsSync: Task<Void, Never>?
  /// Every title-bar button on the stage, from the stage area's top-left corner. The phone's pointer doesn't go there.
  private(set) var titleBarButtons: [CGRect] = []
  /// Normalized traffic-light cluster of the active window on the stage, for the phone's two-step close control.
  private(set) var closeButton: WireRect?

  init(
    stage: @escaping () -> VirtualDisplay?, tellController: @escaping (ControlResponse) -> Void,
    onDisplayChanged: @escaping () -> Void, onPlaced: @escaping () -> Void,
    onShowsWindow: @escaping (Bool) -> Void
  ) {
    self.stage = stage
    self.tellController = tellController
    self.onDisplayChanged = onDisplayChanged
    self.onPlaced = onPlaced
    self.onShowsWindow = onShowsWindow
  }

  /// Whether the stage shows a window.
  var showsWindow: Bool { placement != nil }

  /// Presses the close button of whichever window is active on the stage (auxiliary panel first, else placed window).
  func closeActiveWindow() async throws(LaunchError) {
    guard let id = auxiliary?.id ?? placement?.windowID else { return }
    _ = try await launcher.close(window: id, waitForClose: false)
  }

  /// Opens the app at `path` and puts its window on the stage, replying `launched` or `launchFailed`.
  func open(appAt path: String, reply: (ControlResponse) -> Void) async {
    await launch(reply: reply) { room, fills throws(LaunchError) in
      try await launcher.open(appAt: path, in: room, fills: fills)
    }
  }

  /// Puts window `id` on the stage, replying `launched` or `launchFailed`.
  func show(window id: CGWindowID, reply: (ControlResponse) -> Void) async {
    await launch(showing: id, reply: reply) { room, fills throws(LaunchError) in
      try await launcher.show(window: id, in: room, fills: fills)
    }
  }

  /// Chooses item `item` of the Dock menu of the app at `path`, replying `actionFailed` when it can't, and puts on the
  /// stage the window it brings forward within 10 s, as Parallels Desktop's Control Center or a virtual machine it
  /// resumes: a new one, or one of that app's.
  func pressDockMenuItem(_ item: [Int], ofAppAt path: String, reply: (ControlResponse) -> Void) async {
    cancelFollow(uncover: false)
    launching += 1
    defer { launching -= 1 }
    let windowsBefore = WindowServer.windowIDs()
    let focusBefore = await frontmostStandardWindow()?.id
    do throws(MenuBarError) {
      try await DockMenuReader().press(item, ofAppAt: path)
    } catch {
      return reply(.actionFailed(failure: Failure(error)))
    }
    let start = ContinuousClock.now
    while ContinuousClock.now - start < .seconds(10) {
      try? await Task.sleep(for: .milliseconds(100))
      guard let focus = await frontmostStandardWindow(), focus.id != focusBefore, focus.id != placement?.windowID,
            !windowsBefore.contains(focus.id) || focus.app.bundleURL?.path == path
      else { continue }
      reply(.stageWindow(.awaiting(appName: focus.app.localizedName ?? "")))
      return await show(window: focus.id, reply: reply)
    }
  }

  /// The stage is about to be made, or the spare taken for it: the windows' frames now are where those that come onto it
  /// go back to.
  func stageWillBeMade() {
    homes = WindowServer.frames()
  }

  /// Stops post-launch settling and clears earlier room overrides before the stage itself changes size, so window events
  /// emitted mid-resize don't race against the new geometry.
  func stageWillResize() {
    settling?.cancel()
    settling = nil
    extraRoom = .zero
    panelRoom = .zero
  }

  /// The stage took a new size at its own scale again, which the shown window and any focused auxiliary panel follow.
  /// A desktop's windows stay as macOS keeps them, their buttons the pointer's like any other place.
  func stageResized() async {
    guard stage()?.desktop == false else { return clearControls() }
    await fitPlacedWindow(resized: true)
    await syncButtons()
  }

  /// The last session ended and the stage is no longer shown: puts every window shown on it back where it came from, off
  /// `stageBounds`, and returns how many. Those are the windows put there from the phone, and every other one there, as
  /// macOS brings back the windows it remembers on a display with the stage's ID, and apps open new ones on it.
  func restoreAll(offStage stageBounds: CGRect) async -> Int {
    cancelFollow(uncover: false)
    settling?.cancel()
    settling = nil
    windowsAtPlacement = nil
    let placed = [placement].compactMap { $0 } + kept
    placement = nil
    kept = []
    clearControls()
    watchPlacements()
    let others = await launcher.windowsShown(in: stageBounds).filter { shown in
      !placed.contains { $0.windowID == shown.windowID }
    }
    for placement in placed + others {
      await launcher.restore(placement, to: home(of: placement.windowID, offStage: stageBounds))
    }
    return placed.count + others.count
  }

  /// Runs `body` with the stage's usable area, made ready for the window it places, and whether the window fills it
  /// (not on a desktop), and replies `launched`, or
  /// `launchFailed` when either fails. The window shown before stays on the stage, unless it is `windowID`, and goes back
  /// when the last session ends.
  private func launch(
    showing windowID: UInt32? = nil,
    reply: (ControlResponse) -> Void,
    _ body: (@escaping AppLauncher.WindowArea, Bool) async throws(LaunchError) -> WindowPlacement
  ) async {
    cancelFollow(uncover: false)
    launching += 1
    defer { launching -= 1 }
    let start = ContinuousClock.now
    let step = { (name: String) in
      log.notice("Launch: \(name, privacy: .public) at \(ContinuousClock.now - start, privacy: .public)")
    }
    do throws(LaunchError) {
      guard let stage = stage() else { throw .displayNotFound("Pinnace") }
      // The window shown before stays on the phone's display, behind the next one, until the session ends.
      if let previous = placement, previous.windowID != windowID {
        placement = nil
        clearControls()
        kept.append(previous)
      }
      extraRoom = .zero
      panelRoom = .zero
      let placed = try await body({ [self] id in
        await makeRoom(for: id)
        return stage.windowArea
      }, !stage.desktop)
      step("window \(placed.windowID) placed")
      if let frame = placed.frame { homes[placed.windowID] = frame }
      // A window shown before keeps its first placement, which knows whether it was minimized or full screen; so does
      // the shown one shown again.
      let earlier = kept.first { $0.windowID == placed.windowID }
      kept.removeAll { $0.windowID == placed.windowID }
      if placement == nil { placement = earlier ?? placed }
      watchPlacements()
      windowsAtPlacement = WindowServer.windowIDs()
      // The window is on the phone's display, already filled to it, so the phone stops waiting. A window that needs more
      // room gets it after: its app is often too busy right after the move to be asked again for seconds.
      reply(.stageWindow(.shown))
      step("launched sent")
      settle()
      // An input focused before the window came over is now on the phone's display, though focus never moved.
      onPlaced()
    } catch {
      reply(.stageWindow(.launchFailed(failure: Failure(error))))
      step("failed: \(error.description)")
    }
  }

  /// Tells the operating session when the shown window closes and nothing remains on the stage, for the phone to open
  /// its launcher; when an earlier window is still on the stage underneath, it takes over instead. After a modal window,
  /// which its app may only order out once answered, the window its app goes on to show comes first.
  private func watchPlacements() {
    placementWatch?.cancel()
    guard let shown = placement else { return placementWatch = nil }
    let id = shown.windowID
    placementWatch = Task {
      for await event in WindowServer.events(watching: [id])
      where event == .closed(id) || shown.isModal && event == .orderedOut(id) {
        guard placement?.windowID == id else { return }
        placement = nil
        windowsAtPlacement = nil
        clearControls()
        if shown.isModal, let next = await launcher.window(after: shown), placement == nil, launching == 0 {
          await resume(window: next)
        }
        await resumeUnderlyingWindow()
        return
      }
    }
  }

  private func resumeUnderlyingWindow() async {
    while placement == nil, launching == 0, let underlying = kept.last(where: isOnStage) {
      await resume(window: underlying.windowID)
      if placement == nil { kept.removeAll { $0.windowID == underlying.windowID } }
    }
    if placement == nil, launching == 0 {
      tellController(.stageWindow(.closed))
    }
  }

  /// Puts window `id` on the stage in place of one that closed, telling the operating session only when it is shown.
  private func resume(window id: CGWindowID) async {
    await show(window: id) { [self] response in
      if case .stageWindow(.shown) = response { tellController(.stageWindow(.shown)) }
    }
  }

  /// Keeps the shown window filling the stage for 15 s after it was placed, then reads its title bar buttons. Many apps
  /// lay a window out again on the display it came to, as the phone's has twice the pixels per point, which left it
  /// shorter than the display, after it had filled it; the window server tells each move and size change.
  private func settle() {
    settling?.cancel()
    clearControls()
    guard let windowID = placement?.windowID, stage()?.desktop == false else { return }
    // Made before the task starts, so no change is missed meanwhile.
    let events = WindowServer.events(watching: [windowID], for: 15)
    settling = Task {
      await fitPlacedWindow()
      await syncButtons(wait: true)
      for await event in events where event == .moved(windowID) || event == .resized(windowID) {
        guard !Task.isCancelled, placement?.windowID == windowID else { return }
        await fitPlacedWindow()
        if event == .resized(windowID), let buttons = await launcher.windowButtons(of: windowID),
           placement?.windowID == windowID {
          placedButtons = buttons
          placeButtons()
        }
      }
    }
  }

  /// Fills the shown window to the stage's area, after the stage changed size or the window was placed. When its app
  /// answers and still keeps the window larger than the area, the stage gets more points so the rest of it shows.
  private func fitPlacedWindow(resized: Bool = false) async {
    guard let stage = stage(), let placement else { return }
    defer { placeButtons() }
    await makeRoom(for: placement.windowID, notify: !resized)
    guard let kept = await launcher.fill(placement, in: stage.area, resized: resized),
          kept.width > stage.area.width + 1 || kept.height > stage.area.height + 1
    else { return }
    log.info("Window \(placement.windowID) kept \(Int(kept.width))x\(Int(kept.height)) pt on a \(Int(stage.area.width))x\(Int(stage.area.height)) pt area; making room")
    extraRoom = CGSize(width: max(extraRoom.width, kept.width), height: max(extraRoom.height, kept.height))
    await makeRoom(for: placement.windowID, notify: !resized)
    await launcher.fill(placement, in: stage.area)
  }

  /// Recomputes `titleBarButtons` and `closeButton` from the windows' current frames on `stage.area`.
  private func placeButtons() {
    let area = stage()?.area
    let locate = { (id: CGWindowID?, buttons: AppLauncher.WindowButtons?) -> (blocked: [CGRect], close: CGRect?) in
      guard let area, let id, let buttons, let origin = WindowServer.frame(of: id)?.origin else { return ([], nil) }
      let dx = origin.x - area.minX
      let dy = origin.y - area.minY
      return (
        buttons.blocked.map { $0.offsetBy(dx: dx, dy: dy) },
        buttons.closeCluster?.offsetBy(dx: dx, dy: dy)
      )
    }
    let placed = locate(placement?.windowID, placedButtons)
    let overlay = locate(auxiliary?.id, auxiliary?.buttons)
    titleBarButtons = placed.blocked + overlay.blocked
    let close = (auxiliary != nil ? overlay.close : placed.close).flatMap { local -> WireRect? in
      guard let area, CGRect(origin: .zero, size: area.size).intersects(local) else { return nil }
      return WireRect(CGRect(
        x: local.minX / area.width, y: local.minY / area.height,
        width: local.width / area.width, height: local.height / area.height
      ))
    }
    guard close != closeButton else { return }
    closeButton = close
    tellController(.stageWindow(.closeButton(rect: close)))
  }

  private func clearAuxiliary() {
    auxiliaryWatch?.cancel()
    auxiliaryWatch = nil
    auxiliary = nil
  }

  private func clearControls() {
    controlsSync?.cancel()
    controlsSync = nil
    clearAuxiliary()
    placedButtons = nil
    placeButtons()
  }

  /// Coalesces in-app UI notifications (such as a sheet opening or closing) to refresh window button availability.
  func scheduleControlsSync() {
    guard placement != nil, launching == 0 else { return }
    controlsSync?.cancel()
    controlsSync = Task {
      try? await Task.sleep(for: .milliseconds(90))
      if !Task.isCancelled { await syncButtons() }
    }
  }

  private func syncButtons(focus: AppLauncher.FocusedWindow? = nil, wait: Bool = false) async {
    guard let placed = placement, launching == 0, let stage = stage(), !stage.desktop else { return }
    let current: AppLauncher.FocusedWindow? = if let focus { focus } else {
      await launcher.focusedWindow(of: placed.processIdentifier)
    }
    let buttons = await launcher.windowButtons(of: placed.windowID, wait: wait)
    guard placement?.windowID == placed.windowID, launching == 0 else { return }
    placedButtons = buttons
    if let current, current.kind == .auxiliary, current.id != placed.windowID {
      await fitPanel(current.id, of: placed.processIdentifier)
      if let overlay = await launcher.windowButtons(of: current.id), placement?.windowID == placed.windowID {
        auxiliary = (current.id, overlay)
        watchAuxiliary(current.id)
      } else {
        clearAuxiliary()
      }
    } else {
      clearAuxiliary()
      await releasePanelRoom()
    }
    placeButtons()
  }

  /// Brings an auxiliary panel that is off the stage, or larger than it, into the stage's area. One its app won't let be
  /// that small, as an open panel on a phone held upright, gets the stage more points while it is up, the shown window
  /// filled to them behind it, as a window that needs more room gets them; `releasePanelRoom()` gives them back.
  private func fitPanel(_ id: CGWindowID, of processIdentifier: pid_t) async {
    guard let stage = stage() else { return }
    let fits = { (size: CGSize) in size.width <= stage.area.width + 1 && size.height <= stage.area.height + 1 }
    let grow = { [self] (size: CGSize) in
      panelRoom = CGSize(width: max(panelRoom.width, size.width), height: max(panelRoom.height, size.height))
      await fitPlacedWindow()
    }
    // The window server knows the smallest size before the panel is moved; an app may keep it larger still, which shows
    // once the panel was fitted.
    if let minimum = WindowServer.minimumSize(of: id), !fits(minimum) { await grow(minimum) }
    guard let frame = WindowServer.frame(of: id), !stage.area.insetBy(dx: -2, dy: -2).contains(frame) else { return }
    await launcher.fitAuxiliary(window: id, of: processIdentifier, in: stage.area)
    guard let kept = WindowServer.frame(of: id)?.size, !fits(kept) else { return }
    await grow(kept)
    await launcher.fitAuxiliary(window: id, of: processIdentifier, in: stage.area)
  }

  /// Gives back the points an auxiliary panel took, once it closed or the shown window has focus again.
  private func releasePanelRoom() async {
    guard panelRoom != .zero else { return }
    panelRoom = .zero
    await fitPlacedWindow()
  }

  private func watchAuxiliary(_ id: CGWindowID) {
    auxiliaryWatch?.cancel()
    let events = WindowServer.events(watching: [id])
    auxiliaryWatch = Task {
      for await event in events {
        guard !Task.isCancelled, auxiliary?.id == id else { return }
        switch event {
        case .moved(id):
          placeButtons()
        case .resized(id):
          if let buttons = await launcher.windowButtons(of: id), auxiliary?.id == id {
            auxiliary = (id, buttons)
            placeButtons()
          }
        case .closed(id), .orderedOut(id):
          clearAuxiliary()
          await releasePanelRoom()
          placeButtons()
          return
        default:
          break
        }
      }
    }
  }

  /// Gives the stage's area the points window `id` needs, and no more: the phone's own size, or the smallest the window's
  /// app lets it be when that is larger, as Music's 980 pt wide window on a phone held upright, which then shows all of
  /// it, smaller. A window that fits the phone gets the phone's size back from the one before. An auxiliary panel that
  /// is up keeps the room it took.
  private func makeRoom(for id: CGWindowID, notify: Bool = true) async {
    guard let stage = stage() else { return }
    let minimum = WindowServer.minimumSize(of: id) ?? .zero
    let needed = CGSize(
      width: max(minimum.width, extraRoom.width, panelRoom.width),
      height: max(minimum.height, extraRoom.height, panelRoom.height)
    )
    guard await stage.fit(needed) else { return }
    log.info("Window \(id) needs at least \(Int(needed.width))x\(Int(needed.height)) pt; display points scaled \(stage.pointScale)")
    if notify { onDisplayChanged() }
  }

  /// Follows focus from the shown window: within the same app without covering the stream (pulling auxiliary panels such
  /// as Quick Look onto the stage if they opened elsewhere), or into another app with a Dock icon, or a helper showing
  /// its windows, when the shown window is still open on the stage.
  func focusChanged() async {
    // A full screen shows the focused window wherever it was, at its own size, as the Mac's own displays are covered. An
    // extended display leaves every window where macOS puts it, as a second screen does: only what the launcher opens
    // comes over.
    if let stage = stage(), stage.desktop {
      guard stage.mode == .fullScreen, launching == 0, let focus = await frontmostStandardWindow(),
            WindowServer.frame(of: focus.id).map({ !CGDisplayBounds(stage.id).intersects($0) }) == true
      else { return }
      return await show(window: focus.id, reply: tellController)
    }
    guard let placed = placement, launching == 0, let app = TargetApp.frontmost, TargetApp.dockApp(of: app) != nil
    else { return }

    if app.processIdentifier != placed.processIdentifier {
      guard follow?.pid != app.processIdentifier, isStillShowing(placed) else { return }
      cancelFollow(uncover: false)
      let pid = app.processIdentifier
      follow = (pid, Task { await awaitWindow(of: app, replacing: placed.windowID) })
      return
    }

    cancelFollow(uncover: true)
    let focus = await launcher.focusedWindow(of: placed.processIdentifier)
    guard placement?.windowID == placed.windowID, launching == 0 else { return }

    if let focus, focus.id != placed.windowID, focus.kind == .standard,
       windowsAtPlacement?.contains(focus.id) == false || isStillShowing(placed) {
      await show(window: focus.id, reply: tellController)
    } else {
      await syncButtons(focus: focus)
    }
  }

  /// Watches `app` after it took focus from `shownID` on the stage: a new standard window comes over at once; an
  /// existing focused window (such as Safari opening a new tab) comes over after `350 ms` if no new window opens first.
  private func awaitWindow(of app: NSRunningApplication, replacing shownID: CGWindowID) async {
    let pid = app.processIdentifier
    tellController(.stageWindow(.awaiting(appName: app.localizedName ?? "")))
    let start = ContinuousClock.now
    var reusableSince: ContinuousClock.Instant?
    while ContinuousClock.now - start < .seconds(10) || !app.isFinishedLaunching && ContinuousClock.now - start < .seconds(30) {
      if let focus = await launcher.focusedWindow(of: pid), focus.kind == .standard, focus.id != shownID {
        let isNew = windowsAtPlacement?.contains(focus.id) == false
        if isNew || reusableSince.map({ ContinuousClock.now - $0 >= .milliseconds(350) }) == true {
          follow = nil
          return await show(window: focus.id, reply: tellController)
        }
        if app.isFinishedLaunching, reusableSince == nil { reusableSince = .now }
      } else {
        reusableSince = nil
      }
      try? await Task.sleep(for: .milliseconds(100))
      guard !Task.isCancelled, follow?.pid == pid, placement?.windowID == shownID, launching == 0 else { return }
    }
    guard !Task.isCancelled, follow?.pid == pid, placement?.windowID == shownID, launching == 0 else { return }
    follow = nil
    tellController(.stageWindow(.noWindow))
  }

  private func cancelFollow(uncover: Bool) {
    guard let active = follow else { return }
    follow = nil
    active.task.cancel()
    if uncover { tellController(.stageWindow(.noWindow)) }
  }

  private func isStillShowing(_ placed: WindowPlacement) -> Bool {
    guard let owner = NSRunningApplication(processIdentifier: placed.processIdentifier), !owner.isTerminated, !owner.isHidden
    else { return false }
    return WindowServer.isOnScreen(placed.windowID)
  }

  private func isOnStage(_ placed: WindowPlacement) -> Bool {
    guard isStillShowing(placed), let stage = stage(), let frame = WindowServer.frame(of: placed.windowID) else {
      return false
    }
    return CGDisplayBounds(stage.id).intersects(frame.insetBy(dx: 2, dy: 2))
  }

  /// The frontmost app's focused standard window, and the app with a Dock icon that shows it.
  private func frontmostStandardWindow() async -> (id: CGWindowID, app: NSRunningApplication)? {
    guard let app = TargetApp.frontmost, let owner = TargetApp.dockApp(of: app),
          let focus = await launcher.focusedWindow(of: app.processIdentifier), focus.kind == .standard
    else { return nil }
    return (focus.id, owner)
  }

  /// Window `id`'s home, unless it is off the Mac's own displays: off every display, or where the stage is, as for a
  /// window an app parked left of the main display to keep for later, or one left on the spare when it was taken. Nil
  /// also for a window opened on the stage.
  private func home(of id: CGWindowID, offStage stageBounds: CGRect) -> CGRect? {
    homes[id].flatMap { home in
      let center = CGPoint(x: home.midX, y: home.midY)
      var displays: UInt32 = 0
      CGGetDisplaysWithPoint(center, 0, nil, &displays)
      return displays > 0 && !stageBounds.contains(center) ? home : nil
    }
  }
}
