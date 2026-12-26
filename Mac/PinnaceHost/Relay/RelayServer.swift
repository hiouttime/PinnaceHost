import AppKit
import Dispatch
import Foundation
import os
import PinnaceCore
import PinnaceHostKit
import PinnaceProtocol

private nonisolated let log = Logger.host("RelayServer")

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

/// Listens on UDP and TCP 5988 through the Rust core, behind TLS with this Mac's key and the phone's, advertised over
/// Bonjour, and runs one session per connected phone: control messages both ways, and the session display's video and
/// the Mac's sound out. A phone `trust` doesn't know has to pair first: see `Pairing` and `DeviceTrust`.
final class RelayServer {
  struct SessionStart: Sendable {
    var displayID: CGDirectDisplayID
    var display: DisplaySize
    /// The part of the display the stream shows, from its top-left corner.
    var area: CGRect
    /// The display shows HDR, which a phone that shows HDR is then sent.
    var highDynamicRange: Bool
    /// The display is a desktop, shown with its wallpaper.
    var desktop: Bool
    var controller: Controller
    var showsWindow: Bool
    var closeButton: WireRect?
    /// The pointer's shape, for the operating phone (`Blob.cursor`).
    var cursor: Data?
  }

  private let trust: DeviceTrust
  /// What the host tells the client with `key`.
  private let capabilities: @MainActor @Sendable (String) async -> HostInfo
  /// Begins a session with a role, for the client with the key given.
  private let onBeginSession: @MainActor (UUID, SessionOptions, SessionRole, String) async throws -> SessionStart
  /// Pushes initial frontmost-app state (menu bar, Touch Bar, tab previews) right after `sessionReady` goes out.
  private let onSessionReady: @MainActor (UUID, Reply) async -> Void
  /// Resizes the display; `displayResized(to:)` tells every session.
  private let onResize: @MainActor (UUID, DisplayRequest) async -> Void
  /// Ends a session; `deliberate` when the phone left on purpose rather than dropping.
  private let onEndSession: @MainActor (UUID, Bool) async -> Void
  private let onInput: @MainActor (UUID, RelayInput) async -> Void
  private let onControl: @MainActor (UUID, ControlRequest, Reply) async -> Void
  /// Runs an approved phone's update request, for the phone with the key given, reporting each stage back.
  private let onUpdate: @MainActor @Sendable (String, @escaping @Sendable (UpdateStage) async -> Void) async -> Void
  private let onStateChange: (UInt16?, RelayFailure?) -> Void
  private var listener: Listener?
  private var tailnet: Tailnet?
  private var service: NetService?
  private var sessions: [UUID: RelaySession] = [:]
  /// The connections not let in yet, oldest first, and where each came from: see `accept(_:)`.
  private var unadmitted: [(id: UUID, source: String)] = []
  /// The key of each phone let in, by its connection's id.
  private(set) var admittedKeys: [UUID: String] = [:]
  /// Each phone's connections that sent `bridgeDevice`, in the order they asked. The last carries its bridge, as two
  /// would publish the same advert, and the conversations list's connection and a session's are open at once.
  private var bridgeAskers: [String: [UUID]] = [:]

  init(
    trust: DeviceTrust,
    capabilities: @escaping @MainActor @Sendable (String) async -> HostInfo,
    onBeginSession: @escaping @MainActor (UUID, SessionOptions, SessionRole, String) async throws -> SessionStart,
    onSessionReady: @escaping @MainActor (UUID, Reply) async -> Void,
    onResize: @escaping @MainActor (UUID, DisplayRequest) async -> Void,
    onEndSession: @escaping @MainActor (UUID, Bool) async -> Void,
    onInput: @escaping @MainActor (UUID, RelayInput) async -> Void,
    onControl: @escaping @MainActor (UUID, ControlRequest, Reply) async -> Void,
    onUpdate: @escaping @MainActor @Sendable (String, @escaping @Sendable (UpdateStage) async -> Void) async -> Void,
    onStateChange: @escaping (UInt16?, RelayFailure?) -> Void
  ) {
    self.trust = trust
    self.capabilities = capabilities
    self.onBeginSession = onBeginSession
    self.onSessionReady = onSessionReady
    self.onResize = onResize
    self.onEndSession = onEndSession
    self.onInput = onInput
    self.onControl = onControl
    self.onUpdate = onUpdate
    self.onStateChange = onStateChange
  }

