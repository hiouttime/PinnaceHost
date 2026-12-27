import Foundation
import Testing
@testable import PinnaceProtocol

struct SignalingTests {
  @Test func stunServersIncludeThreeDistinctProviders() {
    #expect(stunEntry().urls.count == 3)
    #expect(stunEntry().username == nil)
    #expect(stunEntry().credential == nil)
  }

  @Test func cloudKitMailboxPushWakesWaiter() async {
    let seen = CloudKitMailbox.pushCount
    let waiter = Task {
      let started = ContinuousClock.now
      await CloudKitMailbox.waitForPush(after: seen, upTo: .seconds(10))
      return ContinuousClock.now - started
    }
    try? await Task.sleep(for: .milliseconds(20))
    CloudKitMailbox.postPush()
    #expect(await waiter.value < .seconds(5))
  }

  @Test func cloudKitMailboxPushBeforeWaitIsNotMissed() async {
    let seen = CloudKitMailbox.pushCount
    CloudKitMailbox.postPush()
    let started = ContinuousClock.now
    await CloudKitMailbox.waitForPush(after: seen, upTo: .seconds(10))
    #expect(ContinuousClock.now - started < .seconds(5))
  }

  @Test func offerRoundTrips() throws {
    let offer = SignalBody.offer(Ice(
      attempt: "00112233445566778899aabbccddeeff", ufrag: "abcd", pwd: "p",
      candidates: ["candidate:1 1 udp 2130706431 192.168.1.20 61234 typ host"], nat: .dependent
    ))
    let json = try JSONSerialization.jsonObject(with: Data(encodeSignal(body: offer).utf8)) as? [String: Any]
    #expect(json?["type"] as? String == "offer")
    #expect(Set(json?.keys.map { $0 } ?? []) == ["type", "attempt", "ufrag", "pwd", "candidates", "nat"])
    #expect(json?["nat"] as? String == "dependent")
    #expect(decodeSignal(json: encodeSignal(body: offer)) == offer)
  }
}
