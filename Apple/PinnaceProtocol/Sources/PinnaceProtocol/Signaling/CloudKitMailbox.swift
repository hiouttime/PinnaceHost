import CloudKit
import Foundation
import Synchronization

/// One signal delivered to its recipient, with the sender's device key.
public struct SignalEnvelope: Sendable {
  public let sender: String
  public let body: SignalBody
}

/// Trades ICE offers and answers between devices on the same iCloud account, in a zone of the account's private
/// CloudKit database. Silent push notifications (`CKRecordZoneSubscription`) wake the recipient as soon as a signal is
/// saved; a recipient that still polls, in case a push is lost, reads only the zone's changes since its last read.
public actor CloudKitMailbox {
  private static let subscriptionPrefix = "pinnace.signals"
  public nonisolated static var subscriptionID: String {
    "\(subscriptionPrefix).\(Bundle.main.bundleIdentifier ?? "app")"
  }

  private static let zone = CKRecordZone.ID(zoneName: "Signals")
  private static let recordType = "Signal"

  private let database: CKDatabase
  private var zoneReady = false
  private var subscribed = false
  /// Where the last read of the zone ended, so the next reads only what changed since: a poll that finds nothing new
  /// costs one small request. Nil before the first read and every `fullReadInterval`, when the whole zone is read so
  /// signals nobody took are cleared away.
  private var changeToken: CKServerChangeToken?
  private var lastFullRead: ContinuousClock.Instant?
  private static let fullReadInterval = Duration.seconds(600)

  public init(containerIdentifier: String) {
    database = CKContainer(identifier: containerIdentifier).privateCloudDatabase
  }

  /// Ensures the signals zone exists and subscribes this device to silent APNs pushes whenever a signal is written.
  public func subscribe() async throws {
    try await withSignalingQoS { db in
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

  /// Leaves `body` in the private database for `recipient`, both ends named by their device keys.
  public func send(_ body: SignalBody, from sender: String, to recipient: String) async throws {
    let encodedBody = encodeSignal(body: body)
    try await withSignalingQoS { db in
      try await self.sendConfigured(encodedBody, from: sender, to: recipient, in: db)
    }
  }

  private func sendConfigured(_ encodedBody: String, from sender: String, to recipient: String, in db: CKDatabase) async throws {
    try await ensureZone(in: db)
    let makeRecord = {
      let record = CKRecord(
        recordType: Self.recordType,
        recordID: CKRecord.ID(recordName: UUID().uuidString, zoneID: Self.zone)
      )
      record["recipient"] = recipient
      record["sender"] = sender
      record["body"] = encodedBody
      return record
    }
    do {
      try await db.saveRecords([makeRecord()])
    } catch let error as CKError where error.code == .zoneNotFound {
      zoneReady = false
      try await ensureZone(in: db)
      try await db.saveRecords([makeRecord()])
    }
  }

  /// Reads and removes signals waiting for `recipient`, oldest first, and clears away any signal older than
  /// `signalLifetime` that nobody came for. Because consumed and expired signals are deleted at once, the zone
  /// holds at most a handful of live records and needs no CloudKit query index. Reads only the changes since the last
  /// call, but the whole zone every `fullReadInterval`.
  public func takeSignals(for recipient: String) async throws -> [SignalEnvelope] {
    try await withSignalingQoS { db in
      try await self.takeSignalsConfigured(for: recipient, in: db)
    }
  }

  private func takeSignalsConfigured(for recipient: String, in db: CKDatabase) async throws -> [SignalEnvelope] {
    let cutoff = Date.now.addingTimeInterval(-TimeInterval(signalLifetime()))
    var matched: [(created: Date, id: String, envelope: SignalEnvelope)] = []
    var obsolete: [CKRecord.ID] = []
    if lastFullRead.map({ ContinuousClock.now - $0 >= Self.fullReadInterval }) ?? true {
      changeToken = nil
    }
    if changeToken == nil { lastFullRead = .now }
    var token = changeToken
    var moreComing = true
    do {
      while moreComing {
        let changes = try await db.recordZoneChanges(inZoneWith: Self.zone, since: token)
        for (id, result) in changes.modificationResultsByID {
          guard let record = try? result.get().record, record.recordType == Self.recordType else { continue }
          let created = record.creationDate ?? .distantPast
          if created < cutoff {
            obsolete.append(id)
            continue
          }
          guard record["recipient"] as? String == recipient else { continue }
          obsolete.append(id)
          guard let sender = record["sender"] as? String,
                let raw = record["body"] as? String,
                let body = decodeSignal(json: raw)
          else { continue }
          matched.append((created, id.recordName, SignalEnvelope(sender: sender, body: body)))
        }
        token = changes.changeToken
        moreComing = changes.moreComing
      }
      changeToken = token
    } catch let error as CKError where error.code == .zoneNotFound {
      zoneReady = false
      changeToken = nil
      return []
    } catch let error as CKError where error.code == .changeTokenExpired {
      changeToken = nil
      return try await takeSignalsConfigured(for: recipient, in: db)
    }
    if !obsolete.isEmpty {
      _ = try? await db.modifyRecords(saving: [], deleting: obsolete)
    }
    return matched
      .sorted { ($0.created, $0.id) < ($1.created, $1.id) }
      .map(\.envelope)
  }

  private func ensureZone(in db: CKDatabase) async throws {
    guard !zoneReady else { return }
    try await db.saveZones([CKRecordZone(zoneID: Self.zone)])
    zoneReady = true
  }

  /// Runs real-time signaling requests at `.userInitiated` QoS instead of CloudKit's default discretionary scheduling.
  private func withSignalingQoS<T: Sendable>(_ body: @Sendable (CKDatabase) async throws -> T) async throws -> T {
    let config = CKOperation.Configuration()
    config.qualityOfService = .userInitiated
    return try await database.configuredWith(configuration: config, body: body)
  }

  // MARK: Push notifications

  private struct Pushes {
    var count: UInt64 = 0
    var waiters: [UUID: CheckedContinuation<Void, Never>] = [:]
  }

  private static let pushes = Mutex(Pushes())

  /// Whether a remote notification dictionary came from the signals zone subscription.
  public nonisolated static func isSignalNotification(_ userInfo: [AnyHashable: Any]) -> Bool {
    CKNotification(fromRemoteNotificationDictionary: userInfo)?.subscriptionID?.hasPrefix(subscriptionPrefix) == true
  }

  /// How many signal pushes arrived so far. Read it before taking signals and pass it to `waitForPush(after:upTo:)`:
  /// a push that lands while the signals are being read then ends the wait at once instead of being missed.
  public nonisolated static var pushCount: UInt64 {
    pushes.withLock { $0.count }
  }

  /// Counts a silent notification APNs delivered for the signals zone, and wakes every `waitForPush`.
  public nonisolated static func postPush() {
    let waiters = pushes.withLock { state in
      state.count &+= 1
      defer { state.waiters = [:] }
      return Array(state.waiters.values)
    }
    waiters.forEach { $0.resume() }
  }

  /// Returns once more than `count` pushes have arrived (see `pushCount`), `timeout` has passed, or the task is
  /// cancelled, whichever is first.
  public nonisolated static func waitForPush(after count: UInt64, upTo timeout: Duration) async {
    await withTaskGroup(of: Void.self) { group in
      group.addTask { await waitForPush(after: count) }
      group.addTask { try? await Task.sleep(for: timeout) }
      await group.next()
      group.cancelAll()
    }
  }

  private nonisolated static func waitForPush(after count: UInt64) async {
    let id = UUID()
    await withTaskCancellationHandler {
      await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
        let resumeNow = pushes.withLock { state in
          guard state.count == count, !Task.isCancelled else { return true }
          state.waiters[id] = continuation
          return false
        }
        if resumeNow { continuation.resume() }
      }
    } onCancel: {
      pushes.withLock { $0.waiters.removeValue(forKey: id) }?.resume()
    }
  }
}
