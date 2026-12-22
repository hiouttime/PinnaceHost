import AppKit
import IOKit.pwr_mgt
import PinnaceCore
import PinnaceHostKit

/// The Mac's own side while phones use it: its displays covered and kept awake, its Dock held, and a plain keyboard
/// layout where the phone types.
@MainActor
final class MacDesk {
  private let privacyScreen = PrivacyScreen()
  private let launcher = AppLauncher()
  /// Keeps the Mac's displays awake while any phone is connected, a sleeping Mac drawing nothing to capture, and until
  /// the spare display is gone, since WindowServer puts off taking a display away while they sleep: one let go then
  /// would stay until someone woke the Mac. The privacy screen keeps them black meanwhile.
  private var displayAwake: IOPMAssertionID = 0
  /// Keeps the Mac off its input methods where the phone types, as it types with its own: everywhere while any phone is
  /// connected, or on an extended display only while the focused window is on it; see `followKeyboardFocus`.
  private var keyboardLayout: KeyboardLayoutHold?
  /// Reading where the focused window is, for `keyboardLayout`.
  private var keyboardFocus: Task<Void, Never>?
  private var dock: DockHold?

  /// Wakes the displays, as someone at the Mac would, and keeps them awake until `letSleep`.
  func wake() {
    var activity: IOPMAssertionID = 0
    IOPMAssertionDeclareUserActivity("Pinnace" as CFString, kIOPMUserActiveLocal, &activity)
    guard displayAwake == 0 else { return }
    IOPMAssertionCreateWithName(
      kIOPMAssertionTypePreventUserIdleDisplaySleep as CFString, IOPMAssertionLevel(kIOPMAssertionLevelOn),
      "Pinnace" as CFString, &displayAwake
    )
  }

  func letSleep() {
    IOPMAssertionRelease(displayAwake)
    displayAwake = 0
  }

  /// Covers the Mac's own displays but `kept`, the pointer clear over them, and holds its Dock and a plain keyboard
  /// layout, while `inUse`, unless `stage` is an extended display. `waiting`: no phone is connected, and the Mac holds
  /// the stage for one that dropped.
  func apply(inUse: Bool, stage: VirtualDisplay?, keeping kept: Set<CGDirectDisplayID>, waiting: Bool) {
    keyboardFocus?.cancel()
    guard inUse else {
      privacyScreen.uncover()
      holdKeyboardLayout(false)
      dock?.release()
      dock = nil
      return
    }
    // An extended display leaves the Mac's own in view, and its Dock as the user keeps it, as a second screen does.
    guard stage?.mode != .extended else {
      dock?.release()
      dock = nil
      followKeyboardFocus(on: stage)
      return privacyScreen.uncover()
    }
    holdKeyboardLayout(true)
    if dock == nil { dock = DockHold() }
    privacyScreen.cover(keeping: kept, waiting: waiting)
  }

  /// On an extended display the Mac's own keyboard types on the Mac's own displays, so the plain layout is held only
  /// while the focused window is on the stage, where the phone types.
  func followKeyboardFocus(on stage: VirtualDisplay?) {
    keyboardFocus?.cancel()
    guard let stage, stage.mode == .extended else { return }
    guard let app = TargetApp.frontmost else { return holdKeyboardLayout(false) }
    keyboardFocus = Task {
      let window = await launcher.focusedWindow(of: app.processIdentifier)
      guard !Task.isCancelled else { return }
      let frame = window.flatMap { WindowServer.frame(of: $0.id) }
      holdKeyboardLayout(frame.map { CGDisplayBounds(stage.id).contains(CGPoint(x: $0.midX, y: $0.midY)) } == true)
    }
  }

  /// Holds a plain keyboard layout, or gives the Mac back the input source it had.
  private func holdKeyboardLayout(_ on: Bool) {
    guard on != (keyboardLayout != nil) else { return }
    keyboardLayout?.release()
    keyboardLayout = on ? KeyboardLayoutHold() : nil
  }
}
