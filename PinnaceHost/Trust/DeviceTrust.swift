import AppKit
import CloudKit
import CryptoKit
import Foundation
import Network
import Observation
import os
import PinnaceHostKit
import PinnaceProtocol
import Security

private let log = Logger.host("DeviceTrust")

/// Which phones may connect: each phone that gave this Mac's login password once. A phone on this Mac's iCloud account
/// is asked for it the first time it connects. Any other phone is turned away before anything is asked, unless the
/// person at the Mac opened the pairing window with Add New Device, and even then it has to show it can see the Mac's
/// screen, by typing the code the Mac shows, before it is asked: see `Pairing` and `openPairingWindow()`.
@Observable
final class DeviceTrust {
  struct Approved: Codable, Identifiable {
    var key: String
    var name: String
    var kind: DeviceKind
    var addedAt: Date

    var id: String { key }

    init(key: String, name: String, kind: DeviceKind = .iphone, addedAt: Date = .now) {
      self.key = key
      self.name = name
      self.kind = kind
      self.addedAt = addedAt
    }
  }

  /// One opening of the pairing window, as `PairingView` shows it.
  struct PairingWindow {
    var end: Date
    /// The codes to type, which change every 30 seconds.
    var codes: Pairing.CodeSchedule
    /// The client that last asked for a code.
    var typingClient: ClientInfo?
    /// A code passed, and its client is being asked for the password.
    var codePassed = false
  }

  nonisolated enum Standing: Sendable {
    /// Gave the password before: it connects at once.
    case approved
    /// On this Mac's iCloud account, but hasn't given the password yet.
    case onAccount
    /// Has to pair first.
    case unknown
  }

  private(set) var approved: [Approved]
  /// User-defined custom display names keyed by `DeviceIdentity.key`, covering both iCloud and manually paired devices.
  private(set) var aliases: [String: String]
  /// Phones whose password is being checked. Listing one doesn't let it connect, so a second connection from it
  /// meanwhile still has to give it.
  private(set) var awaitingPassword: [Approved] = []
  /// The devices on this Mac's iCloud account, this Mac among them.
  private(set) var accountDevices: [DeviceDirectory.Entry] = []
  /// Why the iCloud account's devices can't be read; nil once they have been.
  private(set) var accountFailure: LocalizedStringResource?
  /// When this Mac was last listed on the iCloud account, which the panel shows; nil until it has been.
  private(set) var accountPublished: Date?
  /// This Mac's own key.
  let identity: DeviceIdentity
  /// The signed CloudKit container identifier, or nil in an open-source build without iCloud entitlements.
  let containerIdentifier: String?
  /// Nil in a build without the iCloud entitlement, as anyone's own build of the host is.
  private let directory: DeviceDirectory?
  /// Nil while the window is closed, as it is unless the person at the Mac opens it.
  private(set) var pairingWindow: PairingWindow?
  /// Told whether the pairing window is open whenever it opens or closes, so the Mac's advertisement says so, and
  /// pairings still going end when it closes.
  @ObservationIgnored var onPairingWindowChanged: ((_ isOpen: Bool) -> Void)?
  @ObservationIgnored private var windowTimer: Task<Void, Never>?
  @ObservationIgnored private var limiter = PairingLimiter()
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

  init(identity: DeviceIdentity) {
    self.identity = identity
    approved = Self.savedApproved()
    aliases = UserDefaults.standard.dictionary(forKey: Self.aliasesDefaultsKey) as? [String: String] ?? [:]
    // Read from the signature rather than written here, so the open-source host names no one's container.
    let containers = SecTaskCreateFromSelf(nil).flatMap {
      SecTaskCopyValueForEntitlement($0, "com.apple.developer.icloud-container-identifiers" as CFString, nil)
    } as? [String]
    containerIdentifier = containers?.first
    directory = containerIdentifier.map(DeviceDirectory.init(containerIdentifier:))
    accountFailure = directory == nil ? LocalizedStringResource.Devices.noICloudInBuild : nil
    Task { await syncAccount() }
    watchForChanges()
  }

