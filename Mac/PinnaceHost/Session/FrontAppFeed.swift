import AppKit
import Foundation
import OSLog
import PinnaceCore
import PinnaceHostKit
import PinnaceProtocol

private let log = Logger.host("FrontAppFeed")

/// What follows the frontmost app to the phones: its menu bar, its Touch Bar, and the text input focus is in.
final class FrontAppFeed {
  /// Nil when this macOS has no Touch Bar simulator to start.
  private let touchBarReader = TouchBarReader()
  private let menuReader = MenuBarReader()
  /// The stage's area, while there is a stage; only an input on it is told to the phone.
  private let stageArea: () -> CGRect?
  /// Every session, for what all of them show.
  private let sessions: () -> [SessionLink]
  /// Sends to the session operating the Mac.
  private let tellController: (ControlResponse) -> Void

  /// The app last seen in front, other than the host itself.
  private var target: NSRunningApplication?
  /// Previews of the tabs in Touch Bar tab scrubbers, by title, captured as each tab is shown.
  private var tabPreviews: [String: Data] = [:]
  /// Coalesces in-app UI, focus, and title changes before reading and diffing the Touch Bar.
  private var touchBarSync: Task<Void, Never>?
  /// The last Touch Bar broadcast or replied, so unchanged snapshots are not re-sent.
  private var lastSentTouchBar: (pid: pid_t, items: [TouchBarItem])?
  /// Where focus is sent to the phone once it settles: an app coming forward can report it in a text field, then in
  /// the window, within milliseconds.
  private var focusFollow: Task<Void, Never>?
  /// A click that ended while `focusFollow` waits; it counts for the focus read that follows.
  private var pendingTap: CGPoint?
  /// The text input focus is in, while it is in one.
  private var focusedText: FocusedText?
  /// What the operating phone was last told of the input focus, so a notification that changed nothing sends nothing.
  private var sentState: TextInputState?
  /// Coalesces the burst of value and selection notifications one keystroke sets off.
  private var caretFollow: Task<Void, Never>?
  /// The app that came forward, read once it has settled.
  private var appFollow: Task<Void, Never>?
  /// Set when the session ends: a request still in flight then schedules no Touch Bar read after it.
  private var stopped = false

  init(stageArea: @escaping () -> CGRect?, sessions: @escaping () -> [SessionLink], tellController: @escaping (ControlResponse) -> Void) {
    self.stageArea = stageArea
    self.sessions = sessions
    self.tellController = tellController
  }

  /// Ends following with the session: what it was reading or sending stops, and the Touch Bar session ends.
  func stop() {
    stopped = true
    [touchBarSync, focusFollow, caretFollow, appFollow].forEach { $0?.cancel() }
    touchBarReader?.invalidate()
  }

  /// Sends the frontmost app's current menu bar, Touch Bar, and tab previews to a newly-ready session.
  func sync(to link: SessionLink) async {
    guard let app = target ?? TargetApp.frontmost else { return }
    target = app
    let owner = TargetApp.dockApp(of: app) ?? app
    let menuBar = (try? await menuBar(of: owner))
      ?? MenuBar(pid: owner.processIdentifier, appName: owner.localizedName, titles: [])
    link.control(response: .menuBar(menuBar))
    let snapshot = await touchBar(of: app, withEveryPreview: true, capturePreview: false)
    lastSentTouchBar = (app.processIdentifier, snapshot.items)
    link.control(response: .touchBar(pid: app.processIdentifier, items: snapshot.items))
    snapshot.previews.forEach(link.blob(blob:))
  }

  /// Answers `TouchBarRequest.fetch` with the frontmost app's Touch Bar and every tab preview kept for it.
  func fetchTouchBar(for link: SessionLink) async {
    guard let app = target ?? TargetApp.frontmost else { return }
    let snapshot = await touchBar(of: app, withEveryPreview: true, capturePreview: true)
    lastSentTouchBar = (app.processIdentifier, snapshot.items)
    link.control(response: .touchBar(pid: app.processIdentifier, items: snapshot.items))
    snapshot.previews.forEach(link.blob(blob:))
  }

  /// Presses the Touch Bar item at `path`, replies fast (~35ms) for snappy toggle/popover feedback, then schedules a
  /// settle check (220ms) for animated transitions and tab previews.
  func pressTouchBarItem(at path: [Int], in processIdentifier: pid_t, for link: SessionLink) async {
    guard let touchBarReader, let app = NSRunningApplication(processIdentifier: processIdentifier) else { return }
    do throws(TouchBarReadError) {
      try await touchBarReader.press(path, in: processIdentifier)
    } catch {
      return link.control(response: .actionFailed(failure: Failure(error)))
    }
    try? await Task.sleep(for: .milliseconds(35))
    let snapshot = await touchBar(of: app, withEveryPreview: false, capturePreview: false)
    lastSentTouchBar = (app.processIdentifier, snapshot.items)
    link.control(response: .touchBar(pid: app.processIdentifier, items: snapshot.items))
    scheduleTouchBarSync(delay: .milliseconds(220), capturePreview: true)
  }

