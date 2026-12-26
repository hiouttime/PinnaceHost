import Foundation
@testable import PinnaceProtocol
import Testing

@Test func codesAreSixDigitsAndDifferByIndex() {
  let secret = Pairing.random()
  let codes = (0..<50).map { Pairing.code(secret: secret, index: UInt64($0)) }
  #expect(codes.allSatisfy { $0.count == 6 && $0.allSatisfy(\.isNumber) })
  #expect(Set(codes).count > 45)
  #expect(Pairing.code(secret: secret, index: 3) == Pairing.code(secret: secret, index: 3))
  #expect(Pairing.formatted("042917") == "042 917")
}
