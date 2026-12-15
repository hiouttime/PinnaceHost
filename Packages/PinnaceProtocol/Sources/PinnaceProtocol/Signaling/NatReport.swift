import Foundation
import PinnaceCore

/// How this device's network treats the UDP that reaching it from afar punches with, as the core's `probeNat` finds it
/// (v1.md section 11), in the words the host and the app show it in.
extension NatKind {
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
