import AppKit
import OSLog
import PinnaceHostKit
import PinnaceProtocol

private let log = Logger.host("Push")

/// Keeps setup going across a quit for a permission: macOS gives Screen Recording only to a new process, so System
/// Settings offers Quit & Reopen once it is allowed, and the setup window comes back where it was. Before the app goes,
/// `beforeQuit` puts the Mac back as a session's end does. Also hosts the status bar `NSPopover` and registers for
/// silent CloudKit remote notifications so incoming ICE offers on the iCloud account wake `CloudKitSignalChannel`.
final class HostAppDelegate: NSObject, NSApplicationDelegate {
  static var beforeQuit: (() -> Task<Void, Never>?)?
  static let remoteControlKey = "remoteControlEnabled"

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
    statusBar = StatusBarController(model: model, permissions: permissions, updater: updater)
    updater.start()
    NSApplication.shared.registerForRemoteNotifications()
    // An update puts back a bundle without the flag, so an enabled app sets it again at each launch.
    if UserDefaults.standard.bool(forKey: Self.remoteControlKey) { hideFromApplications(true) }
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

  /// `pinnace-host://enable` and `pinnace-host://disable`, from another app's switch for remote control. Enabling opens
  /// the app at login and hides it from Applications; disabling undoes both and quits.
  func application(_ application: NSApplication, open urls: [URL]) {
    urls.compactMap { $0.host() }.forEach { command in
      switch command {
      case "enable": setRemoteControl(true)
      case "disable":
        setRemoteControl(false)
        HostAppDelegate.quit()
      default: break
      }
    }
  }

  func application(_ application: NSApplication, didFailToRegisterForRemoteNotificationsWithError error: any Error) {
    log.info("APNs registration unavailable: \(error.localizedDescription, privacy: .public)")
  }

  func application(_ application: NSApplication, didReceiveRemoteNotification userInfo: [String: Any]) {
    if CloudKitMailbox.isSignalNotification(userInfo) {
      CloudKitMailbox.postPush()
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

  private func setRemoteControl(_ on: Bool) {
    UserDefaults.standard.set(on, forKey: Self.remoteControlKey)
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
