import CloudKit
import Foundation
import PinnaceCore
#if os(macOS)
  import IOKit
#endif

// `DeviceKind` is the Rust core's. A kind is kept in saved devices and trust lists as its number.
extension DeviceKind: @retroactive Codable {
  public init?(tag: String) {
    switch tag {
    case "iphone": self = .iphone
    case "ipad": self = .ipad
    case "duo": self = .duo
    case "android": self = .android
    case "harmony": self = .harmony
    case "mac": self = .mac
    case "pc": self = .pc
    default: return nil
    }
  }

  /// How CloudKit records name it.
  public var tag: String {
    switch self {
    case .iphone: "iphone"
    case .ipad: "ipad"
    case .duo: "duo"
    case .android: "android"
    case .harmony: "harmony"
    case .mac: "mac"
    case .pc: "pc"
    }
  }
}

public extension Error {
  /// True when a Swift task or `CKOperation` was cancelled normally rather than failing on iCloud.
  var isCloudKitCancellation: Bool {
    if self is CancellationError { return true }
    if let ck = self as? CKError, ck.code == .operationCancelled { return true }
    return false
  }

  /// True when no one is signed in to iCloud on this device, rather than iCloud failing.
  var isCloudKitSignedOut: Bool { (self as? CKError)?.code == .notAuthenticated }
}

extension CKDatabase {
  /// Saves `records`, throwing the error of any record CloudKit refused. A refused record doesn't make the call throw;
  /// it only shows in the results, so a write that looks finished could have been dropped.
  func saveRecords(_ records: [CKRecord]) async throws {
    try await modifyRecords(saving: records, deleting: [], savePolicy: .allKeys)
      .saveResults.values.forEach { _ = try $0.get() }
  }

  func saveZones(_ zones: [CKRecordZone]) async throws {
    try await modifyRecordZones(saving: zones, deleting: []).saveResults.values.forEach { _ = try $0.get() }
  }

  func saveSubscriptions(_ subscriptions: [CKSubscription]) async throws {
    try await modifySubscriptions(saving: subscriptions, deleting: []).saveResults.values.forEach { _ = try $0.get() }
  }
}

