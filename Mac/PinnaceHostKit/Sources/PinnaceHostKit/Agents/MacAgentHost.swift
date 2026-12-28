import AppKit
import Foundation
import IOKit.pwr_mgt
import PinnaceCore

/// What the core's coding agents need of this Mac: handing threads to and from the desktop app (`CodexDesktop`), finding
/// apps, and keeping the Mac awake while they work (`IOPMAssertion`).
public final class MacAgentPlatform: AgentPlatform, Sendable {
  private let sleepLock = NSLock()
  private nonisolated(unsafe) var sleepAssertion: IOPMAssertionID = 0

  public init() {}

  public func appPath(appId: String) -> String? {
    NSWorkspace.shared.urlForApplication(withBundleIdentifier: appId)?.path
  }

  public func appRunning(appId: String) -> Bool {
    !NSRunningApplication.runningApplications(withBundleIdentifier: appId).isEmpty
  }

  public func releaseDesktopThread(provider: String, id: String, title: String) async throws {
    guard provider == "codex" else { throw AgentError.ReadOnly }
    try await CodexDesktop.release(id, title: title)
  }

  public func restoreDesktopThread(provider: String, id: String, title: String) async throws {
    guard provider == "codex" else { return }
    try await CodexDesktop.takeBack(id, title: title)
  }

  public func openUrl(url: String) async throws {
    try await CodexDesktop.open(url)
  }

  public func setKeepAwake(awake: Bool) {
    sleepLock.lock()
    defer { sleepLock.unlock() }
    if awake, sleepAssertion == 0 {
      IOPMAssertionCreateWithName(
        kIOPMAssertionTypePreventUserIdleSystemSleep as CFString,
        IOPMAssertionLevel(kIOPMAssertionLevelOn),
        "Pinnace Structured Task" as CFString,
        &sleepAssertion
      )
    } else if !awake, sleepAssertion != 0 {
      IOPMAssertionRelease(sleepAssertion)
      sleepAssertion = 0
    }
  }

  deinit {
    if sleepAssertion != 0 {
      IOPMAssertionRelease(sleepAssertion)
    }
  }
}
