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

@Test func scheduleChangesTheCodeEveryThirtySeconds() {
  let start = Date(timeIntervalSinceReferenceDate: 1_000)
  let secret = Pairing.random()
  let schedule = Pairing.CodeSchedule(secret: secret, now: start)
  let first = schedule.current(at: start)
  #expect(first.code == Pairing.code(secret: secret, index: 0))
  #expect(first.until == start.addingTimeInterval(30))
  #expect(schedule.current(at: start.addingTimeInterval(29)).code == first.code)
  let second = schedule.current(at: start.addingTimeInterval(30))
  #expect(second.code == Pairing.code(secret: secret, index: 1))
  #expect(second.until == start.addingTimeInterval(60))
  #expect(schedule.current(at: start.addingTimeInterval(95)).until == start.addingTimeInterval(120))
}

/// The code the Mac shows is the one an attempt is checked against, including just after the change: a phone that
/// types what is on the Mac's screen must pass, and a code shown before the change must not.
@Test func exchangeChecksTheCodeTheMacShowsJustAfterAChange() {
  let start = Date(timeIntervalSinceReferenceDate: 1_000)
  var schedule = Pairing.CodeSchedule(secret: Data(repeating: 7, count: 32), now: start)
  let previous = schedule.current(at: start).code
  let attempt = start.addingTimeInterval(31)
  let shown = schedule.current(at: attempt).code
  #expect(shown != previous)
  guard case .check(let checked) = schedule.begin(owner: "a", at: attempt) else {
    Issue.record("not started"); return
  }
  #expect(checked == shown)
  #expect(passkeyExchangePasses(phoneCode: shown, hostCode: checked))
  #expect(!passkeyExchangePasses(phoneCode: previous, hostCode: checked))
}

@Test func scheduleTakesOneAttemptASecondAndOneAtATime() {
  let start = Date(timeIntervalSinceReferenceDate: 1_000)
  var schedule = Pairing.CodeSchedule(secret: Pairing.random(), now: start)
  guard case .check = schedule.begin(owner: "a", at: start) else { Issue.record("not started"); return }
  #expect(schedule.begin(owner: "b", at: start.addingTimeInterval(5)) == .tooSoon)
  schedule.fail(owner: "a", at: start.addingTimeInterval(0.2))
  #expect(schedule.begin(owner: "b", at: start.addingTimeInterval(0.5)) == .tooSoon)
  guard case .check = schedule.begin(owner: "b", at: start.addingTimeInterval(1.2)) else {
    Issue.record("not started after a second"); return
  }
}

@Test func scheduleUsesUpEveryCodeItChecks() {
  let start = Date(timeIntervalSinceReferenceDate: 1_000)
  var schedule = Pairing.CodeSchedule(secret: Pairing.random(), now: start)
  let shown = schedule.current(at: start).code
  #expect(schedule.begin(owner: "a", at: start) == .check(code: shown))
  schedule.fail(owner: "a", at: start.addingTimeInterval(0.1))
  let next = schedule.current(at: start.addingTimeInterval(0.1))
  #expect(schedule.index == 1)
  // A fresh code gets its whole time.
  #expect(abs(next.until.timeIntervalSince(start) - 30.1) < 0.001)
  #expect(schedule.begin(owner: "a", at: start.addingTimeInterval(1.5)) == .check(code: next.code))
}

@Test func scheduleClosesAfterFiveFailures() {
  let start = Date(timeIntervalSinceReferenceDate: 1_000)
  var schedule = Pairing.CodeSchedule(secret: Pairing.random(), now: start)
  var exhausted = false
  for attempt in 0..<5 {
    let at = start.addingTimeInterval(Double(attempt) * 2)
    guard case .check = schedule.begin(owner: "x", at: at) else { Issue.record("refused \(attempt)"); return }
    exhausted = schedule.fail(owner: "x", at: at)
  }
  #expect(exhausted)
  #expect(schedule.begin(owner: "y", at: start.addingTimeInterval(60)) == .exhausted)
}

@Test func scheduleCountsAnAttemptThatNeverEnds() {
  let start = Date(timeIntervalSinceReferenceDate: 1_000)
  var schedule = Pairing.CodeSchedule(secret: Pairing.random(), now: start)
  _ = schedule.begin(owner: "a", at: start)
  guard case .check = schedule.begin(owner: "b", at: start.addingTimeInterval(16)) else {
    Issue.record("still blocked"); return
  }
  #expect(schedule.failures == 1)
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
