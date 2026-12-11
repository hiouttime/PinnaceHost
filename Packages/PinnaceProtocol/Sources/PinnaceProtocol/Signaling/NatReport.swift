import Foundation
import Network
import PinnaceCore

/// How this device's network treats the UDP that reaching it from afar punches with, found by the same gathering an
/// attempt starts with (v1.md section 11), for the host and the app to show as a diagnosis.
public struct NatReport: Sendable, Equatable {
  public enum Kind: Sendable, Equatable {
    /// The device has a public address of its own: there is no NAT to punch through.
    case open
    /// Every STUN server saw the same mapping (endpoint-independent): punching works with almost any other side.
    case cone
    /// Each server saw a different mapping (endpoint-dependent): punching works only when the other side is a cone.
    case symmetric
    /// One server answered, too few to tell the mapping.
    case unknown
    /// No server answered: UDP out is blocked, or there is no internet. Only relays get through.
    case blocked
  }

  public let kind: Kind
  /// The public IP the STUN servers saw; nil when none answered.
  public let publicIP: String?
  /// Whether the device has a global IPv6 address, which reaches another such address with no NAT in the way.
  public let hasIPv6: Bool

  /// Maps the NAT with the public STUN servers, in a few seconds at most.
  public static func probe() async throws -> NatReport {
    let agent = try await IceAgent.gather(
      servers: StunServers.defaults.map { IceServer(url: $0, username: "", credential: "") }
    )
    defer { agent.cancel() }
    // The core's lines: `candidate:<foundation> <component> udp <priority> <address> <port> typ <type> …`.
    let candidates = try await agent.candidates().map { $0.split(separator: " ").map(String.init) }.filter { $0.count > 7 }
    let mapping = try await agent.mapping()
    let hosts = candidates.filter { $0[7] == "host" }.map { $0[4] }
    let hasIPv6 = hosts.contains { address in
      // 2000::/3, the global unicast range: not link-local, unique-local or loopback.
      IPv6Address(address)?.rawValue.first.map { $0 & 0xE0 == 0x20 } ?? false
    }
    guard let reflexive = candidates.first(where: { $0[7] == "srflx" }) else {
      return NatReport(kind: .blocked, publicIP: nil, hasIPv6: hasIPv6)
    }
    let kind: Kind = switch mapping {
    case _ where hosts.contains(reflexive[4]): .open
    case .independent: .cone
    case .dependent: .symmetric
    case .unknown: .unknown
    }
    return NatReport(kind: kind, publicIP: reflexive[4], hasIPv6: hasIPv6)
  }
}

extension NatReport.Kind {
  public var title: LocalizedStringResource {
    switch self {
    case .open: .Diagnostics.natOpen
    case .cone: .Diagnostics.natCone
    case .symmetric: .Diagnostics.natSymmetric
    case .unknown: .Diagnostics.natUnknown
    case .blocked: .Diagnostics.natBlocked
    }
  }

  /// What the kind means for connecting from afar.
  public var detail: LocalizedStringResource {
    switch self {
    case .open: .Diagnostics.natOpenDetail
    case .cone: .Diagnostics.natConeDetail
    case .symmetric: .Diagnostics.natSymmetricDetail
    case .unknown: .Diagnostics.natUnknownDetail
    case .blocked: .Diagnostics.natBlockedDetail
    }
  }

  /// Whether punching from here is hard or impossible.
  public var warns: Bool {
    self == .symmetric || self == .blocked
  }
}
