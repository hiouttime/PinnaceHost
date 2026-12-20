import AppKit
import ApplicationServices

/// The ChatGPT app's side of passing a Codex thread between it and Pinnace. The app's own app-server writes a thread the
/// app showed, keeps it for hours, and lets go of it only when it is archived. The app offers no handoff to ask for, so
/// this works its UI: deep links where it has them, its own shortcut and Accessibility where it doesn't.
enum CodexDesktop {
  static let bundleID = "com.openai.codex"

  static var isRunning: Bool { !NSRunningApplication.runningApplications(withBundleIdentifier: bundleID).isEmpty }

  /// Settings' Archived chats item, in the languages it was seen in; the page has no deep link of its own.
  private static let archivedChatsTitles: Set = ["Archived chats", "已归档的聊天"] // l10n: not interface text

  /// Has the app archive the thread, which unloads it and frees its writer lock about a second later. The app archives
  /// the thread its window shows on its hidden Archive chat shortcut, ⌘⇧A, so this opens the thread first and checks the
  /// window shows it: the shortcut would otherwise archive whichever thread was open.
  static func release(_ id: String, title: String) async throws {
    let app = try runningApp()
    let root = AXUIElementCreateApplication(app.processIdentifier)
    try await open("codex://threads/\(id)")
    try await poll("The ChatGPT app didn't open the thread") {
      root.element(kAXMainWindowAttribute).flatMap { shows(Node($0).title, title) ? true : nil }
    }
    for isDown in [true, false] {
      // 0 is the A key, kVK_ANSI_A.
      let event = CGEvent(keyboardEventSource: nil, virtualKey: 0, keyDown: isDown)
      event?.flags = [.maskCommand, .maskShift]
      event?.postToPid(app.processIdentifier)
    }
  }

  /// Has the app unarchive the thread, then open it, which resumes it and takes its writer lock back. The app keeps
  /// which threads it archived in memory, and only its own unarchive clears that: unarchived anywhere else, the thread
  /// stays hidden from it until it restarts. So this goes through Settings → Archived chats → the thread's Unarchive.
  static func takeBack(_ id: String, title: String) async throws {
    let root = AXUIElementCreateApplication(try runningApp().processIdentifier)
    try await open("codex://settings")
    let archivedChats = try await poll("The ChatGPT app's settings didn't open") {
      Node(root).search { node, _ in
        node.role == kAXButtonRole && archivedChatsTitles.contains(node.title) ? node.element : nil
      }
    }
    AXUIElementPerformAction(archivedChats, kAXPressAction as CFString)
    // A row is the thread's title and when it was archived, then Unarchive and Delete, and a project's rows can share
    // one group: the thread's Unarchive is the first button after its title.
    let unarchive = {
      Node(root).search { _, children in
        children.firstIndex { $0.role == kAXStaticTextRole && shows($0.value, title) }
          .flatMap { index in children[index...].first { $0.role == kAXButtonRole }?.element }
      }
    }
    AXUIElementPerformAction(
      try await poll("The ChatGPT app doesn't list the thread as archived", unarchive), kAXPressAction as CFString
    )
    // Opened before the app has unarchived it, the thread would fall back to the home page.
    try await poll("The ChatGPT app didn't unarchive the thread") { unarchive() == nil ? true : nil }
    try await open("codex://threads/\(id)")
  }

  /// Opens a link in the app without bringing it to the front.
  static func open(_ link: String) async throws {
    guard let url = URL(string: link) else { return }
    let configuration = NSWorkspace.OpenConfiguration()
    configuration.activates = false
    _ = try await NSWorkspace.shared.open(url, configuration: configuration)
  }

  /// Whether a title the app shows is the thread's. The app collapses whitespace and may cut a long title short.
  static func shows(_ shown: String, _ title: String) -> Bool {
    let shown = collapsed(shown.hasSuffix("…") ? String(shown.dropLast()) : shown)
    return !shown.isEmpty && collapsed(title).hasPrefix(shown)
  }

  private static func collapsed(_ text: String) -> String {
    text.split(whereSeparator: \.isWhitespace).joined(separator: " ")
  }

  private static func runningApp() throws -> NSRunningApplication {
    guard AXIsProcessTrusted() else { throw AgentError.accessibilityRequired }
    guard let app = NSRunningApplication.runningApplications(withBundleIdentifier: bundleID).first else {
      throw AgentError.actionFailed("The ChatGPT app isn't running")
    }
    return app
  }

  /// What `find` returns, asked every 100 ms for up to 5 s, as the app changes its UI asynchronously.
  private static func poll<Found>(_ failure: String, _ find: () -> Found?) async throws -> Found {
    for _ in 0..<50 {
      if let found = find() { return found }
      try await Task.sleep(for: .milliseconds(100))
    }
    throw AgentError.actionFailed(failure)
  }
}

/// An element with the attributes the search reads, fetched in one round trip.
private struct Node {
  let element: AXUIElement
  let role: String
  let title: String
  let value: String
  let children: [AXUIElement]

  init(_ element: AXUIElement) {
    let values = element.values([kAXRoleAttribute, kAXTitleAttribute, kAXValueAttribute, kAXChildrenAttribute])
    self.element = element
    role = values[kAXRoleAttribute] as? String ?? ""
    title = values[kAXTitleAttribute] as? String ?? ""
    value = values[kAXValueAttribute] as? String ?? ""
    children = values[kAXChildrenAttribute] as? [AXUIElement] ?? []
  }

  /// What `pick` finds first, depth first, given each node and its children.
  func search<Found>(depth: Int = 0, _ pick: (Node, [Node]) -> Found?) -> Found? {
    // The app's web content nests about 30 deep; the bound keeps a cyclic or runaway tree from hanging the search.
    guard depth < 80 else { return nil }
    let nodes = children.map(Node.init)
    if let found = pick(self, nodes) { return found }
    for node in nodes {
      if let found = node.search(depth: depth + 1, pick) { return found }
    }
    return nil
  }
}
