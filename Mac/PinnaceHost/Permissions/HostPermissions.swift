import AppKit
import ApplicationServices
import CoreGraphics
import Observation
import PermissionFlow
import ScreenCaptureKit
import ServiceManagement

/// The privacy permissions the host needs, as they stand now, and the ways to ask for them. Nothing asks at launch:
/// the setup window asks for each when someone presses its button, as Ice does, and both it and the menu bar panel
/// check the three privacy permissions once a second only while visible. Login-item status (`SMAppService`) is read on
/// launch, when opening a panel that shows it, and when toggled—never in the 1 Hz loop, as `backgroundtaskmanagementd`
/// re-reads the app bundle from disk when unregistered.
@Observable
final class HostPermissions {
  enum Status {
    case granted
    case missing
    /// Allowed in System Settings, but macOS gives the permission to this process only once it starts again.
    case needsRelaunch
  }

  /// Moving the pointer, typing, reading menus and the Touch Bar, and placing windows on the phone's display.
  private(set) var accessibility = Status.missing
  /// Streaming the phone's display and capturing window previews.
  private(set) var screenRecording = Status.missing
  /// Tapping the Mac's sound for the phone. Its prompt shows on its own the first time a stream taps it.
  private(set) var audioCapture = Status.missing
  private(set) var launchesAtLogin = SMAppService.mainApp.status == .enabled
  /// Permissions already asked for once. macOS shows its prompt only the first time, so asking again opens System
  /// Settings instead.
  @ObservationIgnored private var asked: Set<String> = []
  /// Opens the permission's pane in System Settings with a panel beside it, from which Pinnace Host can be dragged into
  /// the list.
  @ObservationIgnored private let settingsGuide = PermissionFlow.makeController(
    configuration: .init(
      requiredAppURLs: [Bundle.main.bundleURL],
      localeIdentifier: Bundle.main.preferredLocalizations.first
    )
  )

  init() {
    refresh()
  }

  var allGranted: Bool { missingCount == 0 }

  var missingCount: Int { [accessibility, screenRecording, audioCapture].filter { $0 != .granted }.count }

  func refresh() {
    accessibility = AXIsProcessTrusted() ? .granted : .missing
    screenRecording = Self.screenRecordingStatus()
    audioCapture = Self.audioCaptureStatus()
  }

  func refreshLoginItem() {
    launchesAtLogin = SMAppService.mainApp.status == .enabled
  }

  /// Checks privacy permissions once a second until cancelled, for windows whose lifecycle tears down `.task` on close.
  func watch() async {
    while !Task.isCancelled {
      refresh()
      try? await Task.sleep(for: .seconds(1))
    }
  }

  func requestAccessibility() {
    guard asked.insert("accessibility").inserted else {
      return settingsGuide.authorize(pane: .accessibility, suggestedAppURLs: [Bundle.main.bundleURL])
    }
    // The string value of kAXTrustedCheckOptionPrompt; the imported global is not concurrency-safe.
    AXIsProcessTrustedWithOptions(["AXTrustedCheckOptionPrompt": true] as CFDictionary)
  }

  func requestScreenRecording() {
    guard asked.insert("screenRecording").inserted else {
      return settingsGuide.authorize(pane: .screenRecording, suggestedAppURLs: [Bundle.main.bundleURL])
    }
    // CGRequestScreenCaptureAccess shows nothing since macOS 15; asking ScreenCaptureKit for content does.
    SCShareableContent.getWithCompletionHandler { _, _ in }
  }

  /// No public call asks for or reads this permission; TCC's own, as AudioCap uses them, do. Without them, System
  /// Settings is opened at the pane that lists it, under System Audio Recording Only.
  func requestAudioCapture() {
    guard asked.insert("audioCapture").inserted, let request = Self.tccRequest else {
      return settingsGuide.authorize(pane: .screenRecording, suggestedAppURLs: [Bundle.main.bundleURL])
    }
    request(Self.audioCaptureService, nil) { _ in }
  }

  func setLaunchesAtLogin(_ on: Bool) {
    try? on ? SMAppService.mainApp.register() : SMAppService.mainApp.unregister()
    refreshLoginItem()
  }

  /// Quits and opens the app again, for a permission macOS gives only to a new process.
  func relaunch() {
    Self.reopenAfterQuit()
    HostAppDelegate.quit()
  }

  /// Opens the app again once this process finishes quitting, however long that takes: a second instance meanwhile
  /// couldn't take the relay port.
  static func reopenAfterQuit() {
    let process = Process()
    process.executableURL = URL(filePath: "/bin/sh")
    process.arguments = [
      "-c", "while kill -0 \"$1\" 2>/dev/null; do sleep 0.1; done; /usr/bin/open -n \"$2\"",
      "sh", String(ProcessInfo.processInfo.processIdentifier), Bundle.main.bundlePath,
    ]
    try? process.run()
  }

  private typealias TCCPreflight = @convention(c) (CFString, CFDictionary?) -> Int
  private typealias TCCRequest = @convention(c) (CFString, CFDictionary?, @escaping @convention(block) (Bool) -> Void) -> Void
  private static let audioCaptureService = "kTCCServiceAudioCapture" as CFString
  private static let tccPreflight = tcc("TCCAccessPreflight", as: TCCPreflight.self)
  private static let tccRequest = tcc("TCCAccessRequest", as: TCCRequest.self)

  /// 0 is granted, 1 denied, 2 not asked yet.
  private static func audioCaptureStatus() -> Status {
    tccPreflight?(audioCaptureService, nil) == 0 ? .granted : .missing
  }

  /// A function of the private TCC framework, loaded by name so a macOS without it leaves the audio row to System
  /// Settings instead of failing to launch.
  private static func tcc<Function>(_ name: String, as type: Function.Type) -> Function? {
    dlopen("/System/Library/PrivateFrameworks/TCC.framework/Versions/A/TCC", RTLD_NOW)
      .flatMap { dlsym($0, name) }
      .map { unsafeBitCast($0, to: type) }
  }

  /// CGPreflightScreenCaptureAccess keeps answering what it did at launch, so a permission given since shows only in
  /// the window list: macOS leaves other apps' window titles out of it for a process without the permission.
  private static func screenRecordingStatus() -> Status {
    if CGPreflightScreenCaptureAccess() { return .granted }
    let windows = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID)
      as? [[String: Any]] ?? []
    let ownPID = ProcessInfo.processInfo.processIdentifier
    let seesTitles = windows.contains { window in
      // The Window Server's and the Dock's own windows keep their titles either way.
      guard let pid = window[kCGWindowOwnerPID as String] as? pid_t, pid != ownPID,
            window[kCGWindowOwnerName as String] as? String != "Window Server",
            NSRunningApplication(processIdentifier: pid)?.bundleIdentifier != "com.apple.dock"
      else { return false }
      return window[kCGWindowName as String] != nil
    }
    return seesTitles ? .needsRelaunch : .missing
  }
}
