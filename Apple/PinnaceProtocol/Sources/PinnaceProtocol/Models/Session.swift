import Foundation
import PinnaceCore

// What a session is made of (`HostInfo`, `SessionOptions`, `StreamQuality`, `ReceiverReport` and the rest) is the
// Rust core's.

extension HostPlatform {
  /// How a phone shows a host on this platform.
  public var deviceKind: DeviceKind {
    self == .macos ? .mac : .pc
  }
}
