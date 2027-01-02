import CryptoKit
import Foundation
import os
import PinnaceCore
import PinnaceHostKit
import PinnaceProtocol
import Security

private nonisolated let log = Logger.host("SealedVault")

/// Keeps the host's files in the defaults, each with this Mac's seal. Anything that runs as this user can write the
/// defaults, and a phone listed there connects without the password and operates the Mac with what this app is allowed,
/// so a file counts only with an HMAC under a key from the keychain, which other apps can't read. One without it is
/// dropped: its phones pair again.
nonisolated final class SealedVault: HostVault {
  func read(name: String) -> Data? {
    guard let data = UserDefaults.standard.data(forKey: name) else { return nil }
    guard let seal = UserDefaults.standard.data(forKey: name + ".seal"), let key = Self.sealingKey(),
          HMAC<SHA256>.isValidAuthenticationCode(seal, authenticating: data, using: key)
    else {
      log.error("\(name, privacy: .public) doesn't carry this Mac's seal; ignoring it")
      return nil
    }
    return data
  }

  func write(name: String, bytes: Data) -> Bool {
    guard let key = Self.sealingKey() else { return false }
    UserDefaults.standard.set(bytes, forKey: name)
    UserDefaults.standard.set(Data(HMAC<SHA256>.authenticationCode(for: bytes, using: key)), forKey: name + ".seal")
    return true
  }

  /// The key the files are sealed with, kept in the keychain and made the first time.
  private static func sealingKey() -> SymmetricKey? {
    let item: [CFString: Any] = [
      kSecClass: kSecClassGenericPassword,
      kSecAttrService: (Bundle.main.bundleIdentifier ?? "PinnaceHost") + ".approved",
      kSecAttrAccount: "seal",
    ]
    var found: CFTypeRef?
    let status = SecItemCopyMatching(item.merging([kSecReturnData: true]) { $1 } as CFDictionary, &found)
    if status == errSecSuccess, let data = found as? Data { return SymmetricKey(data: data) }
    // Only a key that isn't there is made anew: one the keychain holds but won't give now still seals the files.
    guard status == errSecItemNotFound else { return nil }
    let fresh = SymmetricKey(size: .bits256)
    let bytes = fresh.withUnsafeBytes { Data($0) }
    return SecItemAdd(item.merging([kSecValueData: bytes]) { $1 } as CFDictionary, nil) == errSecSuccess ? fresh : nil
  }
}