/// The devices on one iCloud account that run Pinnace, kept in the account's private CloudKit database. Devices listed
/// there trust each other without asking: only the account's owner can write to it, and only apps signed by the team
/// that owns the container can read it.
///
/// Each device writes its record again every `heartbeat`, and any device deletes the records of those that no longer do,
/// as when Pinnace was removed. When a record was last written is CloudKit's own word (`modificationDate`), compared only
/// with that of other records, so a device whose clock is wrong deletes nothing. A Mac whose key changed deletes the
/// records of its old keys at once: only it knows they were its own.
public actor DeviceDirectory {
  public enum Role: String, Codable, Sendable {
    case host, client
  }

  public struct Entry: Codable, Sendable, Hashable {
    /// As `Identity.key`.
    public var key: String
    public var role: Role
    public var name: String
    /// Where a Mac answers on its own network, each a name or IP address on the relay's usual port: its local name,
    /// such as `studio.local`, then its IP addresses there. Empty for a client.
    public var addresses: [String]
    public var kind: DeviceKind
    /// As `DeviceDirectory.machine`: a Mac's host and client have the same one.
    public var machine: String?

    public init(
      key: String, role: Role, name: String, addresses: [String], kind: DeviceKind = .iphone, machine: String? = nil
    ) {
      self.key = key
      self.role = role
      self.name = name
      self.addresses = addresses
      self.kind = kind
      self.machine = machine
    }

    public var accountHost: AccountHost? {
      guard role == .host else { return nil }
      return AccountHost(key: key, name: name, addresses: addresses, kind: kind, machine: machine, online: true)
    }
  }

  /// This Mac's hardware UUID, the same whatever its name or key, so a new key isn't taken for another Mac, nor the
  /// client on it for another device. Nil on a phone or tablet, which has only the one app.
  public static var machine: String? {
    #if os(macOS)
      let service = IOServiceGetMatchingService(kIOMainPortDefault, IOServiceMatching("IOPlatformExpertDevice"))
      defer { IOObjectRelease(service) }
      return IORegistryEntryCreateCFProperty(service, "IOPlatformUUID" as CFString, kCFAllocatorDefault, 0)?
        .takeRetainedValue() as? String
    #else
      nil
    #endif
  }

  /// How often, in seconds, a device writes its record again with nothing new in it. Each write wakes the account's other
  /// devices with a push, so far less often than a host's row in the Cloudflare mailbox.
  public static let heartbeat: TimeInterval = 86_400
  /// How long before the newest record one was last written for its device to be gone.
  private static let staleAfter = 7 * heartbeat
  private static let zone = CKRecordZone.ID(zoneName: "Devices")
  private static let subscriptionPrefix = "pinnace.devices"
  private static var subscriptionID: String { "\(subscriptionPrefix).\(Bundle.main.bundleIdentifier ?? "app")" }
  private let database: CKDatabase
  private var zoneReady = false
  private var subscribed = false
  /// This device as it was last listed, so it is written again only when something about it changed or a heartbeat is due.
  private var published: Entry?
  /// When `published` was last written, which the panels show.
  private var publishedAt: Date?
  /// Cached zone state for incremental `recordZoneChanges(inZoneWith:since:)` fetches.
  private var changeToken: CKServerChangeToken?
  /// The devices by their keys, with when CloudKit last took each one's record.
  private var listed: [String: (entry: Entry, seen: Date)] = [:]

  /// `containerIdentifier` has to be among the app's entitlements, or CloudKit ends the app.
  public init(containerIdentifier: String) {
    database = CKContainer(identifier: containerIdentifier).privateCloudDatabase
  }

  /// Posted on a phone when a silent push says the Devices zone changed; see `isDevicesNotification(_:)`.
  public static let devicesChanged = Notification.Name("pinnace.devicesChanged")

  /// Whether a remote notification dictionary came from the Devices zone subscription.
  public nonisolated static func isDevicesNotification(_ userInfo: [AnyHashable: Any]) -> Bool {
    CKNotification(fromRemoteNotificationDictionary: userInfo)?.subscriptionID?.hasPrefix(subscriptionPrefix) == true
  }

  /// Asks CloudKit for a silent push whenever the Devices zone changes, so a phone lists a Mac that comes online while
  /// the app is open, rather than at its next launch or return to the front.
  public func subscribe() async throws {
    let config = CKOperation.Configuration()
    config.qualityOfService = .userInitiated
    try await database.configuredWith(configuration: config) { db in
      try await self.subscribeConfigured(in: db)
    }
  }

  private func subscribeConfigured(in db: CKDatabase) async throws {
    try await ensureZone(in: db)
    guard !subscribed else { return }
    let subscription = CKRecordZoneSubscription(zoneID: Self.zone, subscriptionID: Self.subscriptionID)
    let info = CKSubscription.NotificationInfo()
    info.shouldSendContentAvailable = true
    subscription.notificationInfo = info
    try await db.saveSubscriptions([subscription])
    subscribed = true
  }

  /// Publishes `own` when changed or due and reads the devices on the account, with the changes since the last
  /// `CKServerChangeToken`. Both run at once, so a launch waits for one round trip to CloudKit rather than two. Then
  /// deletes the devices that are gone. Also returns when `own` was last published, which the panels show.
  public func sync(publishing own: Entry) async throws -> (entries: [Entry], publishedAt: Date?) {
    let config = CKOperation.Configuration()
    config.qualityOfService = .userInitiated
    return try await database.configuredWith(configuration: config) { db in
      try await self.syncConfigured(publishing: own, db: db)
    }
  }

  private func syncConfigured(
    publishing own: Entry, db: CKDatabase
  ) async throws -> (entries: [Entry], publishedAt: Date?) {
    async let written: Void = publishIfDue(own, to: db)
    async let read: Void = fetchChanges(from: db)
    _ = try await (written, read)
    // A read that ran before the write may not list it yet.
    listed[own.key, default: (own, .distantPast)].entry = own
    let newest = listed.values.map(\.seen).max() ?? .distantPast
    let gone = listed.filter { key, device in
      let isOwnOldKey = own.machine != nil && device.entry.machine == own.machine && device.entry.role == own.role
      return key != own.key && (isOwnOldKey || device.seen < newest - Self.staleAfter)
    }.map(\.key)
    if !gone.isEmpty {
      gone.forEach { listed[$0] = nil }
      // One that can't be deleted now is read, and deleted, again at the next launch.
      _ = try? await db.modifyRecords(saving: [], deleting: gone.map { CKRecord.ID(recordName: $0, zoneID: Self.zone) })
    }
    return (listed.values.map(\.entry).sorted { $0.key < $1.key }, publishedAt)
  }

  private func publishIfDue(_ own: Entry, to db: CKDatabase) async throws {
    if own == published, let publishedAt, publishedAt + Self.heartbeat > .now { return }
    try await publish(own, to: db)
    published = own
    publishedAt = .now
  }

  private func publish(_ own: Entry, to db: CKDatabase) async throws {
    try await ensureZone(in: db)
    do {
      try await db.saveRecords([Self.makeRecord(for: own)])
    } catch let error as CKError where error.code == .zoneNotFound {
      zoneReady = false
      changeToken = nil
      listed.removeAll()
      try await ensureZone(in: db)
      try await db.saveRecords([Self.makeRecord(for: own)])
    }
  }

  private static func makeRecord(for own: Entry) -> CKRecord {
    let record = CKRecord(recordType: "Device", recordID: CKRecord.ID(recordName: own.key, zoneID: Self.zone))
    record["role"] = own.role.rawValue
    record["name"] = own.name
    record["addresses"] = own.addresses
    record["kind"] = own.kind.tag
    record["machine"] = own.machine
    return record
  }

  private func ensureZone(in db: CKDatabase) async throws {
    guard !zoneReady else { return }
    try await db.saveZones([CKRecordZone(zoneID: Self.zone)])
    zoneReady = true
  }

  private func fetchChanges(from db: CKDatabase) async throws {
    do {
      try await pullZoneChanges(from: db)
    } catch let error as CKError where error.code == .changeTokenExpired {
      changeToken = nil
      listed.removeAll()
      try await pullZoneChanges(from: db)
    } catch let error as CKError where error.code == .zoneNotFound {
      zoneReady = false
      published = nil
      changeToken = nil
      listed.removeAll()
    }
  }

  private func pullZoneChanges(from db: CKDatabase) async throws {
    var token = changeToken
    var moreComing = true
    while moreComing {
      let changes = try await db.recordZoneChanges(inZoneWith: Self.zone, since: token)
      for deletion in changes.deletions {
        listed[deletion.recordID.recordName] = nil
      }
      for (id, result) in changes.modificationResultsByID {
        guard let record = try? result.get().record, let seen = record.modificationDate,
              let role = (record["role"] as? String).flatMap(Role.init),
              let kind = (record["kind"] as? String).flatMap(DeviceKind.init(tag:))
        else { continue }
        let entry = Entry(
          key: id.recordName,
          role: role,
          name: record["name"] as? String ?? "",
          addresses: record["addresses"] as? [String] ?? [],
          kind: kind,
          machine: record["machine"] as? String
        )
        listed[id.recordName] = (entry, seen)
      }
      token = changes.changeToken
      moreComing = changes.moreComing
    }
    changeToken = token
  }
}
