import Foundation
import Security

/// A value kept in the Keychain as JSON: a generic password under `service` and `account`, on this device alone.
///
/// The Keychain answers over XPC and can take many seconds, as while the phone locks: on the main thread, long enough
/// for iOS to kill an app in the background. So every item goes through one queue: writes without the caller waiting,
/// in order, and loads waiting their turn, which has them see every write made before them.
public struct KeychainItem<Value: Codable>: Sendable {
  public let service: String
  public let account: String

  public init(service: String, account: String = "default") {
    self.service = service
    self.account = account
  }

  public func load() -> Value? {
    keychain.sync {
      var data: CFTypeRef?
      let found = query(service, account).merging([kSecReturnData: true]) { $1 }
      guard SecItemCopyMatching(found as CFDictionary, &data) == errSecSuccess, let data = data as? Data else {
        return nil
      }
      return try? JSONDecoder().decode(Value.self, from: data)
    }
  }

  /// The value kept, or what `make` gives when nothing is yet, kept from now on. Nil when the Keychain won't read the
  /// item or keep the new one: a value that is there but can't be read, as before a phone's first unlock, is never
  /// replaced.
  func load(orMake make: () -> Value?) -> Value? {
    keychain.sync {
      let item = query(service, account)
      var data: CFTypeRef?
      switch SecItemCopyMatching(item.merging([kSecReturnData: true]) { $1 } as CFDictionary, &data) {
      case errSecSuccess:
        return (data as? Data).flatMap { try? JSONDecoder().decode(Value.self, from: $0) }
      case errSecItemNotFound:
        guard let value = make(), let data = try? JSONEncoder().encode(value) else { return nil }
        let added = item.merging(keychainProtection) { $1 }.merging([kSecValueData: data]) { $1 }
        return SecItemAdd(added as CFDictionary, nil) == errSecSuccess ? value : nil
      default:
        return nil
      }
    }
  }

  public func save(_ value: Value) {
    guard let data = try? JSONEncoder().encode(value) else { return }
    // The service and account alone: the item would bring `Value`'s metatype along, which isn't Sendable.
    keychain.async { [service, account] in
      let item = query(service, account)
      let attributes = keychainProtection.merging([kSecValueData: data]) { $1 }
      if SecItemUpdate(item as CFDictionary, attributes as CFDictionary) == errSecSuccess { return }
      SecItemAdd(item.merging(attributes) { $1 } as CFDictionary, nil)
    }
  }

  public func delete() {
    keychain.async { [service, account] in SecItemDelete(query(service, account) as CFDictionary) }
  }
}

/// What keeps an item on this device. A phone's stays out of backups and transfers to another phone, and is there once
/// the phone was unlocked since it started, as a session running in the background needs. A Mac's login keychain has
/// no such classes: it gives an item to this app alone, and asks the person for any other.
var keychainProtection: [CFString: Any] {
  #if os(macOS)
    [:]
  #else
    [kSecAttrAccessible: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly]
  #endif
}

private let keychain = DispatchQueue(label: "pinnace.keychain")

private func query(_ service: String, _ account: String) -> [CFString: Any] {
  [kSecClass: kSecClassGenericPassword, kSecAttrService: service, kSecAttrAccount: account]
}
