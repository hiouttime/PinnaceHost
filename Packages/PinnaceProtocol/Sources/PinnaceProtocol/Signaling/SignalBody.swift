import Foundation

/// A signal's body (v1.md section 11), one JSON object whose `type` says which, traded through any signaling channel
/// (CloudKit, a Cloudflare D1 mailbox, or a hosted service). Both cases carry the same fields.
public enum SignalBody: Sendable, Equatable {
  /// How long an uncollected signal lives in a mailbox before cleanup clears it away, in seconds.
  public static let lifetime = 300

  /// From a client, opening an attempt.
  case offer(Ice)
  /// From the host, answering the offer.
  case answer(Ice)

  /// One end's side of an attempt: the attempt it belongs to, the end's ICE credentials, all its candidates, and its
  /// NAT mapping.
  public struct Ice: Codable, Sendable, Equatable {
    public let attempt: String
    public let ufrag: String
    public let pwd: String
    public let candidates: [String]
    public let nat: Mapping

    public init(attempt: String, ufrag: String, pwd: String, candidates: [String], nat: Mapping) {
      self.attempt = attempt
      self.ufrag = ufrag
      self.pwd = pwd
      self.candidates = candidates
      self.nat = nat
    }
  }

  /// How an end's NAT maps its sockets, as the STUN servers saw it: which end sprays and which probes when one NAT is
  /// symmetric (section 11).
  public enum Mapping: String, Codable, Sendable {
    case independent, dependent, unknown
  }

  /// A new attempt's id: 16 random bytes as lowercase hex.
  public static func newAttempt() -> String {
    var generator = SystemRandomNumberGenerator()
    return (0..<16).map { _ in String(format: "%02x", UInt8.random(in: .min ... .max, using: &generator)) }.joined()
  }
}

extension SignalBody: Codable {
  private enum Kind: String, Codable {
    case offer, answer
  }

  private enum CodingKeys: String, CodingKey {
    case type
  }

  // The fields sit beside `type` in the same object, so each case's struct reads and writes the whole of it.
  public init(from decoder: Decoder) throws {
    let ice = try Ice(from: decoder)
    switch try decoder.container(keyedBy: CodingKeys.self).decode(Kind.self, forKey: .type) {
    case .offer: self = .offer(ice)
    case .answer: self = .answer(ice)
    }
  }

  public func encode(to encoder: Encoder) throws {
    var container = encoder.container(keyedBy: CodingKeys.self)
    switch self {
    case .offer(let ice):
      try container.encode(Kind.offer, forKey: .type)
      try ice.encode(to: encoder)
    case .answer(let ice):
      try container.encode(Kind.answer, forKey: .type)
      try ice.encode(to: encoder)
    }
  }
}

/// One decoded signal delivered to its recipient, carrying the sender's device key and the signal body.
public struct SignalEnvelope: Sendable, Equatable {
  public let sender: String
  public let body: SignalBody

  public init(sender: String, body: SignalBody) {
    self.sender = sender
    self.body = body
  }
}

// The core answers and sends offers in its own records, which carry the same fields.
extension SignalBody.Ice {
  public init(_ ice: Ice) {
    let nat: SignalBody.Mapping = switch ice.nat {
    case .independent: .independent
    case .dependent: .dependent
    case .unknown: .unknown
    }
    self.init(attempt: ice.attempt, ufrag: ice.ufrag, pwd: ice.pwd, candidates: ice.candidates, nat: nat)
  }
}

extension Ice {
  public init(_ ice: SignalBody.Ice) {
    let nat: SignalMapping = switch ice.nat {
    case .independent: .independent
    case .dependent: .dependent
    case .unknown: .unknown
    }
    self.init(attempt: ice.attempt, ufrag: ice.ufrag, pwd: ice.pwd, candidates: ice.candidates, nat: nat)
  }
}
