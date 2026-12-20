import AppKit
import Foundation
import Observation
import PinnaceCore
import Security

/// Checks GitHub Releases for a newer DMG, verifies its signature against this app's own designated requirement, and
/// swaps the bundle in place before relaunching.
@Observable
final class HostUpdater {
  nonisolated struct Release: Equatable, Sendable {
    let version: String
    let dmgURL: URL
  }

  enum Phase: Equatable {
    case idle
    case checking
    case upToDate
    case available(Release)
    case updating(String)
    case failed(UpdateError)
  }

  /// Why checking for or installing an update failed.
  nonisolated enum UpdateError: Error, Equatable {
    case unreachable
    case signatureUnreadable
    case downloadFailed
    case mountFailed
    case signatureInvalid
    /// Anything else, in the system's words.
    case other(detail: String)

    @MainActor var message: LocalizedStringResource {
      switch self {
      case .unreachable: .Updates.unreachable
      case .signatureUnreadable: .Updates.signatureUnreadable
      case .downloadFailed: .Updates.downloadFailed
      case .mountFailed: .Updates.mountFailed
      case .signatureInvalid: .Updates.signatureInvalid
      case .other(let detail): .Updates.failed(detail: detail)
      }
    }
  }

  nonisolated private static let releasesURL = URL(string: "https://github.com/hiouttime/PinnaceHost/releases")!
  nonisolated private static let autoUpdateDefaultsKey = "automaticallyUpdates"
  private static let checkInterval = Duration.seconds(3600)
  private static let quietBeforeAutoInstall = Duration.seconds(30)

  nonisolated static let currentVersion =
    Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "0"
  private(set) var phase = Phase.idle
  var automaticallyUpdates = UserDefaults.standard.object(forKey: HostUpdater.autoUpdateDefaultsKey) as? Bool ?? true {
    didSet {
      UserDefaults.standard.set(automaticallyUpdates, forKey: Self.autoUpdateDefaultsKey)
      if automaticallyUpdates { scheduleIdleInstallIfNeeded() } else { idleInstallTask?.cancel() }
    }
  }

  /// Whether restarting would cut off a phone other than the one with the key given (any phone, for nil).
  @ObservationIgnored var isBusy: @MainActor (String?) async -> Bool = { _ in false }
  @ObservationIgnored private var loopTask: Task<Void, Never>?
  @ObservationIgnored private var idleInstallTask: Task<Void, Never>?

  var availableVersion: String? {
    if case .available(let release) = phase { return release.version }
    return nil
  }

  /// Starts periodic background release checks and idle auto-installation.
  func start() {
    guard loopTask == nil else { return }
    #if !DEBUG
    loopTask = Task { [weak self] in
      while !Task.isCancelled {
        await self?.check(manual: false)
        try? await Task.sleep(for: Self.checkInterval)
      }
    }
    #endif
  }

  func checkNow() {
    Task { await check(manual: true) }
  }

  func check(manual: Bool) async {
    if case .updating = phase { return }
    if manual { phase = .checking }
    do {
      let latest = try await Self.fetchLatest()
      // An install that began while the feed loaded owns the phase.
      if case .updating = phase { return }
      if let latest, isNewer(latest.version) {
        phase = .available(latest)
        scheduleIdleInstallIfNeeded()
      } else if manual {
        phase = .upToDate
        try? await Task.sleep(for: .seconds(3))
        if phase == .upToDate { phase = .idle }
      } else {
        phase = .idle
      }
    } catch {
      if manual, phase == .checking { phase = .failed(.unreachable) }
    }
  }

  func install(_ release: Release) {
    guard case .available = phase else { return }
    idleInstallTask?.cancel()
    phase = .updating(release.version)
    Task { await replaceAndRelaunch(release) }
  }

  /// Checks for, verifies, and installs the newest release for the approved client with key `requester` over the
  /// bootstrap update stream, reporting each `UpdateStage` back before relaunching. While another phone is using the
  /// Mac it reports `busy` instead.
  func installFromClient(requester: String, report: @Sendable (UpdateStage) async -> Void) async {
    if case .updating = phase { return await follow(report: report) }
    guard await !isBusy(requester) else { return await report(.busy) }
    await report(.checking)
    let target: Release?
    do {
      target = try await Self.fetchLatest()
    } catch {
      if case .available(let cached) = phase {
        target = cached
      } else {
        phase = .failed(.unreachable)
        await report(.failed)
        return
      }
    }
    // Another phone's request, or the idle install, may have begun installing while the feed loaded.
    if case .updating = phase { return await follow(report: report) }
    guard let release = target, isNewer(release.version) else {
      phase = .idle
      await report(.upToDate)
      return
    }
    phase = .updating(release.version)
    await report(.installing)
    await replaceAndRelaunch(release) {
      await report(.restarting)
      try? await Task.sleep(for: .milliseconds(150))
    }
    if case .failed = phase { await report(.failed) }
  }

  /// Swaps `release` in and relaunches, running `beforeQuit` in between. When that fails, the phase says why.
  private func replaceAndRelaunch(_ release: Release, beforeQuit: () async -> Void = {}) async {
    do {
      try await Self.replaceApp(at: Bundle.main.bundleURL, from: release.dmgURL)
      await beforeQuit()
      HostPermissions.reopenAfterQuit()
      HostAppDelegate.quit()
    } catch {
      phase = .failed(error as? UpdateError ?? .other(detail: error.localizedDescription))
    }
  }

