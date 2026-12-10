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
  }

  func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
    false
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
}
