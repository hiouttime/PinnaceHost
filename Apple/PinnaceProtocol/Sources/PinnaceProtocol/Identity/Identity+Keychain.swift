import Foundation

/// The core's key pair and certificate, as the Keychain keeps them.
private struct StoredIdentity: Codable {
  let certificate: Data
  let privateKey: Data
}

extension Identity {
  /// This device's identity, kept under `service` and made the first time. Devices know and trust each other by their
  /// keys alone, so it is nil, and never a new one, when the Keychain refuses it.
  public static func load(service: String) -> Identity? {
    let stored = KeychainItem<StoredIdentity>(service: service).load {
      (try? Identity.generate()).map { StoredIdentity(certificate: $0.certificate(), privateKey: $0.privateKey()) }
    }
    return stored.flatMap { try? Identity.fromDer(certificate: $0.certificate, privateKey: $0.privateKey) }
  }
}