  /// Sets the normalized `0...1` value of a Touch Bar slider at `path`, then coalesces a state sync.
  func setTouchBarValue(_ value: Double, at path: [Int], in processIdentifier: pid_t, for link: SessionLink) async {
    guard let touchBarReader, NSRunningApplication(processIdentifier: processIdentifier) != nil else { return }
    do throws(TouchBarReadError) {
      try await touchBarReader.setValue(value, at: path, in: processIdentifier)
    } catch {
      return link.control(response: .actionFailed(failure: Failure(error)))
    }
    scheduleTouchBarSync(delay: .milliseconds(90), capturePreview: false)
  }

  /// Takes keyboard focus out of the text input it is in, as the phone puts its keyboard away.
  func leaveTextInput() async {
    await focusedText?.leave()
  }

  /// The text or value of `element` changed: follow the caret if typing in `focusedText`, otherwise sync Touch Bar state
  /// (e.g. a segment, checkbox, color well, or slider value changed in the app).
  func textChanged(in element: AXUIElement) {
    if let focusedText, CFEqual(focusedText.element, element) {
      followCaret()
    } else {
      scheduleTouchBarSync(delay: .milliseconds(90))
    }
  }

  /// Answers the client's menu bar requests. Presses reply only when they fail.
  func menuResponse(to request: MenuRequest) async -> ControlResponse? {
    switch request {
    case .fetch(source: .bar(let processIdentifier, let index)):
      let source = MenuSource.bar(pid: processIdentifier, index: index)
      do throws(MenuBarError) {
        let items = try await menuReader.items(ofMenu: index, in: processIdentifier)
        return .menu(source: source, items: items, failure: nil)
      } catch {
        return .menu(source: source, items: [], failure: Failure(error))
      }
    case .press(source: .bar(let processIdentifier, let index), let item):
      do throws(MenuBarError) {
        try await menuReader.press([index] + item, in: processIdentifier)
        scheduleTouchBarSync(delay: .milliseconds(120), capturePreview: true)
        return nil
      } catch {
        return .actionFailed(failure: Failure(error))
      }
    case .fetch(source: .dock), .press(source: .dock, _):
      return nil
    }
  }

  /// Follows the app that came forward: its menu bar and Touch Bar go to the phones once it has settled. Another app coming
  /// forward before that cancels this. A helper in front, as Steam Helper with Steam's windows, has no menu bar of its own:
  /// the Mac shows its Dock app's, and so does the phone.
  func followFrontmostApp() {
    guard let app = TargetApp.frontmost else { return }
    target = app
    appFollow?.cancel()
    appFollow = Task {
      try? await Task.sleep(for: .milliseconds(80))
      guard !Task.isCancelled else { return }
      touchBarSync?.cancel()
      let owner = TargetApp.dockApp(of: app) ?? app
      let menuBar = (try? await menuBar(of: owner))
        ?? MenuBar(pid: owner.processIdentifier, appName: owner.localizedName, titles: [])
      guard !Task.isCancelled else { return }
      sessions().forEach { $0.control(response: .menuBar(menuBar)) }
      let snapshot = await touchBar(of: app, withEveryPreview: true, capturePreview: false)
      guard !Task.isCancelled else { return }
      lastSentTouchBar = (app.processIdentifier, snapshot.items)
      sessions().forEach { $0.control(response: .touchBar(pid: app.processIdentifier, items: snapshot.items)) }
      snapshot.previews.forEach { preview in sessions().forEach { $0.blob(blob: preview) } }
      // Cold-launched or heavy apps finish populating their Touch Bar and window content shortly after activation.
      scheduleTouchBarSync(delay: .milliseconds(380), capturePreview: true)
    }
  }

  /// Debounces Touch Bar reads across focus, UI, and title notifications, broadcasting only when items or previews change.
  func scheduleTouchBarSync(delay: Duration = .milliseconds(80), capturePreview: Bool = false) {
    guard !stopped else { return }
    touchBarSync?.cancel()
    touchBarSync = Task {
      try? await Task.sleep(for: delay)
      guard !Task.isCancelled, let app = TargetApp.frontmost else { return }
      target = app
      let snapshot = await touchBar(of: app, withEveryPreview: false, capturePreview: capturePreview)
      guard !Task.isCancelled else { return }
      let changed = lastSentTouchBar?.pid != app.processIdentifier || lastSentTouchBar?.items != snapshot.items
      if changed {
        lastSentTouchBar = (app.processIdentifier, snapshot.items)
        sessions().forEach { $0.control(response: .touchBar(pid: app.processIdentifier, items: snapshot.items)) }
      }
      snapshot.previews.forEach { preview in sessions().forEach { $0.blob(blob: preview) } }
    }
  }