  /// Whether `key` has already authenticated with this Mac's login password.
  func isApproved(_ key: String) -> Bool {
    approved.contains { $0.key == key }
  }

  /// What the phone with `key` has to do to connect. A key neither approved nor on the account looks at iCloud again
  /// first, for a phone that joined the account since the last look. Unknown keys that arrive while a look waits or
  /// runs share it, and looks begin at least `accountLookGap` apart: a run of unknown connections can't keep CloudKit
  /// busy, and each still gets a look of its own within seconds, so it can't crowd out a phone that just joined.
  func standing(of key: String, sameTailnetAccount: Bool = false) async -> Standing {
    if isApproved(key) { return .approved }
    if sameTailnetAccount || isOnAccount(key) { return .onAccount }
    guard directory != nil else { return .unknown }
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
    return isOnAccount(key) ? .onAccount : .unknown
  }

  private static let accountLookGap = Duration.seconds(5)

  /// How long the pairing window stays open.
  static let pairingWindowLength = Duration.seconds(120)

  /// How long the window stays open at least after a code passed, or a wrong password, for typing the password.
  private static let passwordTime: TimeInterval = 60

  var isPairingOpen: Bool {
    pairingWindow.map { $0.end > .now } ?? false
  }

  /// Lets phones this Mac doesn't know pair for the next `pairingWindowLength`, with new codes. It closes by itself,
  /// once a phone pairs, or once its codes ran out.
  func openPairingWindow() {
    let now = Date.now
    pairingWindow = PairingWindow(
      end: now + TimeInterval(Self.pairingWindowLength.components.seconds),
      codes: Pairing.CodeSchedule(secret: Pairing.random(), now: now)
    )
    windowTimer?.cancel()
    windowTimer = Task { [weak self] in
      // `codeAttemptPassed` may move the end on meanwhile.
      while let end = self?.pairingWindow?.end, end > .now {
        try? await Task.sleep(for: .seconds(end.timeIntervalSinceNow))
        guard !Task.isCancelled else { return }
      }
      self?.closePairingWindow()
    }
    onPairingWindowChanged?(true)
  }

  func closePairingWindow() {
    windowTimer?.cancel()
    windowTimer = nil
    let wasOpen = pairingWindow != nil
    pairingWindow = nil
    if wasOpen { onPairingWindowChanged?(false) }
  }

  /// A client asks to type a code; the panel names it. Returns why not, or nil.
  func requestCode(_ client: ClientInfo) -> AuthenticationFailure? {
    guard isPairingOpen, let pairingWindow else { return .pairingClosed }
    // The password after the code wouldn't be checked.
    guard !limiter.isLocked else { return .passwordLocked }
    guard pairingWindow.codes.failures < Pairing.CodeSchedule.maxFailures else { return .codesUsedUp }
    self.pairingWindow?.typingClient = client
    return nil
  }

  nonisolated enum CodeAttempt: Sendable {
    /// Check the phone against `code`, a bit at a time: see `Passkey`.
    case check(code: String)
    /// Another attempt is running, or one began less than a second ago.
    case tooSoon
    case closed
    /// The window's attempts ran out, and it closed.
    case exhausted
  }

  /// Starts connection `connection`'s attempt at the code showing now. Every attempt that starts ends with
  /// `codeAttemptFailed` or `codeAttemptPassed`, and uses its code up either way.
  func beginCodeAttempt(connection: UUID) -> CodeAttempt {
    guard isPairingOpen, pairingWindow != nil else { return .closed }
    switch pairingWindow!.codes.begin(owner: connection.uuidString) {
    case .check(let code):
      return .check(code: code)
    case .tooSoon:
      return .tooSoon
    case .exhausted:
      closePairingWindow()
      return .exhausted
    }
  }

  /// Ends an attempt that didn't pass, or was given up on. Returns whether no attempts are left; the window closed then.
  func codeAttemptFailed(connection: UUID) -> Bool {
    guard pairingWindow != nil else { return false }
    guard pairingWindow!.codes.fail(owner: connection.uuidString) else { return false }
    closePairingWindow()
    return true
  }

