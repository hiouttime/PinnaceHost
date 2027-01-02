import AppKit
import PinnaceHostKit

/// Keeps setup going across a quit for a permission: macOS gives Screen Recording only to a new process, so System
/// Settings offers Quit & Reopen once it is allowed, and the setup window comes back where it was. Before the app goes,
/// `beforeQuit` puts the Mac back as a session's end does. Also hosts the status bar `NSPopover`.
final class HostAppDelegate: NSObject, NSApplicationDelegate {
  static var beforeQuit: (() -> Task<Void, Never>?)?
  static let remoteControlKey = "remoteControlEnabled"
  static let hidesIconKey = "hidesMenuBarIcon"
  private static let lastVersionKey = "lastVersion"

  /// Schedules `terminate:` on the run loop so a caller inside a `@MainActor` `Task` or dispatch block doesn't wedge
  /// the main queue while `applicationShouldTerminate` waits for `beforeQuit`.
  static func quit() {
    NSApp.perform(#selector(NSApplication.terminate), with: nil, afterDelay: 0, inModes: [.common])
  }

  let updater: HostUpdater
  let model: HostModel
  let permissions = HostPermissions()
  private var statusBar: StatusBarController?

  override init() {
    let updater = HostUpdater()
    self.updater = updater
    self.model = HostModel(updater: updater)
    super.init()
  }

  func applicationDidFinishLaunching(_ notification: Notification) {
    statusBar = StatusBarController(
      model: model, permissions: permissions, updater: updater,
      hidesItem: UserDefaults.standard.bool(forKey: Self.hidesIconKey)
    )
    updater.start()
    // An update puts back a bundle without the flag, so an enabled app sets it again at each launch.
    if UserDefaults.standard.bool(forKey: Self.remoteControlKey) { hideFromApplications(true) }
    showPanelAfterUpdate()
  }

  func applicationWillTerminate(_ notification: Notification) {
    // Sessions aren't all stopped before the process exits, so their `leave` may not run: the input is given back here.
    MicrophoneFeed.shared.restoreInput()
  }

  func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
    false
  }

  /// Reopening the app shows its panel, as from Spotlight once it is hidden: a hidden app has no window to show.
  func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
    if !flag { statusBar?.showPanel() }
    return true
  }

  /// `pinnace-host://enable`, `disable` and `open`, from another app's settings for remote control. Enabling opens the
  /// app at login and hides it from Applications, and with `?icon=hidden` from the menu bar too; disabling undoes all of
  /// it and quits. `open` shows the panel, the way to it while the icon is hidden.
  func application(_ application: NSApplication, open urls: [URL]) {
    urls.forEach { url in
      switch url.host() {
      case "enable": setRemoteControl(true, hidesIcon: url.query() == "icon=hidden")
      case "disable":
        setRemoteControl(false, hidesIcon: false)
        HostAppDelegate.quit()
      case "open": statusBar?.showPanel()
      default: break
      }
    }
  }

  func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
    if NSApp.windows.contains(where: { SetupView.isSetupWindow($0) && $0.isVisible }) {
      UserDefaults.standard.set(true, forKey: SetupView.resumesKey)
      // System Settings opens the app again only after a quit it asked for; this also covers it not doing so.
      let asker = NSAppleEventManager.shared().currentAppleEvent?.attributeDescriptor(forKeyword: keySenderPIDAttr)
      if let pid = asker?.int32Value,
         NSRunningApplication(processIdentifier: pid)?.bundleIdentifier == "com.apple.systempreferences" {
        HostPermissions.reopenAfterQuit()
      }
    }
    guard let cleanup = Self.beforeQuit?() else { return .terminateNow }
    Task {
      await cleanup.value
      sender.reply(toApplicationShouldTerminate: true)
    }
    return .terminateLater
  }

  /// Opens the panel at the first launch of another version, for the person to see that the app is back, whether the
  /// updater or they put it there.
  private func showPanelAfterUpdate() {
    let last = UserDefaults.standard.string(forKey: Self.lastVersionKey)
    UserDefaults.standard.set(HostUpdater.currentVersion, forKey: Self.lastVersionKey)
    if let last, last != HostUpdater.currentVersion { statusBar?.showPanel() }
  }

  private func setRemoteControl(_ on: Bool, hidesIcon: Bool) {
    UserDefaults.standard.set(on, forKey: Self.remoteControlKey)
    UserDefaults.standard.set(hidesIcon, forKey: Self.hidesIconKey)
    statusBar?.hidesItem = hidesIcon
    permissions.setLaunchesAtLogin(on)
    hideFromApplications(on)
  }

  /// Sets Finder's hidden flag on the app itself. Its path stays as it is, since the updater, the camera extension's
  /// activation and the login item all depend on it. Spotlight still lists the app.
  private func hideFromApplications(_ hidden: Bool) {
    var url = Bundle.main.bundleURL
    var values = URLResourceValues()
    values.isHidden = hidden
    try? url.setResourceValues(values)
  }
}
