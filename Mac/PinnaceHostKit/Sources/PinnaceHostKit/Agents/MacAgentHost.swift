import AppKit
import Foundation
import IOKit.pwr_mgt
import PinnaceCore

/// Creates the cross-platform Rust `AgentHub` wired to macOS desktop GUI handoff (`CodexDesktop`), app bundle lookup,
/// and idle-sleep assertions (`IOPMAssertion`).
public func makeMacAgentHub() -> AgentHub {
  AgentHub(platform: MacAgentPlatform())
}

private final class MacAgentPlatform: AgentPlatform, Sendable {
  private let sleepLock = NSLock()
  private nonisolated(unsafe) var sleepAssertion: IOPMAssertionID = 0

  func appPath(appId: String) -> String? {
    NSWorkspace.shared.urlForApplication(withBundleIdentifier: appId)?.path
  }

  func appRunning(appId: String) -> Bool {
    !NSRunningApplication.runningApplications(withBundleIdentifier: appId).isEmpty
  }

  func releaseDesktopThread(provider: String, id: String, title: String) async throws {
    guard provider == "codex" else { throw AgentError.ReadOnly }
    try await CodexDesktop.release(id, title: title)
  }

  func restoreDesktopThread(provider: String, id: String, title: String) async throws {
    guard provider == "codex" else { return }
    try await CodexDesktop.takeBack(id, title: title)
  }

  func openUrl(url: String) async throws {
    try await CodexDesktop.open(url)
  }

  func setKeepAwake(awake: Bool) {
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
