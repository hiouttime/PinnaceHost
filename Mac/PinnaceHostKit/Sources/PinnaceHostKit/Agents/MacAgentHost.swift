import AppKit
import Darwin
import Foundation
import IOKit.pwr_mgt
import PinnaceCore

/// Creates the cross-platform Rust `AgentHub` wired to macOS desktop handoff (`CodexDesktop`), interactive PTY hosting
/// (`ClaudeTerminals`), PID start-time verification (`proc_pidinfo`), and idle-sleep assertions (`IOPMAssertion`).
public func makeMacAgentHub() -> AgentHub {
  AgentHub(platform: MacAgentPlatform(), terminals: MacTerminalHost())
}

private final class MacAgentPlatform: AgentPlatform, Sendable {
  private let sleepLock = NSLock()
  private nonisolated(unsafe) var sleepAssertion: IOPMAssertionID = 0

  func homeDir() -> String? {
    FileManager.default.homeDirectoryForCurrentUser.path
  }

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

  func processMatches(pid: UInt32, startedAtSecs: Int64) -> Bool {
    var process = proc_bsdinfo()
    let size = Int32(MemoryLayout<proc_bsdinfo>.size)
    return proc_pidinfo(pid_t(pid), PROC_PIDTBSDINFO, 0, &process, size) == size
      && Int64(process.pbi_start_tvsec) <= startedAtSecs
  }

  func signalProcess(pid: UInt32, interrupt: Bool) throws {
    let signal = interrupt ? SIGINT : SIGTERM
    if kill(pid_t(pid), signal) != 0 && errno != ESRCH {
      throw AgentError.ActionFailed(detail: "Couldn't signal process \(pid)")
    }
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

private final class MacTerminalHost: TerminalHost, Sendable {
  private let terminals = ClaudeTerminals()

  func pids() async -> [String: UInt32] {
    await terminals.pids.mapValues { UInt32(bitPattern: $0) }
  }

  func launchInfo(id: String) async -> TerminalLaunchInfo? {
    await terminals.launch(of: id).map { TerminalLaunchInfo(folder: $0.folder, mode: $0.mode) }
  }

  func spawn(id: String, folder: String, mode: String?, args: [String]) async throws -> UInt32 {
    UInt32(bitPattern: try await terminals.spawn(id, folder: folder, mode: mode, claudeArguments: args))
  }

  func setWatched(id: String, watched: Bool) async {
    await terminals.setWatched(id, watched)
  }

  func isWatched(id: String) async -> Bool {
    await terminals.isWatched(id)
  }

  func write(id: String, text: String) async throws {
    try await terminals.type(text, into: id)
  }

  func stop(id: String) async {
    await terminals.stop(id)
  }
}
