import Dispatch
import Foundation
import PinnaceCore
import PinnaceProtocol

/// Which connection of each phone carries its `DeviceBridge`: the last that asked, as two would publish the same advert,
/// and the conversations list's connection and a session's are open at once.
nonisolated final class DeviceBridges: @unchecked Sendable {
  private let queue = DispatchQueue(label: "PinnaceHost.bridge")
  /// In the order they asked.
  private var askers: [(link: HostBridge, advert: PairingAdvert)] = []
  private var carried: [UInt64: DeviceBridge] = [:]

  /// A connection offers to carry its phone's bridge. The phone sends one each time it renames its advert; only the first
  /// asks.
  func offer(_ link: HostBridge, advert: PairingAdvert) {
    queue.async { [self] in
      if let known = askers.firstIndex(where: { $0.link.id() == link.id() }) {
        askers[known].advert = advert
        carried[link.id()]?.advert = advert
        return
      }
      carrier(of: link.key()).map { drop($0.link.id()) }
      askers.append((link, advert))
      carry(link, advert: advert)
    }
  }

  func receive(_ message: TunnelMessage, from id: UInt64) {
    queue.async { [self] in carried[id]?.receive(message) }
  }

  /// A connection ended, which hands the bridge back to the one of the phone that asked before it.
  func leave(_ id: UInt64) {
    queue.async { [self] in
      guard let index = askers.firstIndex(where: { $0.link.id() == id }) else { return }
      let key = askers[index].link.key()
      let carrying = carrier(of: key)?.link.id() == id
      askers.remove(at: index)
      drop(id)
      if carrying, let previous = carrier(of: key) { carry(previous.link, advert: previous.advert) }
    }
  }

  private func carrier(of key: String) -> (link: HostBridge, advert: PairingAdvert)? {
    askers.last { $0.link.key() == key }
  }

  private func drop(_ id: UInt64) {
    carried.removeValue(forKey: id)?.stop()
  }

  private func carry(_ link: HostBridge, advert: PairingAdvert) {
    let (messages, outbox) = AsyncStream.makeStream(of: (TunnelMessage, (@Sendable () -> Void)?).self)
    let bridge = DeviceBridge(address: link.address(), advert: advert, queue: queue) { outbox.yield(($0, $1)) }
    guard let bridge else { return }
    carried[link.id()] = bridge
    Task { [queue] in
      for await (message, sent) in messages {
        guard await link.send(message: message) else { return }
        if let sent { queue.async(execute: sent) }
      }
    }
  }
}
