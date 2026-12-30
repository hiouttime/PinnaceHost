import CloudKit

/// One zone of the account's private CloudKit database, made when it is first read. Requests run at `.userInitiated`, as
/// someone is waiting for them; CloudKit puts others off for as long as it likes.
struct CloudKitZone {
  struct Changes: Sendable {
    var records: [CKRecord] = []
    /// The names of the deleted records.
    var deleted: [String] = []
    /// Where to read on from the next time; nil when the zone was just made.
    var token: CKServerChangeToken?
    /// These are all the zone's records, in place of any read before.
    var isWhole: Bool
  }

  private let database: CKDatabase
  private let id: CKRecordZone.ID

  /// `container` has to be among the app's entitlements, or CloudKit ends the app.
  init(_ name: String, in container: String) {
    database = CKContainer(identifier: container).privateCloudDatabase
    id = CKRecordZone.ID(zoneName: name)
  }

  func recordID(_ name: String) -> CKRecord.ID {
    CKRecord.ID(recordName: name, zoneID: id)
  }

  /// Writes `record` over any of the same name, and returns it as iCloud keeps it.
  func save(_ record: CKRecord) async throws -> CKRecord {
    let results = try await prompt {
      try await $0.modifyRecords(saving: [record], deleting: [], savePolicy: .allKeys).saveResults
    }
    // CloudKit reports a record it refused only here.
    return try results[record.recordID]!.get()
  }

  func delete(_ names: [String]) async throws {
    _ = try await prompt { try await $0.modifyRecords(saving: [], deleting: names.map(recordID)) }
  }

  /// What changed since `token`, or everything when it is nil or too old.
  func changes(since token: CKServerChangeToken?) async throws -> Changes {
    do {
      return try await prompt { db in
        var changes = Changes(token: token, isWhole: token == nil)
        var moreComing = true
        while moreComing {
          let page = try await db.recordZoneChanges(inZoneWith: id, since: changes.token)
          changes.records += page.modificationResultsByID.values.compactMap { try? $0.get().record }
          changes.deleted += page.deletions.map(\.recordID.recordName)
          changes.token = page.changeToken
          moreComing = page.moreComing
        }
        return changes
      }
    } catch let error as CKError where error.code == .changeTokenExpired {
      return try await changes(since: nil)
    } catch let error as CKError where error.code == .zoneNotFound || error.code == .userDeletedZone {
      // Never made, or deleted with the app's data in iCloud settings.
      _ = try await prompt { try await $0.save(CKRecordZone(zoneID: id)) }
      return Changes(isWhole: true)
    }
  }

  /// Asks for a silent push to this app whenever another device changes the zone, which has to exist.
  func subscribe(as name: String) async throws {
    let subscription = CKRecordZoneSubscription(zoneID: id, subscriptionID: name)
    let info = CKSubscription.NotificationInfo()
    info.shouldSendContentAvailable = true
    subscription.notificationInfo = info
    _ = try await prompt { try await $0.save(subscription) }
  }

  private func prompt<T: Sendable>(_ body: @Sendable (CKDatabase) async throws -> T) async throws -> T {
    let configuration = CKOperation.Configuration()
    configuration.qualityOfService = .userInitiated
    return try await database.configuredWith(configuration: configuration, body: body)
  }
}
