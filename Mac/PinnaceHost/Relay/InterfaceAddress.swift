import Foundation
import Network

/// An IP address one of this Mac's network interfaces has, with the network it is on.
nonisolated struct InterfaceAddress {
  let interface: String
  let isRunning: Bool
  let ip: any IPAddress
  private let mask: Data

  /// Every address of every interface.
  static var all: [InterfaceAddress] {
    var list: UnsafeMutablePointer<ifaddrs>?
    guard getifaddrs(&list) == 0, let first = list else { return [] }
    defer { freeifaddrs(first) }
    let running = UInt32(IFF_UP | IFF_RUNNING)
    return sequence(first: first) { $0.pointee.ifa_next }.compactMap { entry in
      guard let address = entry.pointee.ifa_addr, let netmask = entry.pointee.ifa_netmask else { return nil }
      let family = Int32(address.pointee.sa_family)
      let ip: (any IPAddress)? = switch family {
      case AF_INET: IPv4Address(bytes(of: address, family: family))
      case AF_INET6: IPv6Address(bytes(of: address, family: family))
      default: nil
      }
      return ip.map {
        InterfaceAddress(
          interface: String(cString: entry.pointee.ifa_name),
          isRunning: entry.pointee.ifa_flags & running == running,
          ip: $0,
          mask: bytes(of: netmask, family: family)
        )
      }
    }
  }

  /// Whether `other`, an address in network order, is on this one's network.
  func sharesNetwork(with other: Data) -> Bool {
    let own = ip.rawValue
    return other.count == own.count && zip(zip(own, other), mask).allSatisfy { pair, mask in (pair.0 ^ pair.1) & mask == 0 }
  }

  /// The address in `socket`. A netmask's ends after its last byte that isn't zero, and may not name its family.
  private static func bytes(of socket: UnsafeMutablePointer<sockaddr>, family: Int32) -> Data {
    let (offset, count) = family == AF_INET6
      ? (MemoryLayout<sockaddr_in6>.offset(of: \.sin6_addr)!, 16)
      : (MemoryLayout<sockaddr_in>.offset(of: \.sin_addr)!, 4)
    let stored = UnsafeRawBufferPointer(start: socket, count: Int(socket.pointee.sa_len))
    return Data((offset..<offset + count).map { $0 < stored.count ? stored[$0] : 0 })
  }
}