  /// Ends an attempt that passed every round, and keeps the window open long enough to type the password. Returns
  /// false if it is no longer the attempt running, as after it ran out of time, or the window closed; it doesn't count
  /// as passed then.
  func codeAttemptPassed(connection: UUID) -> Bool {
    guard isPairingOpen, var window = pairingWindow, window.codes.isRunning(owner: connection.uuidString) else {
      return false
    }
    window.codes.succeed(owner: connection.uuidString)
    window.end = max(window.end, .now + Self.passwordTime)
    window.codePassed = true
    pairingWindow = window
    return true
  }

  /// The phone whose code passed went away without giving the password: the panel shows the codes again.
  func passwordAbandoned() {
    pairingWindow?.codePassed = false
  }

  /// A phone gives the login password: when `paired`, one whose code passed in this window, else one on this Mac's
  /// iCloud account. Returns why not, or nil once it is let in for good.
  ///
  /// The login password is checked the way the login window checks it, so every wrong one counts toward locking the
  /// account. So a password is checked only for a phone that showed it can see the Mac's screen or shares its iCloud
  /// account, one at a time, and a few wrong ones in a row stop password checks for everyone until the Host is
  /// relaunched; see `PairingLimiter`. A phone that gave a wrong one may try again in the same connection.
  func admit(
    key: String, client: ClientInfo, password: String, paired: Bool, sameTailnetAccount: Bool = false
  ) async -> AuthenticationFailure? {
    if paired, !isPairingOpen { return .pairingClosed }
    if !paired, !sameTailnetAccount, !isOnAccount(key) { return .denied }
    // Another phone's password is being checked: wait for it, a few seconds at most.
    for _ in 0..<50 where limiter.isChecking { try? await Task.sleep(for: .milliseconds(200)) }
    // Looked at after the wait, as the password checked meanwhile may have been the last wrong one.
    guard !limiter.isLocked else { return .passwordLocked }
    guard !limiter.isChecking else { return .passwordBusy }
    limiter.isChecking = true
    defer { limiter.isChecking = false }
    awaitingPassword.removeAll { $0.key == key }
    awaitingPassword.append(Approved(key: key, name: client.name, kind: client.kind))
    defer { awaitingPassword.removeAll { $0.key == key } }
    guard await LocalMac.isLoginPassword(password) else {
      limiter.failed()
      // Said now rather than after the person typed it again.
      guard !limiter.isLocked else { return .passwordLocked }
      // Time to type it again.
      if paired, let end = pairingWindow?.end { pairingWindow?.end = max(end, .now + Self.passwordTime) }
      return .wrongPassword
    }
    limiter.succeeded()
    approve(key: key, name: client.name, kind: client.kind)
    // One phone per window: the next one needs the person at the Mac to open it again.
    if paired { closePairingWindow() }
    return nil
  }

  /// Checks the password an approved phone gives to unlock the screen, as `admit` checks a new phone's: one at a time,
  /// and not at all while the phone has to wait after wrong ones (`PairingLimiter.unlockWaitLeft`). Nil when it wasn't
  /// checked.
  func unlockPassword(_ password: String, isRightFrom key: String) async -> Bool? {
    guard !limiter.isChecking, limiter.unlockWaitLeft(key: key) == .zero else { return nil }
    limiter.isChecking = true
    defer { limiter.isChecking = false }
    guard await LocalMac.isLoginPassword(password) else {
      limiter.unlockFailed(key: key)
      return false
    }
    limiter.unlockSucceeded(key: key)
    return true
  }

  /// Preferred display name for `key` on this Mac, honoring any custom alias set in `HostPanel`.
  func displayName(for key: String, fallback: String) -> String {
    if let alias = aliases[key], !alias.isEmpty { return alias }
    if let saved = approved.first(where: { $0.key == key })?.name, !saved.isEmpty { return saved }
    if let cloud = accountDevices.first(where: { $0.key == key })?.name, !cloud.isEmpty { return cloud }
    return fallback
  }

