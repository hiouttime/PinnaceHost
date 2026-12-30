import Foundation
import OSLog
import PinnaceCore
import PinnaceHostKit
import PinnaceProtocol

/// Writes the core's records, from answering offers and the ICE and TURN libraries, to the log under "ICE", for
/// attempts that never connect.
nonisolated private final class IceLog: LogSink {
  static let shared = IceLog()

  private let ice = Logger.host("ICE")

  func record(level: String, target: String, message: String) {
    switch level {
    case "ERROR":
      ice.error("\(target, privacy: .public): \(message, privacy: .public)")
    case "WARN":
      ice.warning("\(target, privacy: .public): \(message, privacy: .public)")
    default:
      ice.info("\(target, privacy: .public): \(message, privacy: .public)")
    }
  }
}

/// Answers incoming ICE offers from every signaling channel (iCloud, `RemoteAccess`) the same way,
/// through the core's `SignalResponder`: a phone leaves one offer in each mailbox it shares with this Mac, so the first
/// delivery of an attempt is answered, over the channel it came by, and every later one, from any channel, is ignored.
nonisolated final class AfarResponder: Sendable {
  let core: SignalResponder

  init(answerAttempt: @escaping @Sendable (IceAgent, String, String) async throws -> AnswerOutcome?) {
    setLogSink(sink: IceLog.shared)
    core = SignalResponder(answerer: Answerer(answerAttempt: answerAttempt))
  }

  /// Answers `offer` in the background, sending the answer over `sendAnswer`.
  func answer(
    _ offer: Ice,
    from phone: String,
    via channel: String,
    sendAnswer: @escaping @Sendable (Ice) async throws -> Void
  ) {
    core.answer(offer: offer, phone: phone, via: channel, sender: Sender(sending: sendAnswer))
  }

  /// Answers, as long as the app runs, the offers that devices on this Mac's iCloud account leave for it, whose key is
  /// `deviceKey`.
  func answerICloud(as deviceKey: String) {
    Task {
      NSUbiquitousKeyValueStore.default.synchronize()
      let changes = NotificationCenter.default.notifications(
        named: NSUbiquitousKeyValueStore.didChangeExternallyNotification
      )
      for await change in changes {
        for (client, offer) in ICloudMailbox.offers(in: change, for: deviceKey) {
          answer(offer, from: client, via: "icloud") { answer in
            ICloudMailbox.send(.answer(answer), from: deviceKey, to: client)
          }
        }
      }
    }
  }
}

nonisolated private final class Answerer: AttemptAnswerer {
  let answerAttempt: @Sendable (IceAgent, String, String) async throws -> AnswerOutcome?

  init(answerAttempt: @escaping @Sendable (IceAgent, String, String) async throws -> AnswerOutcome?) {
    self.answerAttempt = answerAttempt
  }

  // The listener throws only for an agent it was already given, which the core never does.
  func answer(agent: IceAgent, ufrag: String, pwd: String) async -> AnswerOutcome? {
    try? await answerAttempt(agent, ufrag, pwd)
  }
}

nonisolated private final class Sender: AnswerSender {
  let sending: @Sendable (Ice) async throws -> Void

  init(sending: @escaping @Sendable (Ice) async throws -> Void) {
    self.sending = sending
  }

  func send(answer: Ice) async throws {
    try await sending(answer)
  }
}