  private func touchBar(
    of app: NSRunningApplication, withEveryPreview: Bool, capturePreview: Bool
  ) async -> (items: [TouchBarItem], previews: [Blob]) {
    let items = await readTouchBar(of: app)
    let captured = capturePreview ? await touchBarReader?.selectedTabPreview(of: app.processIdentifier, in: items) : nil
    let titles = items.tabScrubberTitles
    if tabPreviews.count > 100 { tabPreviews = tabPreviews.filter { titles.contains($0.key) } }
    if let captured { tabPreviews[captured.title] = captured.jpeg }
    let previews = withEveryPreview
      ? titles.compactMap { title in tabPreviews[title].map { (title, $0) } }
      : [captured].compactMap { $0 }
    return (items, previews.map { Blob.touchBarPreview(title: $0.0, jpeg: $0.1) })
  }

  private func readTouchBar(of app: NSRunningApplication) async -> [TouchBarItem] {
    guard let touchBarReader else { return [] }
    do throws(TouchBarReadError) {
      return try await touchBarReader.items(of: app.processIdentifier)
    } catch {
      log.error("Touch Bar of \(app.localizedName ?? "?", privacy: .public) unreadable: \(String(describing: error), privacy: .public)")
      return []
    }
  }

  private func menuBar(of app: NSRunningApplication) async throws(MenuBarError) -> MenuBar {
    MenuBar(
      pid: app.processIdentifier,
      appName: app.localizedName,
      // The login window, in front while the Mac is locked, has no menu bar: it is not read, so no failure is reported.
      titles: try await app.bundleIdentifier == "com.apple.loginwindow"
        ? [] : menuReader.titles(of: app.processIdentifier)
    )
  }

  /// Sends the operating phone the text input focus is in once focus settles. A click that ended at `tapped` asks again
  /// for the keyboard of the input it landed in, which the phone may have put away.
  func followFocus(tapped: CGPoint? = nil) {
    // An app coming forward on a click reports focus just after it; the click still counts.
    pendingTap = tapped ?? pendingTap
    focusFollow?.cancel()
    focusFollow = Task {
      try? await Task.sleep(for: .milliseconds(150))
      guard !Task.isCancelled else { return }
      let element = await FocusedText.focusedElement()
      guard !Task.isCancelled else { return }
      let text = element.flatMap(FocusedText.init)
      let location = await text?.locate()
      guard !Task.isCancelled else { return }
      // Taken only here, with nothing awaited after it, so a superseded read leaves the click for the one replacing it.
      let tap = pendingTap
      pendingTap = nil
      // Where no app shows focus at all, a click on an I-beam is taken for one in an input its app draws itself, as
      // WeChat's.
      let input = element == nil && tap != nil ? FocusedText.underPointer() : location
      let clicked = tap.map { point in element == nil || input?.frame.contains(point) == true } ?? false
      let newFocus = text != focusedText || clicked
      focusedText = text
      tellInput(input.flatMap(state(of:)), newFocus: newFocus)
    }
  }

  /// A phone taking control has been told none of the input, so the input focus is sent to it.
  func handOverTextInput() {
    sentState = nil
    followFocus()
  }

  /// Sends the operating phone where the focused input's insertion point went once it settles after a keystroke or a click.
  private func followCaret() {
    caretFollow?.cancel()
    caretFollow = Task {
      try? await Task.sleep(for: .milliseconds(30))
      // Typing never ends focus here, or the keyboard would drop mid-word and stay down until the next click; the input
      // leaving the stage is for `followFocus` to tell.
      guard !Task.isCancelled, let location = await focusedText?.locate(), !Task.isCancelled,
        let state = state(of: location)
      else { return }
      tellInput(state, newFocus: false)
    }
  }

  /// Tells the operating phone the input focus is in, when that changed. `newFocus` is an input it has not been told of,
  /// or one clicked, which asks for its keyboard again; otherwise the same input has only moved, or nothing changed.
  private func tellInput(_ state: TextInputState?, newFocus: Bool) {
    guard let state else {
      guard sentState != nil else { return }
      sentState = nil
      tellController(.textInput(state: nil, focused: false))
      return
    }
    let isFocus = newFocus || sentState == nil
    guard isFocus || state != sentState else { return }
    sentState = state
    tellController(.textInput(state: state, focused: isFocus))
  }

  private func state(of location: FocusedText.Location) -> TextInputState? {
    guard let bounds = stageArea(), bounds.contains(CGPoint(x: location.frame.midX, y: location.frame.midY))
    else { return nil }
    let fraction = { (rect: CGRect) in
      CGRect(
        x: (rect.minX - bounds.minX) / bounds.width, y: (rect.minY - bounds.minY) / bounds.height,
        width: rect.width / bounds.width, height: rect.height / bounds.height
      )
    }
    return TextInputState(frame: fraction(location.frame), caret: location.caret.map(fraction))
  }
}

extension [TouchBarItem] {
  fileprivate var tabScrubberTitles: Set<String> {
    reduce(into: []) { titles, item in
      guard case .scrubber(_, let buttons) = item, buttons.allSatisfy({ $0.color == nil }) else { return }
      for title in buttons.compactMap(\.title) { titles.insert(title) }
    }
  }
}