  func start() {
    trust.onPairingWindowChanged = { [weak self] isOpen in
      self?.advertise(pairing: isOpen)
      if !isOpen { self?.sessions.values.forEach { $0.pairingWindowClosed() } }
    }
    Task { await listen() }
  }

  /// Attaches or detaches the embedded Tailscale node so overlay connections on UDP 5988 enter `accept()`.
  func setTailnet(_ tailnet: Tailnet?) {
    self.tailnet = tailnet
    if let tailnet, let listener {
      tailnet.attachListener(listener: listener)
    }
  }

  /// Binds the port and takes connections in until the listener closes. Bonjour is advertised only once it is bound,
  /// so a phone never finds a Mac that isn't listening.
  private func listen() async {
    guard let der = trust.identity.transportDER else {
      return onStateChange(nil, .keyUnavailable)
    }
    do {
      let identity = try Identity.fromDer(certificate: der.certificate, privateKey: der.privateKey)
      let bound = try await Listener.bind(identity: identity, port: Relay.defaultPort)
      listener = bound
      if let tailnet {
        tailnet.attachListener(listener: bound)
      }
      log.info("Relay listener ready on port \(bound.port(), privacy: .public)")
      advertise(pairing: trust.isPairingOpen)
      onStateChange(bound.port(), nil)
      let updates = Task { [weak self] in
        while let request = try? await bound.nextUpdate() {
          self?.handleUpdate(request)
        }
      }
      defer { updates.cancel() }
      let cable = Task { await CableFirst.keep(bound) }
      defer { cable.cancel() }
      // `accept` fails only once the listener is closed, which ends the loop.
      while let connection = try? await bound.accept() {
        accept(connection)
      }
      onStateChange(nil, nil)
    } catch {
      log.error("Relay listener: \(error.localizedDescription, privacy: .public)")
      onStateChange(nil, .listener(detail: error.localizedDescription))
    }
  }

  /// Answers a phone's ICE attempt on the listener, which then accepts the phone like any other client. Nil, and
  /// nothing answered, while the listener isn't up. The outcome says how the attempt ended.
  func answer(_ agent: IceAgent, remoteUfrag: String, remotePwd: String) async throws -> AnswerOutcome? {
    guard let listener else { return nil }
    return try await listener.answer(agent: agent, remoteUfrag: remoteUfrag, remotePwd: remotePwd)
  }

  /// Advertises this Mac over Bonjour while its pairing window is open, and stops when it closes: phones that saved it
  /// connect by address, so only a phone about to pair lists it. The key tells Macs apart in a phone's list, though a
  /// phone trusts it only once it paired; the name is what it saves as the address.
  private func advertise(pairing: Bool) {
    service?.stop()
    service = nil
    guard pairing else { return }
    let service = NetService(domain: "local.", type: "\(Relay.bonjourType).", name: "", port: Int32(Relay.defaultPort))
    let txt: [String: Data?] = [
      Relay.txtKey: Data(trust.identity.key.utf8),
      Relay.txtHost: LocalMac.localName.map { Data($0.utf8) },
    ]
    service.setTXTRecord(NetService.data(fromTXTRecord: txt.compactMapValues { $0 }))
    service.publish()
    self.service = service
  }

  /// Sends a control message to every client whose session is ready.
  func broadcast(_ response: ControlResponse) {
    sessions.values.forEach { $0.send(response) }
  }

  /// Sends a control message to every admitted or active session client.
  func broadcastAdmitted(_ response: ControlResponse) {
    sessions.values.forEach { $0.sendAdmitted(response) }
  }

  /// Sends a picture to every client whose session is ready.
  func broadcast(_ blob: Blob) {
    sessions.values.forEach { $0.send(blob) }
  }

  /// Sends a control message to session `id`'s client, if it is still connected.
  func send(_ response: ControlResponse, to id: UUID) {
    sessions[id]?.send(response)
  }

