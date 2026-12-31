import AppKit
import PinnaceHostKit
import SwiftUI

/// Runs the app, unless the executable was run to build the Touch Bar symbol index, which ends before any UI.
///
/// The newest launch wins, so opening another copy (an update, a debug build) just works: it asks every running instance
/// to quit as Quit does, killing one that is stuck, and waits for them to be gone, so two never share port 5988,
/// displays, or Keychain state. Until then it holds nothing, and one still waiting dies at once when an even newer one
/// asks it to quit.
@main
enum Main {
  static func main() {
    if CommandLine.arguments.contains(TouchBarSymbols.indexArgument) { return TouchBarSymbols.writeIndex() }
    let others = NSRunningApplication.runningApplications(withBundleIdentifier: Bundle.main.bundleIdentifier ?? "")
      .map(\.processIdentifier).filter { $0 != getpid() }
    others.forEach { kill($0, SIGTERM) }
    // Quitting locks the Mac and uncovers it in a blink, then puts a session's windows back, seen taking 8 s; one still
    // running after 15 s is stuck, and killing it costs at most those windows.
    let deadline = ContinuousClock.now + .seconds(15)
    while others.contains(where: { kill($0, 0) == 0 }) {
      if ContinuousClock.now > deadline { others.forEach { kill($0, SIGKILL) } }
      usleep(100_000)
    }

    signal(SIGTERM, SIG_IGN)
    let quit = DispatchSource.makeSignalSource(signal: SIGTERM, queue: .main)
    // From the run loop: called straight from a dispatch block, `terminate` never finishes, as the Task
    // `applicationShouldTerminate` replies from never runs.
    quit.setEventHandler {
      HostAppDelegate.quit()
    }
    quit.resume()
    withExtendedLifetime(quit) { PinnaceHostApp.main() }
  }
}

struct PinnaceHostApp: App {
  @NSApplicationDelegateAdaptor(HostAppDelegate.self) private var delegate
  @AppStorage(SetupView.finishedKey) private var setupFinished = false
  @AppStorage(SetupView.resumesKey) private var setupResumes = false

  var body: some Scene {
    // Status bar popover is managed by StatusBarController (NSPopover); this setup window comes up only until setup
    // finishes once, or when the app quit with it open.
    Window(Text(.Setup.windowTitle), id: SetupView.windowID) {
      SetupView(model: delegate.model, permissions: delegate.permissions, updater: delegate.updater)
    }
    .windowResizability(.contentSize)
    .windowStyle(.hiddenTitleBar)
    .restorationBehavior(.disabled)
    .defaultLaunchBehavior(needsSetup ? .presented : .suppressed)
    // SwiftUI opens a window for each `pinnace-host://` URL, which only the first launch wants.
    .handlesExternalEvents(matching: needsSetup ? ["*"] : [])
  }

  private var needsSetup: Bool { !setupFinished || setupResumes }
}
