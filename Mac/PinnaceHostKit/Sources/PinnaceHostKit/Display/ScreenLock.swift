import CoreGraphics
import Foundation
import IOKit.pwr_mgt

/// The Mac's lock screen: whether it is up, locking and unlocking it. macOS has no interface to unlock it, so the password
/// is typed into it as someone at the Mac would, the way BLEUnlock does.
public enum ScreenLock {
  /// Posted on the distributed center as the screen locks.
  public static let didLock = Notification.Name("com.apple.screenIsLocked")
  /// Posted on the distributed center as the screen unlocks.
  public static let didUnlock = Notification.Name("com.apple.screenIsUnlocked")

  public static var isLocked: Bool {
    (CGSessionCopyCurrentDictionary() as? [String: Any])?["CGSSessionScreenIsLocked"] as? Bool ?? false
  }

  /// Brings the lock screen up at once, as Lock Screen in the Apple menu does. Nor is there an interface for this:
  /// `SACLockScreenImmediate` in the private login.framework is what that menu item calls.
  public static func lock() {
    guard let login = dlopen("/System/Library/PrivateFrameworks/login.framework/Versions/A/login", RTLD_NOW),
      let symbol = dlsym(login, "SACLockScreenImmediate")
    else { return }
    _ = unsafeBitCast(symbol, to: (@convention(c) () -> Int32).self)()
  }

  /// Wakes the display and types `password` into the lock screen with Return; returns whether the screen was unlocked
  /// already, so nothing was typed. The lock screen takes its time to check the password and fade out, more on a busy
  /// or just woken Mac, and `didUnlock` says when it has. Typing needs the Accessibility permission.
  public static func unlock(typing password: String) async -> Bool {
    guard isLocked else { return true }
    var activity: IOPMAssertionID = 0
    IOPMAssertionDeclareUserActivity("Pinnace" as CFString, kIOPMUserActiveLocal, &activity)
    let source = CGEventSource(stateID: .hidSystemState)
    // Shift ends the screen saver and brings up the password field without typing anything into it.
    [CGEventFlags.maskShift, []].forEach { flags in
      let event = CGEvent(keyboardEventSource: source, virtualKey: 0x38, keyDown: !flags.isEmpty)
      event?.type = .flagsChanged
      event?.flags = flags
      event?.post(tap: .cghidEventTap)
    }
    try? await Task.sleep(for: .milliseconds(500))
    // Touch ID or a Watch may have unlocked it meanwhile, and then the password would go into the app in front.
    guard isLocked else { return true }
    PasswordTyping.submit(password)
    return false
  }
}
