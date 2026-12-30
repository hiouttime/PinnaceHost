import AppKit
import CloudKit
import Foundation
import Network
import Observation
import os
import PinnaceCore
import PinnaceHostKit
import PinnaceProtocol
import Security

private let log = Logger.host("DeviceTrust")

/// Which phones may connect, as the core keeps it (`HostTrust`): the approved ones, the pairing window and the password
/// being checked, mirrored here for the panel. A phone on this Mac's iCloud account needs no code to pair, only the
/// password, so this also keeps the account's directory in step.
@Observable
final class DeviceTrust {
  /// The core's side, which the relay asks.
  let core: HostTrust
  private(set) var approved: [ApprovedDevice] = []
  /// The phone whose password is being checked.
  private(set) var checking: ClientInfo?
  /// The window the panel shows, nil while it is closed, as it is unless the person at the Mac opens it.
  private(set) var pairingWindow: PairingWindow?
  /// The other devices on this Mac's iCloud account: neither this host nor a client on this Mac.
  private(set) var accountDevices: [DeviceDirectory.Entry] = []
  /// Why the iCloud account's devices can't be read; nil once they have been.
  private(set) var accountFailure: LocalizedStringResource?
  /// `accountFailure` is only that no one is signed in to iCloud.
  private(set) var isAccountSignedOut = false
  /// When this Mac was last listed on the iCloud account, which the panel shows; nil until it has been.
  private(set) var accountPublished: Date?
  /// This Mac's own key.
  let identity: Identity
  /// The signed CloudKit container identifier, or nil in an open-source build without iCloud entitlements.
  let containerIdentifier: String?
  /// Nil in a build without the iCloud entitlement, as anyone's own build of the host is.
  private let directory: DeviceDirectory?
  /// Told whether the pairing window is open whenever it opens or closes, so the Mac's advertisement says so.
  @ObservationIgnored var onPairingWindowChanged: ((_ isOpen: Bool) -> Void)?
  /// The look at iCloud for an unknown key that is waiting or running, which other unknown keys share meanwhile.
  @ObservationIgnored private var accountLook: Task<Void, Never>?
  /// When the last look at iCloud for an unknown key began.
  @ObservationIgnored private var lastAccountLook: ContinuousClock.Instant?
  /// Coalesced in-flight `syncAccount()` task so view disappearance doesn't cancel an active CloudKit request.
  @ObservationIgnored private var syncTask: Task<Void, Never>?
  @ObservationIgnored private var needsResync = false
  /// How many looks in a row at iCloud have failed, and the retry waiting for the next one.
  @ObservationIgnored private var failedLooks = 0
  @ObservationIgnored private var retryTask: Task<Void, Never>?
  /// How long after each failed look the next one waits; the last applies from then on.
  private static let retryDelays: [Duration] = [.seconds(5), .seconds(15), .seconds(60), .seconds(300)]

  init(identity: Identity) {
    self.identity = identity
    core = HostTrust.load(vault: SealedVault(), login: LoginWindow())
    // Read from the signature rather than written here, so the open-source host names no one's container.
    let containers = SecTaskCreateFromSelf(nil).flatMap {
      SecTaskCopyValueForEntitlement($0, "com.apple.developer.icloud-container-identifiers" as CFString, nil)
    } as? [String]
    containerIdentifier = containers?.first
    directory = containerIdentifier.map(DeviceDirectory.init(containerIdentifier:))
    accountFailure = directory == nil ? LocalizedStringResource.Devices.noICloudInBuild : nil
    refresh()
    Task { [weak self, core] in
      while self != nil {
        await core.changed()
        self?.refresh()
      }
    }
    // Again every day, or a Mac that stays on with nothing changing would be deleted from the account as gone.
    Task { [weak self] in
      while self != nil {
        await self?.syncAccount()
        try? await Task.sleep(for: .seconds(DeviceDirectory.heartbeat))
      }
    }
    watchForChanges()
  }

  /// Whether the unapproved phone with `key` is on this Mac's iCloud account. A key that isn't looks at iCloud again
  /// first, for a phone that joined the account since the last look. Unknown keys that arrive while a look waits or
  /// runs share it, and looks begin at least `accountLookGap` apart: a run of unknown connections can't keep CloudKit
  /// busy, and each still gets a look of its own within seconds, so it can't crowd out a phone that just joined.
  func isOnAccount(_ key: String) async -> Bool {
    if lists(key) { return true }
    guard directory != nil else { return false }
    let look = accountLook ?? Task {
      if let lastAccountLook { try? await Task.sleep(until: lastAccountLook + Self.accountLookGap) }
      lastAccountLook = .now
      await syncAccount()
      accountLook = nil
    }
    accountLook = look
    let asked = ContinuousClock.now
    await look.value
    // The phone shows "Verifying" all the while.
    if ContinuousClock.now - asked > .seconds(3) {
      log.notice("A phone waited \(ContinuousClock.now - asked, privacy: .public) for iCloud to say whether it is on the account")
    }
    return lists(key)
  }

