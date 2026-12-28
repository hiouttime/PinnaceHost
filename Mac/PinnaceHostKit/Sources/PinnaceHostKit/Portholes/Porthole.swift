import Foundation
import PinnaceProtocol

/// A Mac app that a client draws itself instead of streaming its window (`Host/Protocol/v1.md`, section 5.4). The host
/// gives what the app shows and does what its controls would; the app itself may be closed. What the two say to each
/// other is the porthole's own, so a new one is a type here and a line in `portholes`, and the relay stays as it is.
public protocol Porthole: Sendable {
  /// As `hello` lists it.
  var info: PortholeInfo { get }

  /// Whether this Mac has what the porthole looks onto.
  var isAvailable: Bool { get }

  /// Takes session `id` in, its stream showing the porthole's `item` or, when that is nil, nothing of it. `show` is given
  /// the screen to stream in place of the display, and nil when the display is to come back; `send` puts a message to the
  /// client on its way.
  func join(
    _ id: UInt64, showing item: String?,
    show: @escaping @Sendable (DeviceScreen?) -> Void, send: @escaping @Sendable (Data) -> Void)

  /// Shows session `id` another `item`, or nothing of the porthole when it is nil.
  func show(_ item: String?, for id: UInt64)

  /// Takes a client's message. A session that only watches, not `operating`, may read but change nothing.
  func receive(_ message: Data, from id: UInt64, operating: Bool)

  /// Forgets session `id`, and ends what it started.
  func leave(_ id: UInt64)

  /// Ends what would go on after the host quits, and returns once it has.
  func finish() async
}

/// Every porthole this host has.
public let portholes: [any Porthole] = [SimulatorHub.shared]

public extension StreamOptions {
  /// What the stream is to show of `porthole`, nil for nothing of it.
  func item(of porthole: any Porthole) -> String? {
    self.porthole.flatMap { $0.id == porthole.info.id ? $0.item : nil }
  }
}
