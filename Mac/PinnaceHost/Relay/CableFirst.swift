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
      let addresses = Dictionary(grouping: InterfaceAddress.all, by: \.interface)
      // Every interface has a link-local address, so those don't count.
      let cable = interfaces.filter { $0.type == .wiredEthernet }.flatMap { addresses[$0.name] ?? [] }
        .filter { !$0.ip.isLinkLocal }
      let shadowed = interfaces.filter { $0.type == .wifi }
        .map { addresses[$0.name] ?? [] }
        .filter { wifi in wifi.contains { address in cable.contains { $0.sharesNetwork(with: address.ip.rawValue) } } }
        .flatMap { $0.map { "\($0.ip)" } }
        .sorted()
      guard shadowed != ignored else { continue }
      ignored = shadowed
      listener.ignore(addresses: shadowed)
      log.info("Ignoring the \(shadowed.count, privacy: .public) Wi-Fi addresses on the cable's network")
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
}
