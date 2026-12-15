import PinnaceCore

// The launcher's contents are the Rust core's (`LauncherContents`); lists show them by these.

extension LauncherWindow: @retroactive Identifiable {}

extension DockApp: @retroactive Identifiable {
  public var id: String { path }
}

extension LauncherApp: @retroactive Identifiable {
  public var id: String { path }
}
