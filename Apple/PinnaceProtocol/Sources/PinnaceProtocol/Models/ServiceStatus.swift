import Foundation

/// Where a service devices find each other by (iCloud, Tailscale, Cloudflare) stands, in the one line under its name,
/// the same on every host and client. The step it is at and what went wrong are told where the row opens.
public enum ServiceStatus {
  case off
  /// Signing in, setting up, or looking for the first time.
  case connecting
  /// On, with how many of the devices that come by it are online.
  case connected(devices: Int)
  case reconnecting
  case failed

  public var text: LocalizedStringResource {
    switch self {
    case .off: .ServiceStatus.notConnected
    case .connecting: .ServiceStatus.connecting
    case .connected(0): .ServiceStatus.connected
    case .connected(let devices): .ServiceStatus.devicesOnline(count: devices)
    case .reconnecting: .ServiceStatus.reconnecting
    case .failed: .ServiceStatus.error
    }
  }

  /// Whether the service's icon is in colour.
  public var isLit: Bool {
    switch self {
    case .connecting, .connected: true
    case .off, .reconnecting, .failed: false
    }
  }

  public var warns: Bool {
    switch self {
    case .reconnecting, .failed: true
    case .off, .connecting, .connected: false
    }
  }
}