  /// Follows an install already under way. One that succeeds quits the app, which ends the stream, so it only reaches
  /// the end here when the install failed.
  private func follow(report: @Sendable (UpdateStage) async -> Void) async {
    await report(.installing)
    while case .updating = phase {
      try? await Task.sleep(for: .milliseconds(250))
    }
    await report(.failed)
  }

  private func isNewer(_ candidate: String) -> Bool {
    candidate.compare(Self.currentVersion, options: .numeric) == .orderedDescending
  }

  /// Waits until the host has been continuously idle for `quietBeforeAutoInstall` before installing automatically, so
  /// active sessions, pairing codes, and 60-second dropped-connection holds are never interrupted.
  private func scheduleIdleInstallIfNeeded() {
    guard automaticallyUpdates, case .available = phase else { return }
    idleInstallTask?.cancel()
    idleInstallTask = Task { [weak self] in
      var idleSince: ContinuousClock.Instant?
      while !Task.isCancelled {
        try? await Task.sleep(for: .seconds(5))
        guard let self, self.automaticallyUpdates, case .available(let current) = self.phase else { return }
        if await self.isBusy(nil) {
          idleSince = nil
          continue
        }
        let now = ContinuousClock.now
        let began = idleSince ?? now
        idleSince = began
        if now - began >= Self.quietBeforeAutoInstall {
          self.install(current)
          return
        }
      }
    }
  }

  /// Reads the newest published tag of this build's channel from GitHub's Atom feed, newest first, and builds the URL of
  /// the DMG `Mac/scripts/package.sh` makes. A test build, whose version has a pre-release suffix (`0.1.9-beta.1`), takes
  /// only test builds, and a release only releases: a Mac stays on the channel of the DMG it was installed from.
  @concurrent private static func fetchLatest() async throws -> Release? {
    let feedURL = URL(string: releasesURL.absoluteString + ".atom")!
    let request = URLRequest(url: feedURL, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 15)
    let (data, response) = try await URLSession.shared.data(for: request)
    guard (response as? HTTPURLResponse)?.statusCode == 200,
          let xml = String(data: data, encoding: .utf8)
    else { throw URLError(.badServerResponse) }
    let testBuild = currentVersion.contains("-")
    let tags = xml.components(separatedBy: "<entry>").dropFirst().compactMap { entry in
      entry.range(of: "/releases/tag/").map { String(entry[$0.upperBound...].prefix { $0 != "\"" }) }
    }
    guard let tag = tags.first(where: { $0.contains("-") == testBuild }) else { return nil }
    let version = String(tag.dropFirst(tag.hasPrefix("v") ? 1 : 0))
    let dmgURL = releasesURL.appending(path: "download").appending(path: tag).appending(path: "PinnaceHost-\(version).dmg")
    return Release(version: version, dmgURL: dmgURL)
  }

  @concurrent private static func replaceApp(at appURL: URL, from dmgURL: URL) async throws {
    var me: SecStaticCode?
    var requirement: SecRequirement?
    guard SecStaticCodeCreateWithPath(appURL as CFURL, [], &me) == errSecSuccess, let me,
          SecCodeCopyDesignatedRequirement(me, [], &requirement) == errSecSuccess, let requirement
    else { throw UpdateError.signatureUnreadable }
    let (downloaded, response) = try await URLSession.shared.download(from: dmgURL)
    guard (response as? HTTPURLResponse)?.statusCode == 200 else { throw UpdateError.downloadFailed }
    let fm = FileManager.default
    let work = try fm.url(for: .itemReplacementDirectory, in: .userDomainMask, appropriateFor: appURL, create: true)
    defer { try? fm.removeItem(at: work) }
    let dmg = work.appending(path: "PinnaceHost.dmg")
    let mount = work.appending(path: "mnt")
    let staged = work.appending(path: appURL.lastPathComponent)
    try fm.createDirectory(at: mount, withIntermediateDirectories: true)
    try fm.moveItem(at: downloaded, to: dmg)
    guard hdiutil("attach", dmg.path, "-nobrowse", "-readonly", "-mountpoint", mount.path) == 0 else {
      throw UpdateError.mountFailed
    }
    defer { _ = hdiutil("detach", mount.path, "-force") }
    try fm.copyItem(at: mount.appending(path: "PinnaceHost.app"), to: staged)
    var code: SecStaticCode?
    guard SecStaticCodeCreateWithPath(staged as CFURL, [], &code) == errSecSuccess, let code,
          SecStaticCodeCheckValidity(
            code, SecCSFlags(rawValue: kSecCSCheckAllArchitectures | kSecCSCheckNestedCode), requirement
          ) == errSecSuccess
    else { throw UpdateError.signatureInvalid }
    _ = try fm.replaceItemAt(appURL, withItemAt: staged)
  }

  nonisolated private static func hdiutil(_ arguments: String...) -> Int32 {
    let process = Process()
    process.executableURL = URL(filePath: "/usr/bin/hdiutil")
    process.arguments = arguments
    process.standardOutput = FileHandle.nullDevice
    process.standardError = FileHandle.nullDevice
    try? process.run()
    process.waitUntilExit()
    return process.terminationStatus
  }
}
