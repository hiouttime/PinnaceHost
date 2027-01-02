import CloudKit
import Foundation
import Network
import Observation
import os
import PinnaceCore
import PinnaceSigning
#if os(macOS)
  import IOKit
#endif

private let log = Logger(subsystem: Bundle.main.bundleIdentifier ?? "Pinnace", category: "ICloudAccount")

// `DeviceKind` is the Rust core's. A kind is kept in saved devices and trust lists as its number.
extension DeviceKind: @retroactive Codable {
  public init?(tag: String) {
    guard let kind = Self.allCases.first(where: { $0.tag == tag }) else { return nil }
    self = kind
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

/// The devices on the person's iCloud account that run Pinnace, kept in the account's private CloudKit database. Devices
/// listed there trust each other without asking: only the account's owner can write to it, and only apps signed by the
/// team that owns the container can read it.
///
/// Each device writes its record again every `heartbeat`, and any device deletes the records of those that no longer do,
/// as when Pinnace was removed. When a record was last written is CloudKit's own word (`modificationDate`), compared for
/// that only with other records', so a device whose clock is wrong deletes nothing. A Mac whose key changed deletes the
/// records of its old keys at once: only it knows they were its own.
@MainActor @Observable
public final class ICloudAccount {
  public enum Role: String, Codable, Sendable {
    case host, client
  }

  public struct Device: Codable, Hashable, Sendable {
    /// As `Identity.key`.
    public let key: String
    public let role: Role
    public let name: String
    /// Where a Mac answers on its own network, each a name or IP address on the relay's usual port: its local name,
    /// such as `studio.local`, then its IP addresses there. Empty for a client.
    public let addresses: [String]
    public let kind: DeviceKind
    /// As `ICloudAccount.machine`: a Mac's host and client have the same one.
    public let machine: String?

    public init(key: String, role: Role, name: String, addresses: [String], kind: DeviceKind, machine: String?) {
      self.key = key
      self.role = role
      self.name = name
      self.addresses = addresses
      self.kind = kind
      self.machine = machine
    }
  }

  public enum State: Equatable, Sendable {
    /// The app isn't signed for the container, as anyone's own build of the host, or a client someone signed again to
    /// install it themselves.
    case unavailable
    /// Not read yet.
    case looking
    case listed
    /// No one is signed in to iCloud on this device.
    case signedOut
    case failed(reason: String)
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

  /// The account's other devices, without another app on this same machine.
  public private(set) var devices: [Device] {
    didSet { cache?.set(try? JSONEncoder().encode(devices), forKey: Self.cacheKey) }
  }
  public private(set) var state: State
  /// When this device was last listed.
  private var published: Date?

  /// How often, in seconds, a device writes its record again with nothing new in it. Each write wakes the account's other
  /// devices with a push, so far less often than a host's row in the Cloudflare mailbox.
  private static let heartbeat: TimeInterval = 86_400
  /// How long before the newest record one was last written for its device to be gone.
  private static let staleAfter = 7 * heartbeat
  /// The least time between looks, so a run of unknown keys asked about can't keep CloudKit busy.
  private static let gap = Duration.seconds(2)
  private static let cacheKey = "cachedAccountDevices"

  /// Nil while `unavailable`.
  private let zone: CloudKitZone?
  private let cache: UserDefaults?
  /// This device as it is to be listed.
  private let own: () throws -> Device
  /// The zone's records by their devices' keys, as of `token`.
  @ObservationIgnored private var records: [String: CKRecord] = [:]
  @ObservationIgnored private var token: CKServerChangeToken?
  @ObservationIgnored private var running: Task<Void, Never>?
  /// The look that begins once the running one has ended, for everyone who asked meanwhile.
  @ObservationIgnored private var waiting: Task<Void, Never>?
  @ObservationIgnored private var lastLook: ContinuousClock.Instant?
  @ObservationIgnored private var nextLook: Task<Void, Never>?
  @ObservationIgnored private var isStarted = false

  /// A client names the hosts' `container`. A host takes the one it is signed for, as the open-source host names no one's.
  /// `cache` keeps the list for the next launch; a host has none, as the list says whom it trusts.
  public init(
    container: String? = SignedEntitlements.current.cloudContainers.first, cache: UserDefaults? = nil,
    own: @escaping () throws -> Device
  ) {
    self.cache = cache
    self.own = own
    guard let container, SignedEntitlements.current.cloudContainers.contains(container) else {
      zone = nil
      devices = []
      state = .unavailable
      return
    }
    zone = CloudKitZone("Devices", in: container)
    let cached = cache?.data(forKey: Self.cacheKey).flatMap { try? JSONDecoder().decode([Device].self, from: $0) }
    devices = cached ?? []
    state = cached == nil ? .looking : .listed
  }

  /// Lets the account go on the network: looks at it now, whenever the iCloud account or the network changes (a Mac on
  /// another network has new addresses to list) and, on an iPhone or iPad, asks for a push whenever a device changes.
  /// macOS holds an app's CloudKit pushes back for up to half an hour, so a Mac asks for none.
  public func start() async {
    guard let zone, !isStarted else { return }
    isStarted = true
    Task {
      for await _ in NotificationCenter.default.notifications(named: .CKAccountChanged) {
        token = nil
        await sync()
      }
    }
    Task {
      for await path in NWPathMonitor().dropFirst() where path.status == .satisfied { await sync() }
    }
    await sync()
    #if os(iOS)
      try? await zone.subscribe(as: "pinnace.devices.\(Bundle.main.bundleIdentifier ?? "app")")
    #endif
  }

  /// Lists this device as it is now and reads the others, in a look that begins after the call. It is no one caller's
  /// task, so a view going away doesn't cancel it for the others.
  public func sync() async {
    guard isStarted else { return }
    let next = waiting ?? Task { [running] in
      await running?.value
      if let lastLook { try? await Task.sleep(until: lastLook + Self.gap) }
      self.running = waiting
      waiting = nil
      lastLook = .now
      await look()
    }
    waiting = next
    await next.value
  }

  private func look() async {
    guard let zone else { return }
    do {
      let own = try own()
      let changes = try await zone.changes(since: token)
      token = changes.token
      if changes.isWhole { records = [:] }
      changes.deleted.forEach { records[$0] = nil }
      changes.records.forEach { records[$0.recordID.recordName] = $0 }

      let listed = records[own.key]
      if listed.flatMap(Device.init) != own || (listed?.modificationDate ?? .distantPast) + Self.heartbeat < .now {
        records[own.key] = try await zone.save(own.record(id: zone.recordID(own.key)))
      }

      let newest = records.values.compactMap(\.modificationDate).max() ?? .distantPast
      let gone = records.filter { key, record in
        let device = Device(record)
        let isOwnOldKey = own.machine != nil && device?.machine == own.machine && device?.role == own.role
        return key != own.key && (isOwnOldKey || (record.modificationDate ?? newest) < newest - Self.staleAfter)
      }.map(\.key)
      if !gone.isEmpty {
        gone.forEach { records[$0] = nil }
        // One that can't be deleted now is read, and deleted, again at the next launch.
        try? await zone.delete(gone)
      }

      devices = records.values.compactMap(Device.init)
        .filter { $0.key != own.key && (own.machine == nil || $0.machine != own.machine) }
        .sorted { $0.key < $1.key }
      published = records[own.key]?.modificationDate
      state = .listed
      log.info("iCloud lists \(self.devices.count) other devices")
    } catch let error as CKError where error.code == .notAuthenticated {
      records = [:]
      token = nil
      devices = []
      published = nil
      state = .signedOut
    } catch {
      state = .failed(reason: error.localizedDescription)
      log.error("iCloud can't be read: \(String(describing: error), privacy: .public)")
    }
    nextLook?.cancel()
    nextLook = Task {
      // With nothing changing, a device that stays on would otherwise be deleted as gone.
      try? await Task.sleep(for: .seconds(state == .listed ? Self.heartbeat : 60))
      if !Task.isCancelled { await sync() }
    }
  }
}

/// What the hosts and clients say about it.
public extension ICloudAccount {
  /// What being on the account does.
  static var note: LocalizedStringResource { .ICloud.note }

  /// When this device was last listed; nil until it has been.
  var lastUpdate: LocalizedStringResource? {
    published.map { .ICloud.published(time: $0.formatted(date: .abbreviated, time: .shortened)) }
  }

  /// Why the account can't be read; nil once it has been, or while no one is signed in to iCloud.
  var failure: LocalizedStringResource? {
    guard case .failed(let reason) = state else { return nil }
    return .ICloud.unreadable(reason: reason)
  }

  /// `online` is how many of `devices` are, which iCloud doesn't say.
  func status(online: Int) -> ServiceStatus {
    switch state {
    case .looking: .connecting
    case .listed: .connected(devices: online)
    case .unavailable, .signedOut: .off
    case .failed: .failed
    }
  }
}

private extension ICloudAccount.Device {
  init?(_ record: CKRecord) {
    guard let role = (record["role"] as? String).flatMap(ICloudAccount.Role.init),
          let kind = (record["kind"] as? String).flatMap(DeviceKind.init(tag:))
    else { return nil }
    self.init(
      key: record.recordID.recordName,
      role: role,
      name: record["name"] as? String ?? "",
      addresses: record["addresses"] as? [String] ?? [],
      kind: kind,
      machine: record["machine"] as? String
    )
  }

  func record(id: CKRecord.ID) -> CKRecord {
    let record = CKRecord(recordType: "Device", recordID: id)
    record["role"] = role.rawValue
    record["name"] = name
    record["addresses"] = addresses
    record["kind"] = kind.tag
    record["machine"] = machine
    return record
  }
}
