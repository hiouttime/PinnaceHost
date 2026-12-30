import Foundation
import Observation
import os
import PinnaceCore
import PinnaceHostKit
import PinnaceProtocol
import Security

private let log = Logger.host("DeviceTrust")

/// Which phones may connect, as the core keeps it (`HostTrust`): the approved ones, the pairing window and the password
/// being checked, mirrored here for the panel. A phone on this Mac's iCloud account needs no code to pair, only the
/// password, so this holds the account as well.
@Observable
final class DeviceTrust {
  /// The core's side, which the relay asks.
  let core: HostTrust
  private(set) var approved: [ApprovedDevice] = []
  /// The phone whose password is being checked.
  private(set) var checking: ClientInfo?
  /// The window the panel shows, nil while it is closed, as it is unless the person at the Mac opens it.
  private(set) var pairingWindow: PairingWindow?
  /// This Mac's own key.
  let identity: Identity
  /// This Mac's iCloud account; nil in a build without the iCloud entitlement, as anyone's own build of the host is.
  let account: ICloudAccount?
  /// Told whether the pairing window is open whenever it opens or closes, so the Mac's advertisement says so.
  @ObservationIgnored var onPairingWindowChanged: ((_ isOpen: Bool) -> Void)?

  init(identity: Identity) {
    self.identity = identity
    core = HostTrust.load(vault: SealedVault(), login: LoginWindow())
    // Read from the signature rather than written here, so the open-source host names no one's container.
    let containers = SecTaskCreateFromSelf(nil).flatMap {
      SecTaskCopyValueForEntitlement($0, "com.apple.developer.icloud-container-identifiers" as CFString, nil)
    } as? [String]
    account = containers?.first.map { container in
      ICloudAccount(container: container) {
        ICloudAccount.Device(
          key: identity.key(), role: .host, name: LocalMac.name, addresses: LocalMac.addresses, kind: .mac,
          machine: ICloudAccount.machine
        )
      }
    }
    refresh()
    Task { [weak self, core] in
      while self != nil {
        await core.changed()
        self?.refresh()
      }
    }
    Task { [account] in await account?.start() }
  }

  /// Whether the unapproved phone with `key` is on this Mac's iCloud account. A key that isn't looks at iCloud again
  /// first, for a phone that joined the account since the last look.
  func isOnAccount(_ key: String) async -> Bool {
    guard let account else { return false }
    if account.devices.contains(where: { $0.key == key }) { return true }
    let asked = ContinuousClock.now
    await account.sync()
    // The phone shows "Verifying" all the while.
    if ContinuousClock.now - asked > .seconds(3) {
      log.notice("A phone waited \(ContinuousClock.now - asked, privacy: .public) for iCloud to say whether it is on the account")
    }
    return account.devices.contains { $0.key == key }
  }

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

  /// The keys of the account's hosts that answer on the local network now.
  func answeringHosts() async -> Set<String> {
    await withTaskGroup(of: String?.self) { group in
      for host in account?.devices ?? [] where host.role == .host {
        group.addTask { [identity] in
          let sources = PathSources(addresses: host.addresses.map { SavedAddress(host: $0) }, choice: .automatic)
          let paths = try? HostPaths(identity: identity, hostKey: host.key, sources: sources)
          return await paths?.reach(withinMs: 3_000) == nil ? nil : host.key
        }
      }
      var answering: Set<String> = []
      for await case let key? in group { answering.insert(key) }
      return answering
    }
  }
}
