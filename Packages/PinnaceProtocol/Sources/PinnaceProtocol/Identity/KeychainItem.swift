import Foundation
import Security

/// A value kept as a generic password in the Keychain, as JSON.
public struct KeychainItem<Value: Codable>: Sendable {
  public let service: String

  public init(service: String) {
    self.service = service
  }

  public func load() -> Value? {
    var data: CFTypeRef?
    guard SecItemCopyMatching(query.merging([kSecReturnData: true]) { $1 } as CFDictionary, &data) == errSecSuccess,
          let data = data as? Data
    else { return nil }
    return try? JSONDecoder().decode(Value.self, from: data)
  }

  @discardableResult public func save(_ value: Value) -> Bool {
    guard let data = try? JSONEncoder().encode(value) else { return false }
    if SecItemUpdate(query as CFDictionary, [kSecValueData: data] as CFDictionary) == errSecSuccess { return true }
    return SecItemAdd(query.merging([kSecValueData: data]) { $1 } as CFDictionary, nil) == errSecSuccess
  }

  public func delete() {
    SecItemDelete(query as CFDictionary)
  }

  private var query: [CFString: Any] {
    [kSecClass: kSecClassGenericPassword, kSecAttrService: service, kSecAttrAccount: "default"]
  }
}
