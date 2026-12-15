import ApplicationServices
import PinnaceProtocol

/// Reads and drives an app's menu bar through the Accessibility API, without opening any menu on the Mac.
///
/// The tree is AXMenuBar → AXMenuBarItem → AXMenu → AXMenuItem, and an item with a submenu holds another AXMenu.
/// Every call is synchronous IPC to the target app that stalls while that app is busy, so calls run off the
/// caller's actor.
public struct MenuBarReader: Sendable {
  public init() {}

  /// Top-level menu titles, starting with "Apple".
  @concurrent
  public func titles(of processIdentifier: pid_t) async throws(MenuBarError) -> [String] {
    try menuBarItems(of: processIdentifier).map { $0.values([kAXTitleAttribute])[kAXTitleAttribute] as? String ?? "" }
  }

  /// The items of top-level menu `index`, with submenus.
  @concurrent
  public func items(ofMenu index: Int, in processIdentifier: pid_t) async throws(MenuBarError) -> [MenuItem] {
    let barItems = try menuBarItems(of: processIdentifier)
    guard barItems.indices.contains(index) else { throw .itemNotFound }
    return menuItems(barItems[index].menuChildren ?? [], depth: 1)
  }

  /// Chooses the item at `path`: the top-level menu's index, then the item's index in each menu on the way down.
  @concurrent
  public func press(_ path: [Int], in processIdentifier: pid_t) async throws(MenuBarError) {
    guard let first = path.first else { throw .itemNotFound }
    let barItems = try menuBarItems(of: processIdentifier)
    guard barItems.indices.contains(first) else { throw .itemNotFound }
    let item = path.dropFirst().reduce(Optional(barItems[first])) { element, index in
      guard let children = element?.menuChildren, children.indices.contains(index) else { return nil }
      return children[index]
    }
    guard let item, path.count > 1 else { throw .itemNotFound }
    let error = AXUIElementPerformAction(item, kAXPressAction as CFString)
    guard error == .success else { throw MenuBarError(error) }
  }

  private func menuBarItems(of processIdentifier: pid_t) throws(MenuBarError) -> [AXUIElement] {
    guard let app = AXUIElement.guestApplication(processIdentifier) else { throw .noMenuBar }
    var raw: CFTypeRef?
    let error = AXUIElementCopyAttributeValue(app, kAXMenuBarAttribute as CFString, &raw)
    guard error == .success else { throw MenuBarError(error) }
    guard let raw, CFGetTypeID(raw) == AXUIElementGetTypeID() else { throw .noMenuBar }
    let menuBar = raw as! AXUIElement
    return menuBar.values([kAXChildrenAttribute])[kAXChildrenAttribute] as? [AXUIElement] ?? []
  }
}

public enum MenuBarError: Error, CustomStringConvertible {
  case notTrusted
  case noMenuBar
  case itemNotFound
  /// The app has no tile in the Dock, for its Dock menu.
  case notInDock
  case accessibility(AXError)

  init(_ error: AXError) {
    switch error {
    case .apiDisabled: self = .notTrusted
    case .noValue, .attributeUnsupported: self = .noMenuBar
    default: self = .accessibility(error)
    }
  }

  public var description: String {
    switch self {
    case .notTrusted: "Not trusted for Accessibility"
    case .noMenuBar: "The app has no menu bar"
    case .itemNotFound: "The menu item isn't there any more"
    case .notInDock: "The app isn't in the Dock"
    case .accessibility(let error): "AXError \(error.rawValue)"
    }
  }

  /// The case a client words for the person.
  public var failure: Failure {
    switch self {
    case .notTrusted: .accessibility
    case .noMenuBar: .noMenuBar
    case .itemNotFound: .changed
    case .notInDock: .notInDock
    case .accessibility(.cannotComplete): .notResponding
    case .accessibility(let error): .other(detail: "AXError \(error.rawValue)")
    }
  }
}

/// Submenus deeper than this are sent empty; font and Services menus can otherwise run to thousands of items.
private let maxDepth = 5

