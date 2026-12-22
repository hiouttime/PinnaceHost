import Foundation
import PinnaceCore

// What a session is made of (`HostInfo`, `SessionOptions`, `StreamQuality`, `ReceiverReport` and the rest) is the
// Rust core's.

extension HostPlatform {
  /// How a client shows a host on this platform.
  public var deviceKind: DeviceKind {
    switch self {
    case .macos: .mac
    case .android: .android
    case .windows, .linux: .pc
    }
  }
}