  private func lists(_ key: String) -> Bool {
    accountDevices.contains { $0.key == key }
  }

  private static let accountLookGap = Duration.seconds(5)

  var isPairingOpen: Bool {
    pairingWindow != nil
  }

  /// Lets phones this Mac doesn't know pair for the next two minutes, with new codes. It closes by itself, once a phone
  /// pairs, or once its codes ran out.
  func openPairingWindow() {
    core.openPairingWindow()
    refresh()
  }

  func closePairingWindow() {
    core.closePairingWindow()
    refresh()
  }

  /// Gives a phone a name of this Mac's own, or its own back when `name` is empty.
  func rename(_ key: String, to name: String) {
    core.rename(key: key, name: name)
    refresh()
  }

  /// Takes back a phone's approval; it has to give the password again the next time it connects, and pair first
  /// unless it is on the iCloud account.
  func remove(_ key: String) {
    core.remove(key: key)
    refresh()
  }

  private func refresh() {
    let wasOpen = isPairingOpen
    approved = core.approved()
    checking = core.checking()
    pairingWindow = core.window()
    if isPairingOpen != wasOpen { onPairingWindowChanged?(isPairingOpen) }
  }

  /// The login window's password check.
  nonisolated private final class LoginWindow: LoginPassword {
    func isRight(password: String) async -> Bool {
      await LocalMac.isLoginPassword(password)
    }
  }

  /// Lists this Mac in iCloud with its current addresses, and reads which devices are on the account. Concurrent
  /// callers share one unstructured task so tab switches don't cancel in-flight CloudKit operations.
  func syncAccount() async {
    guard let directory else { return }
    if let existing = syncTask {
      needsResync = true
      await existing.value
      return
    }
    let task = Task {
      repeat {
        needsResync = false
        let own = DeviceDirectory.Entry(
          key: identity.key(), role: .host, name: LocalMac.name, addresses: LocalMac.addresses, kind: .mac,
          machine: DeviceDirectory.machine
        )
        do {
          let listed = try await directory.sync(publishing: own)
          accountDevices = listed.entries.filter { $0.machine != own.machine }
          accountPublished = listed.publishedAt
          accountFailure = nil
          isAccountSignedOut = false
          failedLooks = 0
          log.info("iCloud lists \(self.accountDevices.count) other devices")
        } catch where error.isCloudKitCancellation {
          break
        } catch {
          isAccountSignedOut = error.isCloudKitSignedOut
          accountFailure = isAccountSignedOut
            ? .Devices.iCloudSignedOut : .Devices.iCloudFailed(detail: error.localizedDescription)
          log.error("iCloud sync failed: \(String(describing: error), privacy: .public)")
          retryAccountLater()
        }
      } while needsResync && !Task.isCancelled
      syncTask = nil
    }
    syncTask = task
    await task.value
  }

  /// Looks at iCloud again after a failed look: after 5, 15 and 60 seconds, then every 5 minutes, until one succeeds. A
  /// Mac that couldn't reach iCloud as it launched (no network yet, or iCloud still signing in) would otherwise stay
  /// unlisted until its next launch.
  private func retryAccountLater() {
    let delay = Self.retryDelays[min(failedLooks, Self.retryDelays.count - 1)]
    failedLooks += 1
    retryTask?.cancel()
    retryTask = Task { [weak self] in
      try? await Task.sleep(for: delay)
      guard !Task.isCancelled else { return }
      await self?.syncAccount()
    }
  }

  /// Looks at iCloud again when the network changes, the Mac wakes, or the iCloud account changes. A look that failed
  /// can succeed then, and a Mac that moved to another network has new addresses to list.
  private func watchForChanges() {
    guard directory != nil else { return }
    Task { [weak self] in
      for await _ in Self.networkChanges() { await self?.syncAccount() }
    }
    Task { [weak self] in
      for await _ in NSWorkspace.shared.notificationCenter.notifications(named: NSWorkspace.didWakeNotification) {
        await self?.syncAccount()
      }
    }
    Task { [weak self] in
      for await _ in NotificationCenter.default.notifications(named: .CKAccountChanged) {
        await self?.syncAccount()
      }
    }
  }

  /// A value each time the network path is usable, from a path monitor that runs as long as the app does.
  private static func networkChanges() -> AsyncStream<Void> {
    AsyncStream { continuation in
      let monitor = NWPathMonitor()
      monitor.pathUpdateHandler = { path in
        if path.status == .satisfied { continuation.yield() }
      }
      monitor.start(queue: .global())
      // Held by the stream, so the monitor lives as long as anyone is listening.
      continuation.onTermination = { _ in monitor.cancel() }
    }
  }
}
