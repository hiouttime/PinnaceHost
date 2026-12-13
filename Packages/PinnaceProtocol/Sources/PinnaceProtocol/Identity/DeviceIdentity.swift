import CryptoKit
import Foundation
import Security

/// This device's P-256 key pair, kept in the Keychain, and the self-signed certificate TLS presents it in. Devices
/// know and trust each other by their keys alone, so nothing in the certificate matters besides the key.
public struct DeviceIdentity: @unchecked Sendable {
  public let identity: SecIdentity
  /// How other devices name and trust this one; see `key(of:)`.
  public let key: String

  /// The identity kept under `tag`, made the first time. Nil when the Keychain refuses it.
  public static func load(tag: String) -> DeviceIdentity? {
    let tagData = Data(tag.utf8)
    if let stored = storedIdentity(tag: tagData) { return stored }
    // A key left without its certificate, as by a launch that ended halfway, is replaced.
    SecItemDelete([kSecClass: kSecClassKey, kSecAttrApplicationTag: tagData] as CFDictionary)
    guard let privateKey = SecKeyCreateRandomKey([
      kSecAttrKeyType: kSecAttrKeyTypeECSECPrimeRandom,
      kSecAttrKeySizeInBits: 256,
      kSecPrivateKeyAttrs: [
        kSecAttrIsPermanent: true, kSecAttrApplicationTag: tagData, kSecAttrLabel: tag,
      ].merging(keychainProtection) { $1 },
    ] as CFDictionary, nil),
      let publicKey = SecKeyCopyPublicKey(privateKey).flatMap({ SecKeyCopyExternalRepresentation($0, nil) }) as Data?,
      let certificate = selfSignedCertificate(publicKey: publicKey, signedBy: privateKey)
    else { return nil }
    SecItemAdd([kSecClass: kSecClassCertificate, kSecValueRef: certificate, kSecAttrLabel: tag] as CFDictionary, nil)
    return storedIdentity(tag: tagData)
  }

  /// The certificate and the private key as the Rust core's `Identity` takes them: the certificate as DER, and the key
  /// as PKCS #8 DER. The Keychain gives the key out as `0x04 || X || Y || K`, which PKCS #8 wraps. Nil if the Keychain
  /// won't give the key out.
  public var transportDER: (certificate: Data, privateKey: Data)? {
    var certificate: SecCertificate?
    var privateKey: SecKey?
    guard SecIdentityCopyCertificate(identity, &certificate) == errSecSuccess,
          SecIdentityCopyPrivateKey(identity, &privateKey) == errSecSuccess,
          let certificate, let privateKey,
          let point = SecKeyCopyExternalRepresentation(privateKey, nil) as Data?,
          point.count == 97, point.first == 0x04
    else { return nil }
    let scalar = Array(point[65...])
    let ecPrivateKey = Self.sequence(
      Self.der(0x02, [1]), Self.der(0x04, scalar), Self.der(0xA1, Self.der(0x03, [0] + Array(point[0..<65])))
    )
    let privateKeyInfo = Self.sequence(
      Self.der(0x02, [0]),
      // id-ecPublicKey, prime256v1
      Self.sequence([0x06, 0x07, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01], [0x06, 0x08, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07]),
      Self.der(0x04, ecPrivateKey)
    )
    return (SecCertificateCopyData(certificate) as Data, Data(privateKeyInfo))
  }

  /// The key in `certificate`: the SHA-256 of its public key, in hex. Nil unless that is a P-256 key, whose form is
  /// the 65-byte uncompressed point, so every device is known by one kind of key.
  public static func key(of certificate: SecCertificate) -> String? {
    guard let publicKey = SecCertificateCopyKey(certificate).flatMap({ SecKeyCopyExternalRepresentation($0, nil) }) as Data?,
          publicKey.count == 65, publicKey.first == 0x04
    else { return nil }
    return SHA256.hash(data: publicKey).map { String(format: "%02x", $0) }.joined()
  }

  /// The Keychain pairs each certificate with the private key it holds for the same public key, as an identity. An
  /// identity query ignores the key's tag on macOS, so the identity is picked out by the public key of the tagged key.
  private static func storedIdentity(tag: Data) -> DeviceIdentity? {
    var privateKey: CFTypeRef?
    guard SecItemCopyMatching([
      kSecClass: kSecClassKey, kSecAttrApplicationTag: tag, kSecAttrKeyClass: kSecAttrKeyClassPrivate, kSecReturnRef: true,
    ] as CFDictionary, &privateKey) == errSecSuccess,
      let publicKey = SecKeyCopyPublicKey(privateKey as! SecKey).flatMap({ SecKeyCopyExternalRepresentation($0, nil) }) as Data?
    else { return nil }
    let key = SHA256.hash(data: publicKey).map { String(format: "%02x", $0) }.joined()
    var identities: CFTypeRef?
    SecItemCopyMatching(
      [kSecClass: kSecClassIdentity, kSecMatchLimit: kSecMatchLimitAll, kSecReturnRef: true] as CFDictionary, &identities
    )
    let identity = (identities as? [SecIdentity])?.first { identity in
      var certificate: SecCertificate?
      SecIdentityCopyCertificate(identity, &certificate)
      return certificate.flatMap(Self.key(of:)) == key
    }
    return identity.map { DeviceIdentity(identity: $0, key: key) }
  }

  /// A minimal X.509 v3 certificate for `publicKey`, an uncompressed P-256 point, signed by its own private key.
  private static func selfSignedCertificate(publicKey: Data, signedBy privateKey: SecKey) -> SecCertificate? {
    let ecdsaWithSHA256 = sequence([0x06, 0x08, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 0x03, 0x02])
    let name = sequence(der(0x31, sequence([0x06, 0x03, 0x55, 0x04, 0x03], der(0x0C, Array("Pinnace".utf8)))))
    let subjectPublicKeyInfo = sequence(
      // id-ecPublicKey, prime256v1
      sequence([0x06, 0x07, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01], [0x06, 0x08, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07]),
      der(0x03, [0] + publicKey)
    )
    let toBeSigned = sequence(
      der(0xA0, der(0x02, [2])),
      // A positive serial: the leading byte keeps the sign bit clear.
      der(0x02, [0x01] + (0..<8).map { _ in UInt8.random(in: 0...255) }),
      ecdsaWithSHA256,
      name,
      sequence(der(0x17, Array("250101000000Z".utf8)), der(0x17, Array("491231235959Z".utf8))),
      name,
      subjectPublicKeyInfo
    )
    guard let signature = SecKeyCreateSignature(
      privateKey, .ecdsaSignatureMessageX962SHA256, Data(toBeSigned) as CFData, nil
    ) as Data? else { return nil }
    let certificate = sequence(toBeSigned, ecdsaWithSHA256, der(0x03, [0] + signature))
    return SecCertificateCreateWithData(nil, Data(certificate) as CFData)
  }

  private static func der(_ tag: UInt8, _ content: [UInt8]) -> [UInt8] {
    let count = content.count
    let length: [UInt8] = count < 128 ? [UInt8(count)]
      : count < 256 ? [0x81, UInt8(count)]
      : [0x82, UInt8(count >> 8), UInt8(count & 0xff)]
    return [tag] + length + content
  }

  private static func sequence(_ parts: [UInt8]...) -> [UInt8] {
    der(0x30, parts.flatMap { $0 })
  }
}