  /// Sends a picture to session `id`'s client, if its session is ready.
  func send(_ blob: Blob, to id: UUID) {
    sessions[id]?.send(blob)
  }

  /// Tells every stream that the part of the stage it shows changed, so it crops `SCStream` anew.
  func areaChanged(to area: CGRect) {
    sessions.values.forEach { $0.areaChanged(to: area) }
  }

  /// Tells every stream and every client the stage's updated viewport, the part of it shown, and whether it is a desktop.
  func displayResized(to display: DisplaySize, area: CGRect, desktop: Bool) {
    sessions.values.forEach { $0.displayResized(to: display, area: area, desktop: desktop) }
  }

  private func handleUpdate(_ request: UpdateRequest) {
    let key = request.peerKey()
    guard trust.isApproved(key) else {
      log.notice("Refused remote update from unapproved peer")
      Task { try? await request.send(stage: .refused) }
      return
    }
    log.notice("Running remote update requested by approved peer")
    Task {
      await onUpdate(key) { stage in
        try? await request.send(stage: stage)
      }
    }
  }

  private func accept(_ incoming: Connection) {
    let id = UUID()
    // The address without the port, which changes with every connection, so refusals from one machine add up.
    let source = incoming.peerIp()
    let key = incoming.peerKey()
    log.info("Accepted relay connection \(id.uuidString, privacy: .public) from \(source, privacy: .public)")
    // Anyone who reaches the port can open connections, so those not let in are few, and the oldest makes room for a
    // new one: a phone this Mac knows is let in at once and is never the one closed (`Host/Protocol/v1.md`, section 6).
    let fromSource = unadmitted.filter { $0.source == source }
    let crowded = fromSource.count >= Relay.maxUnadmittedPerSource ? fromSource.first
      : unadmitted.count >= Relay.maxUnadmitted ? unadmitted.first : nil
    if let crowded {
      log.notice("Closing unadmitted connection \(crowded.id.uuidString, privacy: .public) to make room")
      sessions[crowded.id]?.cancel()
      unadmitted.removeAll { $0.id == crowded.id }
    }
    unadmitted.append((id, source))
    let session = RelaySession(
      id: id,
      connection: incoming,
      source: source,
      trust: trust,
      capabilities: capabilities,
      onBeginSession: { [weak self] options, role, key in
        guard let self else { throw CancellationError() }
        return try await self.onBeginSession(id, options, role, key)
      },
      onSessionReady: { [weak self] reply in await self?.onSessionReady(id, reply) },
      onResize: { [weak self] display in await self?.onResize(id, display) },
      onInput: { [weak self] input in await self?.onInput(id, input) },
      onControl: { [weak self] request, reply in await self?.onControl(id, request, reply) },
      onAdmitted: { [weak self] in
        Task { @MainActor [weak self] in
          guard let self, self.sessions[id] != nil else { return }
          self.unadmitted.removeAll { $0.id == id }
          self.admittedKeys[id] = key
        }
      },
      onBridgeWanted: { [weak self] in
        Task { @MainActor [weak self] in
          // A connection asks once, with its first `bridgeDevice`.
          guard let self, let session = self.sessions[id] else { return }
          let askers = self.bridgeAskers[key, default: []]
          askers.last.map { self.sessions[$0]?.dropBridge() }
          self.bridgeAskers[key] = askers + [id]
          session.carryBridge()
        }
      },
      onFinished: { [weak self] started, deliberate in
        Task { @MainActor [weak self] in
          guard let self else { return }
          self.unadmitted.removeAll { $0.id == id }
          self.admittedKeys.removeValue(forKey: id)
          self.sessions.removeValue(forKey: id)
          let askers = self.bridgeAskers[key, default: []]
          let left = askers.filter { $0 != id }
          self.bridgeAskers[key] = left.isEmpty ? nil : left
          // The carrier's end hands the bridge back to the connection that asked before it.
          if askers.last == id { left.last.map { self.sessions[$0]?.carryBridge() } }
          if started { await self.onEndSession(id, deliberate) }
        }
      }
    )
    sessions[id] = session
    session.start()
  }
}
