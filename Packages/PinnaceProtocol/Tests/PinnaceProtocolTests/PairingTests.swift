import Foundation
@testable import PinnaceProtocol
import Testing

private let hostKey = String(repeating: "ab", count: 32)
private let phoneKey = String(repeating: "cd", count: 32)

@Test func codesAreSixDigitsAndDifferByIndex() {
  let secret = Pairing.random()
  let codes = (0..<50).map { Pairing.code(secret: secret, index: UInt64($0)) }
  #expect(codes.allSatisfy { $0.count == 6 && $0.allSatisfy(\.isNumber) })
  #expect(Set(codes).count > 45)
  #expect(Pairing.code(secret: secret, index: 3) == Pairing.code(secret: secret, index: 3))
  #expect(Pairing.formatted("042917") == "042 917")
}

/// Runs `Passkey`'s rounds for the phone's code and the Mac's, each end checking the other's bit, and says whether
/// every round opened.
private func passkeyExchangePasses(phoneCode: String, hostCode: String) -> Bool {
  for round in 0..<Passkey.rounds {
    let phoneNonce = Pairing.random(count: 16)
    let hostNonce = Pairing.random(count: 16)
    let phoneBit = Passkey.bit(round, of: phoneCode)!
    let hostBit = Passkey.bit(round, of: hostCode)!
    let phoneCommitment = Passkey.commitment(
      role: .phone, ownKey: phoneKey, peerKey: hostKey, round: round, nonce: phoneNonce, bit: phoneBit
    )
    let hostCommitment = Passkey.commitment(
      role: .host, ownKey: hostKey, peerKey: phoneKey, round: round, nonce: hostNonce, bit: hostBit
    )
    guard Passkey.opens(
      phoneCommitment, by: .phone, ownKey: hostKey, peerKey: phoneKey, round: round, nonce: phoneNonce, bit: hostBit
    ) else { return false }
    guard Passkey.opens(
      hostCommitment, by: .host, ownKey: phoneKey, peerKey: hostKey, round: round, nonce: hostNonce, bit: phoneBit
    ) else { return false }
  }
  return true
}

@Test func passkeyRoundsPassOnlyWithTheSameCode() {
  #expect(passkeyExchangePasses(phoneCode: "042917", hostCode: "042917"))
  #expect(!passkeyExchangePasses(phoneCode: "042916", hostCode: "042917"))
  #expect(!passkeyExchangePasses(phoneCode: "999999", hostCode: "042917"))
}
