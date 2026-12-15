import Foundation
import Network
import os
import PinnaceCore
import PinnaceHostKit

private nonisolated let log = Logger.host("CableFirst")

/// While a cable and the Wi-Fi put this Mac on one network, a phone there finds it at both, keeps whichever way
/// answered first, and over the Wi-Fi gets its video late. So the listener ignores the Wi-Fi's addresses for as long as
/// that lasts, and phones keep to the cable.
enum CableFirst {
  /// Runs until cancelled.
  static func keep(_ listener: Listener) async {
    var ignored: [String] = []
    for await interfaces in changes() {
      let addresses = interfaceAddresses()
      let cable = interfaces.filter { $0.type == .wiredEthernet }.flatMap { addresses[$0.name] ?? [] }
      let shadowed = interfaces.filter { $0.type == .wifi }
        .map { addresses[$0.name] ?? [] }
        .filter { wifi in wifi.contains { address in cable.contains(where: address.sharesNetwork) } }
        .flatMap { $0.map { "\($0.ip)" } }
        .sorted()
      guard shadowed != ignored else { continue }
      ignored = shadowed
      listener.ignore(addresses: shadowed)
      log.info("Ignoring the \(shadowed.count, privacy: .public) Wi-Fi addresses on the cable's network")
    }
  }

  /// One of an interface's addresses, with its netmask.
  private struct Address {
    var ip: any IPAddress
    var mask: [UInt8]

    /// Whether `other` is on this address's network. Every interface has a link-local one, so those don't count.
    func sharesNetwork(with other: Address) -> Bool {
      let (own, theirs) = ([UInt8](ip.rawValue), [UInt8](other.ip.rawValue))
      return own.count == theirs.count && !ip.isLinkLocal
        && zip(zip(own, theirs), mask).allSatisfy { pair, mask in (pair.0 ^ pair.1) & mask == 0 }
    }
  }

  /// This Mac's interfaces each time they change, from a path monitor that runs as long as the stream does.
  private static func changes() -> AsyncStream<[NWInterface]> {
    AsyncStream { continuation in
      let monitor = NWPathMonitor()
      monitor.pathUpdateHandler = { path in continuation.yield(path.availableInterfaces) }
      monitor.start(queue: .global())
      continuation.onTermination = { _ in monitor.cancel() }
    }
  }

  /// Every interface's IP addresses, by its name.
  private static func interfaceAddresses() -> [String: [Address]] {
    var list: UnsafeMutablePointer<ifaddrs>?
    guard getifaddrs(&list) == 0, let first = list else { return [:] }
    defer { freeifaddrs(first) }
    let entries = sequence(first: first) { $0.pointee.ifa_next }.compactMap { entry -> (String, Address)? in
      guard let address = entry.pointee.ifa_addr, let netmask = entry.pointee.ifa_netmask else { return nil }
      let family = Int32(address.pointee.sa_family)
      let ip: (any IPAddress)? = switch family {
      case AF_INET: IPv4Address(bytes(of: address, family: family))
      case AF_INET6: IPv6Address(bytes(of: address, family: family))
      default: nil
      }
      return ip.map { (String(cString: entry.pointee.ifa_name), Address(ip: $0, mask: [UInt8](bytes(of: netmask, family: family)))) }
    }
    return Dictionary(grouping: entries, by: \.0).mapValues { $0.map(\.1) }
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