extension AXUIElement {
  /// The items of the AXMenu this menu bar item or menu item opens; nil when it opens none.
  var menuChildren: [AXUIElement]? {
    let children = values([kAXChildrenAttribute])[kAXChildrenAttribute] as? [AXUIElement] ?? []
    let menu = children.first { $0.values([kAXRoleAttribute])[kAXRoleAttribute] as? String == kAXMenuRole }
    return menu.map { $0.values([kAXChildrenAttribute])[kAXChildrenAttribute] as? [AXUIElement] ?? [] }
  }
}

/// `elements`, the items of one menu, with their submenus.
func menuItems(_ elements: [AXUIElement], depth: Int) -> [MenuItem] {
  elements.map { element in
    // One round trip per item instead of one per attribute.
    let values = element.values([
      kAXTitleAttribute, kAXEnabledAttribute, kAXMenuItemMarkCharAttribute, kAXMenuItemCmdCharAttribute,
      kAXMenuItemCmdGlyphAttribute, kAXMenuItemCmdModifiersAttribute, kAXChildrenAttribute,
    ])
    let hasSubmenu = !(values[kAXChildrenAttribute] as? [AXUIElement] ?? []).isEmpty
    return MenuItem(
      title: values[kAXTitleAttribute] as? String ?? "",
      isEnabled: values[kAXEnabledAttribute] as? Bool ?? false,
      mark: (values[kAXMenuItemMarkCharAttribute] as? String).flatMap { $0.isEmpty ? nil : $0 },
      shortcut: shortcut(
        character: values[kAXMenuItemCmdCharAttribute] as? String,
        glyph: values[kAXMenuItemCmdGlyphAttribute] as? Int,
        modifiers: values[kAXMenuItemCmdModifiersAttribute] as? Int ?? 0
      ),
      submenu: hasSubmenu ? (depth < maxDepth ? menuItems(element.menuChildren ?? [], depth: depth + 1) : []) : nil
    )
  }
}

/// Formats a key equivalent the way macOS menus show it, for example "⌥⌘N".
private func shortcut(character: String?, glyph: Int?, modifiers: Int) -> String? {
  // Special keys report a Carbon menu glyph (Menus.h); their character is an unprintable function-key code.
  let key = glyph.flatMap { menuGlyphs[$0] } ?? character.flatMap { character in
    guard let scalar = character.unicodeScalars.first, scalar.value >= 0x20, !(0xF700...0xF8FF).contains(scalar.value)
    else { return nil }
    return character == " " ? "␣" : character.uppercased()
  }
  guard let key else { return nil }
  // kMenuShiftModifier 1, kMenuOptionModifier 2, kMenuControlModifier 4, kMenuNoCommandModifier 8; Fn (shown as the
  // globe key) is 0x10, which Menus.h doesn't name but AX reports, as on Window → 填充 (fn ⌃F).
  return (modifiers & 0x10 != 0 ? "🌐" : "") + (modifiers & 4 != 0 ? "⌃" : "") + (modifiers & 2 != 0 ? "⌥" : "")
    + (modifiers & 1 != 0 ? "⇧" : "") + (modifiers & 8 == 0 ? "⌘" : "") + key
}

private let menuGlyphs: [Int: String] = [
  0x02: "⇥", 0x03: "⇤", 0x04: "⌤", 0x09: "␣", 0x0A: "⌦", 0x0B: "↩", 0x0D: "↩", 0x17: "⌫", 0x1B: "⎋", 0x1C: "⌧",
  0x62: "⇞", 0x63: "⇪", 0x64: "←", 0x65: "→", 0x66: "↖", 0x68: "↑", 0x69: "↘", 0x6A: "↓", 0x6B: "⇟", 0x8C: "⏏",
  0x6F: "F1", 0x70: "F2", 0x71: "F3", 0x72: "F4", 0x73: "F5", 0x74: "F6", 0x75: "F7", 0x76: "F8", 0x77: "F9",
  0x78: "F10", 0x79: "F11", 0x7A: "F12", 0x87: "F13", 0x88: "F14", 0x89: "F15", 0x90: "F16", 0x91: "F17",
  0x92: "F18", 0x93: "F19",
]
