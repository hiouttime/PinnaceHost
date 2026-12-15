import AppKit
import ApplicationServices
import PinnaceProtocol

/// Reads and chooses the items of an app's Dock menu, the one a right-click on its Dock tile opens.
///
/// The Dock builds that menu only as it opens, so it is opened on the Mac, read and closed again, which takes about half
/// a second while it shows there. Choosing an item opens it again and presses the item. Calls are synchronous IPC to
/// the Dock, so they run off the caller's actor.
public struct DockMenuReader: Sendable {
  public init() {}

  /// The menu of the Dock tile of the app at `path`, with submenus.
  @concurrent
  public func items(ofAppAt path: String) async throws(MenuBarError) -> [MenuItem] {
    let menu = try await open(path)
    defer { AXUIElementPerformAction(menu, kAXCancelAction as CFString) }
    return menuItems(shownItems(of: menu), depth: 1)
  }

  /// Chooses the item at `itemPath`, its index in the menu `items(ofAppAt:)` read, then in each submenu on the way down.
  @concurrent
  public func press(_ itemPath: [Int], ofAppAt path: String) async throws(MenuBarError) {
    let menu = try await open(path)
    let top = shownItems(of: menu)
    let item = itemPath.first.flatMap { top.indices.contains($0) ? top[$0] : nil }.flatMap { first in
      itemPath.dropFirst().reduce(Optional(first)) { element, index in
        guard let children = element?.menuChildren, children.indices.contains(index) else { return nil }
        return children[index]
      }
    }
    let error = item.map { AXUIElementPerformAction($0, kAXPressAction as CFString) }
    guard error == .success else {
      AXUIElementPerformAction(menu, kAXCancelAction as CFString)
      throw error.map(MenuBarError.init) ?? .itemNotFound
    }
  }

  /// Opens the menu of the Dock tile of the app at `path`, and returns it once the Dock has built it, within 1 s.
  private func open(_ path: String) async throws(MenuBarError) -> AXUIElement {
    guard let process = NSRunningApplication.runningApplications(withBundleIdentifier: "com.apple.dock").first
    else { throw .notInDock }
    let dock = AXUIElementCreateApplication(process.processIdentifier)
    let list = (dock.value(kAXChildrenAttribute) as? [AXUIElement] ?? [])
      .first { $0.value(kAXRoleAttribute) as? String == kAXListRole }
    guard let tile = (list?.value(kAXChildrenAttribute) as? [AXUIElement] ?? []).first(where: {
      $0.value(kAXSubroleAttribute) as? String == "AXApplicationDockItem" && ($0.value(kAXURLAttribute) as? URL)?.path == path
    }) else { throw .notInDock }
    let error = AXUIElementPerformAction(tile, "AXShowMenu" as CFString)
    guard error == .success else { throw MenuBarError(error) }
    // The menu is there about 0.3 s on.
    for _ in 0..<100 {
      if let menu = tile.element("AXShownMenuUIElement") { return menu }
      try? await Task.sleep(for: .milliseconds(10))
    }
    throw .itemNotFound
  }

  /// The items `menu` shows: Accessibility also lists the ones holding Option swaps in, such as Force Quit for Quit, in
  /// their place, so an item where the one before it is is left out, as the menu a right-click opens shows only the
  /// first.
  private func shownItems(of menu: AXUIElement) -> [AXUIElement] {
    let items = menu.value(kAXChildrenAttribute) as? [AXUIElement] ?? []
    let frames = items.map(\.frame)
    return items.indices.filter { index in
      index == 0 || frames[index] == nil || frames[index] != frames[index - 1]
    }.map { items[$0] }
  }
}
