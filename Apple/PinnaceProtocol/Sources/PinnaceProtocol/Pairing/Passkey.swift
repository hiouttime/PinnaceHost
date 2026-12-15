import Foundation
import PinnaceCore

/// Proves that both ends hold the same six-digit code without sending it, as Bluetooth LE Secure Connections passkey
/// entry does, with SHA-256 commitments over both TLS keys in place of its AES-CMAC over both public keys.
///
/// For each of the code's 20 bits, lowest first: the phone commits to its bit (`ControlRequest.passkeyCommit`), the Mac
/// commits to its own (`ControlResponse.passkeyCommit`), the phone reveals its random value and the Mac checks the
/// phone's commitment against its own bit, then the Mac reveals and the phone checks. Neither end reveals before the
/// other has committed, so a device in between, which can't know a bit before an end reveals it, has to guess it,
/// and is found out the first time it guesses wrong.
///
/// One code must never be checked twice, or a device in between could learn a few more of its bits each time: the Mac
/// uses each code up after one attempt (see the core's `PairingGate`), and a phone that caught the other end out
/// won't use that code again.
public enum Passkey {
  public static let rounds = 20
  /// How long the random value in a commitment is, and the commitment itself.
  public static let nonceLength = 16
  public static let commitmentLength = 32

  /// Bit `round` of `code`, lowest first; nil for anything but six digits.
  public static func bit(_ round: Int, of code: String) -> UInt8? {
    passkeyBit(round: UInt8(round), code: code)
  }

  /// One end's commitment to its bit for `round`, with `ownKey` and `peerKey` as that end sees them.
  public static func commitment(
    role: PasskeyRole, ownKey: String, peerKey: String, round: Int, nonce: Data, bit: UInt8
  ) -> Data {
    passkeyCommitment(role: role, ownKey: ownKey, peerKey: peerKey, round: UInt8(round), nonce: nonce, bit: bit)
  }

  /// Whether the other end's `nonce` opens its `commitment` to `bit`. `ownKey` and `peerKey` are as this end sees them,
  /// and `role` is the other end's. A commitment or a nonce of another length than theirs opens nothing.
  public static func opens(
    _ commitment: Data, by role: PasskeyRole, ownKey: String, peerKey: String, round: Int, nonce: Data, bit: UInt8
  ) -> Bool {
    passkeyOpens(
      commitment: commitment, by: role, ownKey: ownKey, peerKey: peerKey, round: UInt8(round), nonce: nonce, bit: bit
    )
  }
}
