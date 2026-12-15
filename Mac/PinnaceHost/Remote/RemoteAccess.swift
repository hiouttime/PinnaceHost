import AppKit
import Foundation
import Observation
import OSLog
import PinnaceCloudflare
import PinnaceHostKit
import PinnaceProtocol

private let log = Logger.host("Remote")

/// Connecting from afar through the person's own Cloudflare account, which the core's `CloudflareRemote` does: this
/// shows its phase and failure, and gives it the Mac's side (the browser, the listing, the keychain).
@Observable
final class RemoteAccess {
  private(set) var phase: RemotePhase
  private(set) var failure: LocalizedStringResource?
  /// What the account used of its plan, once read, or why it couldn't be.
  private(set) var usage: Result<CloudflareUsage, CloudflareError>?
  @ObservationIgnored private var usageRead: Date?
  /// Whether the account pays for Workers, which Cloudflare doesn't tell an OAuth client: the person says.
  var paysForWorkers = UserDefaults.standard.bool(forKey: "paysForWorkers") {
    didSet { UserDefaults.standard.set(paysForWorkers, forKey: "paysForWorkers") }
  }
  private let remote: CloudflareRemote

  /// Nil when this build has no Cloudflare OAuth client, as an open-source build without one of its own.
  init?(deviceKey: String, hasSessions: @escaping @MainActor () -> Bool, responder: AfarResponder) {
    guard let clientID = Bundle.main.object(forInfoDictionaryKey: "PinnaceCloudflareClientID") as? String,
          !clientID.isEmpty
    else { return nil }
    let keychain = KeychainItem<Data>(service: (Bundle.main.bundleIdentifier ?? "PinnaceHost") + ".cloudflare")
    let (changes, changed) = AsyncStream.makeStream(of: Void.self, bufferingPolicy: .bufferingNewest(1))
    remote = CloudflareRemote(
      clientId: clientID, deviceKey: deviceKey, kind: "Mac", page: CloudflareOAuth.redirectPage,
      responder: responder.core, host: Mac(changes: changed, hasSessions: hasSessions, keychain: keychain),
      saved: keychain.load()
    )
    phase = remote.phase()
    Task { [weak self] in
      for await _ in changes { self?.refresh() }
    }
  }

  /// Gives phones on the account this Mac's current addresses within a poll, instead of at the next hourly listing.
  func relist() {
    remote.relist()
  }

  func confirm() {
    remote.confirm()
  }

  func cancel() {
    remote.cancel()
  }

  /// Signs in in the browser, then finds or makes the resources the person agreed to.
  func turnOn() {
    remote.turnOn()
  }

  /// Takes this Mac's TURN key away, and the mailbox too when `deletingDatabase`, then signs out.
  func turnOff(deletingDatabase: Bool) {
    remote.turnOff(deletingDatabase: deletingDatabase)
  }

  /// Reads the account's usage again, unless it was read in the last minute: Cloudflare's counts run minutes behind.
  func refreshUsage() {
    guard case .on = phase, usageRead.map({ $0.timeIntervalSinceNow < -60 }) ?? true else { return }
    usageRead = .now
    Task {
      do {
        let read = try await remote.usage()
        log.notice(
          "Usage: D1 \(read.rowsReadToday, privacy: .public) read, \(read.rowsWrittenToday, privacy: .public) written today; TURN \(read.turnEgressThisMonth, privacy: .public) bytes this month"
        )
        usage = .success(read)
      } catch {
        log.error("Reading Cloudflare usage failed: \(String(describing: error), privacy: .public)")
        usage = .failure(error as? CloudflareError ?? .Network(detail: String(describing: error)))
      }
    }
  }

  private func refresh() {
    let next = remote.phase()
    // Back from the browser once the sign-in is done.
    if case .signingIn = phase, case .settingUp = next { NSApp.activate() }
    if next == .off {
      usage = nil
      usageRead = nil
    }
    phase = next
    failure = switch remote.failure() {
    case nil: nil
    case .turnOn(let error): .Remote.turnOnFailed(detail: String(localized: error.message))
    case .tearDown(let error): .Remote.teardownFailed(detail: String(localized: error.message))
    case .check(let error): .Remote.checkFailed(detail: String(localized: error.message))
    case .stopped(let error): error.message
    }
  }
}

/// The Mac's side of `CloudflareRemote`, which calls it from the core's threads.
nonisolated private final class Mac: RemoteAccessHost {
  let changes: AsyncStream<Void>.Continuation
  let hasSessions: @MainActor () -> Bool
  let keychain: KeychainItem<Data>

  init(changes: AsyncStream<Void>.Continuation, hasSessions: @escaping @MainActor () -> Bool, keychain: KeychainItem<Data>) {
    self.changes = changes
    self.hasSessions = hasSessions
    self.keychain = keychain
  }

  func changed() {
    changes.yield()
  }

  func openSignIn(url: String) {
    guard let url = URL(string: url) else { return }
    Task { @MainActor in NSWorkspace.shared.open(url) }
  }

  func listing() -> RemoteListing {
    RemoteListing(name: LocalMac.name, addresses: LocalMac.addresses)
  }

  func inSession() async -> Bool {
    await hasSessions()
  }

  func save(saved: Data?) {
    guard let saved else { return keychain.delete() }
    keychain.save(saved)
  }
}
