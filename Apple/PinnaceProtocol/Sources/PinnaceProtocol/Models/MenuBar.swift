import PinnaceCore

extension MenuItem {
  /// A separator line: an item with no title, never enabled, and no submenu.
  public var isSeparator: Bool {
    title.isEmpty && !isEnabled && submenu == nil
  }
}
