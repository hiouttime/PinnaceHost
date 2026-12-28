import Foundation
import os
import PinnaceCore
import PinnaceHostKit
import PinnaceProtocol

private nonisolated let log = Logger.host("RelayListener")

/// Why the relay isn't listening, for the panel and the setup window to show.
enum RelayFailure: Equatable {
  /// This Mac's key can't be read or made in the Keychain.
  case keyUnavailable
  /// Binding the port failed; `detail` is the system's error.
  case listener(detail: String)

  var message: LocalizedStringResource {
    switch self {
    case .keyUnavailable: .Session.keyUnavailable
    case .listener(let detail): .Session.listenFailed(detail: detail)
    }
  }
}

/// Listens on UDP and TCP 5988 for `host`, which the core serves, behind TLS with this Mac's key and the phone's, and
/// advertises it over Bonjour while the pairing window is open.
final class RelayListener {
  private let key: String
  private var listener: Listener?
  private var tailnet: Tailnet?
  private var service: NetService?

  init(key: String) {
    self.key = key
  }

  /// Binds the port and serves `host` until the listener closes, telling `onBound` the port.
  func serve(_ host: RelayHost, identity: Identity, onBound: (UInt16) -> Void) async throws {
    let bound = try await Listener.bind(identity: identity, port: Relay.defaultPort)
    listener = bound
    tailnet?.attachListener(listener: bound)
    log.info("Relay listener ready on port \(bound.port(), privacy: .public)")
    onBound(bound.port())
    let cable = Task { await CableFirst.keep(bound) }
    defer { cable.cancel() }
    await bound.serve(host: host)
  }

  /// Attaches or detaches the embedded Tailscale node, whose connections on UDP 5988 the listener then takes too.
  func setTailnet(_ tailnet: Tailnet?) {
    self.tailnet = tailnet
    if let tailnet, let listener { tailnet.attachListener(listener: listener) }
  }

  /// Answers a phone's ICE attempt on the listener, which then accepts the phone like any other client. Nil, and
  /// nothing answered, while the listener isn't up. The outcome says how the attempt ended.
  func answer(_ agent: IceAgent, remoteUfrag: String, remotePwd: String) async throws -> AnswerOutcome? {
    try await listener?.answer(agent: agent, remoteUfrag: remoteUfrag, remotePwd: remotePwd)
  }

  /// Advertises this Mac over Bonjour while its pairing window is open, and stops when it closes: phones that saved it
  /// connect by address, so only a phone about to pair lists it. The key tells Macs apart in a phone's list, though a
  /// phone trusts it only once it paired; the addresses are what it saves.
  func advertise(pairing: Bool) {
    service?.stop()
    service = nil
    guard pairing else { return }
    service = NetService(domain: "local.", type: "\(Relay.bonjourType).", name: "", port: Int32(Relay.defaultPort))
    updateAdvert()
    service?.publish()
  }

  /// Puts this Mac's addresses, as they are now, in the advert, if it is out.
  func updateAdvert() {
    service?.setTXTRecord(NetService.data(fromTXTRecord: [
      Relay.txtKey: Data(key.utf8),
      Relay.txtAddresses: Data(LocalMac.addresses.joined(separator: ",").utf8),
    ]))
  }
}