  /// Sets or clears a custom name for `key` without overwriting the device's own reported `name`.
  func rename(_ key: String, to newName: String, defaultName: String) {
    let trimmed = newName.trimmingCharacters(in: .whitespacesAndNewlines)
    if trimmed.isEmpty || trimmed == defaultName {
      aliases.removeValue(forKey: key)
    } else {
      aliases[key] = trimmed
    }
    UserDefaults.standard.set(aliases, forKey: Self.aliasesDefaultsKey)
  }

  /// Takes back a phone's approval; it has to give the password again the next time it connects, and pair first
  /// unless it is on the iCloud account.
  func remove(_ key: String) {
    approved.removeAll { $0.key == key }
    awaitingPassword.removeAll { $0.key == key }
    aliases.removeValue(forKey: key)
    UserDefaults.standard.set(aliases, forKey: Self.aliasesDefaultsKey)
    persist()
  }

  private static let defaultsKey = "approvedPhones"
  private static let sealDefaultsKey = "approvedPhonesSeal"
  private static let aliasesDefaultsKey = "deviceAliases"

  /// The saved list, if it carries this Mac's seal. Anything that runs as this user can write the defaults, and a
  /// phone listed there connects without the password and operates the Mac with what this app is allowed, so the list
  /// counts only with an HMAC under a key from the keychain, which other apps can't read. A list without one is
  /// dropped: its phones pair again.
  private static func savedApproved() -> [Approved] {
    guard let data = UserDefaults.standard.data(forKey: defaultsKey) else { return [] }
    guard let seal = UserDefaults.standard.data(forKey: sealDefaultsKey), let key = sealingKey(),
          HMAC<SHA256>.isValidAuthenticationCode(seal, authenticating: data, using: key)
    else {
      log.error("The saved list of approved phones doesn't carry this Mac's seal; ignoring it")
      return []
    }
    return (try? JSONDecoder().decode([Approved].self, from: data)) ?? []
  }

  /// The key the approved list is sealed with, kept in the keychain and made the first time.
  private static func sealingKey() -> SymmetricKey? {
    let item: [CFString: Any] = [
      kSecClass: kSecClassGenericPassword,
      kSecAttrService: (Bundle.main.bundleIdentifier ?? "PinnaceHost") + ".approved",
      kSecAttrAccount: "seal",
    ]
    var found: CFTypeRef?
    let status = SecItemCopyMatching(item.merging([kSecReturnData: true]) { $1 } as CFDictionary, &found)
    if status == errSecSuccess, let data = found as? Data { return SymmetricKey(data: data) }
    // Only a key that isn't there is made anew: one the keychain holds but won't give now still seals the list.
    guard status == errSecItemNotFound else { return nil }
    let fresh = Pairing.random()
    guard SecItemAdd(item.merging([kSecValueData: fresh]) { $1 } as CFDictionary, nil) == errSecSuccess else { return nil }
    return SymmetricKey(data: fresh)
  }

  private func approve(key: String, name: String, kind: DeviceKind) {
    approved.removeAll { $0.key == key }
    approved.append(Approved(key: key, name: name, kind: kind))
    persist()
  }

  private func isOnAccount(_ key: String) -> Bool {
    accountDevices.contains { $0.key == key }
  }

  private func persist() {
    guard let data = try? JSONEncoder().encode(approved), let key = Self.sealingKey() else { return }
    UserDefaults.standard.set(data, forKey: Self.defaultsKey)
    UserDefaults.standard.set(Data(HMAC<SHA256>.authenticationCode(for: data, using: key)), forKey: Self.sealDefaultsKey)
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
          key: identity.key, role: .host, name: LocalMac.name, addresses: LocalMac.addresses, kind: .mac
        )
        do {
          let listed = try await directory.sync(publishing: own)
          accountDevices = listed.entries
          accountPublished = listed.publishedAt
          accountFailure = nil
          failedLooks = 0
          log.info("iCloud lists \(self.accountDevices.count) devices")
        } catch where error.isCloudKitCancellation {
          break
        } catch {
          accountFailure = .Devices.iCloudFailed(detail: error.localizedDescription)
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
