import AppKit
import Dispatch
import Foundation
import os
import PinnaceCore
import PinnaceHostKit
import PinnaceProtocol

private nonisolated let log = Logger.host("RelayServer")

/// What the phone sends the Mac as input, in the order it was sent.
nonisolated enum RelayInput: Sendable {
  case event(InputEvent)
  case text(String)
}

/// How an answer to a request reaches the phone: as a control message, or as a blob, which carries a picture.
nonisolated struct Reply: Sendable {
  let control: @Sendable (ControlResponse) -> Void
  let blob: @Sendable (Blob) -> Void

  func callAsFunction(_ response: ControlResponse) { control(response) }
}

/// Queue-confined relay for one connected client. The core carries the connection: it answers pings, judges silence,
/// and sends the preamble and the bottle. This takes what the phone sends and queues what the Mac sends.
nonisolated final class RelaySession: @unchecked Sendable {
  /// Outbound frames go in this order, so a reply never waits behind the video backlog, nor the picture behind what
  /// the device bridge relays.
  private enum Kind: Int, Comparable {
    case control, audio, video, tunnel

    static func < (lhs: Kind, rhs: Kind) -> Bool { lhs.rawValue < rhs.rawValue }
  }

  private let id: UUID
  private let queue: DispatchQueue
  private let connection: Connection
  /// How far the phone is in being let in. Nothing but the next step of pairing is heard before `admitted`, and
  /// `checking` hears nothing while the Mac decides what comes next: a request then is a violation.
  private enum Admission {
    case checking
    /// `pairingRequired` went out; waiting for `requestCode`.
    case pairingOffered
    /// `enterCode` or `codeRejected` went out; waiting for the first `passkeyCommit` of an attempt.
    case awaitingCode
    /// In round `round` of an attempt at `code` (see `Passkey`), with the phone's commitment and the Mac's
    /// random value once they exist.
    case passkey(code: String, round: Int, phoneCommitment: Data?, hostNonce: Data?)
    /// `passwordRequired` went out, after the typed code passed when `paired`, else to a phone on the iCloud account;
    /// waiting for `authenticate`.
    case awaitingPassword(paired: Bool)
    /// The password is being checked.
    case finishing
    case admitted
  }

  /// The client's address, which pairing refusals are counted by.
  private let source: String
  /// This Mac's key, which goes into the pairing commitments.
  private let hostKey: String
  private let capabilities: @MainActor @Sendable (String) async -> HostInfo
  /// Which phones may connect, and pairing with the ones that may not yet.
  private let trust: DeviceTrust
  private let onBeginSession: @MainActor @Sendable (SessionOptions, SessionRole, String) async throws -> RelayServer.SessionStart
  private let onResize: @MainActor @Sendable (DisplayRequest) async -> Void
  /// Handles a request after the session is ready; replies may come any number of times, and are dropped once the
  /// client has gone.
  private let onControl: @MainActor @Sendable (ControlRequest, Reply) async -> Void
  /// Called once the phone is let in, when it stops counting toward `Relay.maxUnadmitted`.
  private let onAdmitted: @Sendable () -> Void
  /// Called when the phone sends `bridgeDevice`, for the server to hand this connection the bridge.
  private let onBridgeWanted: @Sendable () -> Void
  /// Called once the session is over, with whether it was let in or began, and whether the phone left on purpose.
  private let onFinished: @Sendable (Bool, Bool) -> Void
  /// Input is handed on by a single task, in the order it came, so a press never overtakes the move before it, nor an
  /// edit the one before it; a slow request like the launcher's never holds it up.
  private let input: AsyncStream<RelayInput>.Continuation

  private var stopped = false
  private var admission = Admission.checking
  /// The key the client presented, once connected.
  private var peerKey: String?
  private var pairingTask: Task<Void, Never>?
  private var sessionStarted = false
  /// Set when the phone sends `leave`: its end gives the Mac back at once, rather than holding it for the phone.
  private var leftDeliberately = false
  /// Set once `sessionReady` is sent: the client reads the handshake strictly in order, so nothing else may come first.
  private var sessionReady = false
  /// When a refusal that closes the connection was queued: what the phone sends after it is ignored, and the
  /// connection closes `Relay.closingTimeout` later even if the phone never takes the refusal.
  private var closingSince: ContinuousClock.Instant?
  private var streamer: ScreenStreamer?
  /// Relays Xcode to the phone itself while it is away (prototype, off unless the `deviceBridge` default is set). The
  /// server gives it to the newest of the phone's connections that sent `bridgeDevice`.
  private var bridge: DeviceBridge?
  /// The pairing advert the phone's last `bridgeDevice` gave. Once it sent one, its tunnel frames are heard, even while
  /// another of its connections carries the bridge, as some may still be on their way from when this one did.
  private var bridgeAdvert: PairingAdvert?
  /// Set once `captureWanted` asked for the phone's camera: its video before then is a protocol error.
  private var cameraAsked = false
  /// Set once the phone was asked for its microphone: its sound before that is a protocol error.
  private var microphoneAsked = false
  /// What the phone is asked for now; each `captureWanted` says both.
  private var wantedCamera: CameraWant?
  private var wantedMicrophone = false
  /// Keeps the files the phone sends, made at its first.
  private var files: FileInbox?

  /// Outbound frames waiting for the connection, each with what to do once it went. One is handed over at a time, the
  /// most urgent first.
  private var outbox: [(frame: Frame, kind: Kind, sent: (@Sendable () -> Void)?)] = []
  private var outboxBusy = false
  private var pendingVideoBytes = 0

  /// When the connection came in, which its admission is timed from.
  private let began = ContinuousClock.now
  private var deadlines: DispatchSourceTimer?

  init(
    id: UUID,
    connection: Connection,
    source: String,
    trust: DeviceTrust,
    capabilities: @escaping @MainActor @Sendable (String) async -> HostInfo,
    onBeginSession: @escaping @MainActor @Sendable (SessionOptions, SessionRole, String) async throws -> RelayServer.SessionStart,
    onResize: @escaping @MainActor @Sendable (DisplayRequest) async -> Void,
    onInput: @escaping @MainActor @Sendable (RelayInput) async -> Void,
    onControl: @escaping @MainActor @Sendable (ControlRequest, Reply) async -> Void,
    onAdmitted: @escaping @Sendable () -> Void,
    onBridgeWanted: @escaping @Sendable () -> Void,
    onFinished: @escaping @Sendable (Bool, Bool) -> Void
  ) {
    self.id = id
    queue = DispatchQueue(label: "PinnaceHost.relay.\(id.uuidString.prefix(8))", qos: .userInteractive)
    self.connection = connection
    self.source = source
    hostKey = trust.identity.key
    self.trust = trust
    self.capabilities = capabilities
    self.onBeginSession = onBeginSession
    self.onResize = onResize
    self.onControl = onControl
    self.onAdmitted = onAdmitted
    self.onBridgeWanted = onBridgeWanted
    self.onFinished = onFinished
    let (inputs, input) = AsyncStream.makeStream(of: RelayInput.self)
    self.input = input
    Task {
      for await item in inputs { await onInput(item) }
    }
  }

  func start() {
    queue.async { [self] in
      let key = connection.peerKey()
      let sameTailnet = connection.isSameTailnetUser()
      peerKey = key
      receive()
      startDeadlines()
      Task { [weak self, trust, capabilities] in
        let standing = await trust.standing(of: key, sameTailnetAccount: sameTailnet)
        let mayPair = await trust.isPairingOpen
        let told = await capabilities(key)
        self?.queue.async { [weak self] in self?.greet(standing: standing, mayPair: mayPair, capabilities: told) }
      }
    }
  }

  func send(_ response: ControlResponse) {
    queue.async { [self] in
      guard sessionReady else { return }
      sendControl(response)
    }
  }

  /// Sends a picture, once the phone may hear from the session.
  func send(_ blob: Blob) {
    queue.async { [self] in
      guard sessionReady else { return }
      sendBlob(blob)
    }
  }

  /// Sends a control reply or push to a client in `admitted` or `session` phase (never during `admission` or `starting`).
  func sendAdmitted(_ response: ControlResponse) {
    queue.async { [self] in
      guard phase == .admitted || phase == .session else { return }
      sendControl(response)
    }
  }

  func sendAdmitted(_ blob: Blob) {
    queue.async { [self] in
      guard phase == .admitted || phase == .session else { return }
      sendBlob(blob)
    }
  }

  func cancel() {
    queue.async { [self] in stop() }
  }

  /// Starts relaying Xcode to the phone over this connection, which the server picked to carry it.
  func carryBridge() {
    queue.async { [self] in
      guard !stopped, bridge == nil, let bridgeAdvert else { return }
      bridge = DeviceBridge(address: source, advert: bridgeAdvert, queue: queue) { [weak self] message, sent in
        self?.enqueue(Frame(channel: .tunnel, payload: message.encode()), kind: .tunnel, sent: sent)
      }
    }
  }

  /// Stops relaying, as a newer connection of the phone carries it now.
  func dropBridge() {
    queue.async { [self] in
      bridge?.stop()
      bridge = nil
    }
  }

  func areaChanged(to area: CGRect) {
    queue.async { [self] in streamer?.areaChanged(to: area) }
  }

  func displayResized(to display: DisplaySize, area: CGRect, desktop: Bool) {
    queue.async { [self] in
      guard sessionReady else { return }
      streamer?.setDesktop(desktop)
      streamer?.areaChanged(to: area)
      sendControl(.display(display))
    }
  }

  /// Ends a pairing still going in this connection, since its window closed: by itself, at the Mac, or because another
  /// phone paired. A phone whose password is being checked already finishes, and one on the iCloud account needs no
  /// window.
  func pairingWindowClosed() {
    queue.async { [self] in
      switch admission {
      case .pairingOffered, .awaitingCode, .passkey, .awaitingPassword(paired: true):
        // Nothing more is heard while the refusal goes out.
        admission = .checking
        sendControl(.authenticationFailed(reason: .pairingClosed), closesAfter: true)
      case .checking, .awaitingPassword(paired: false), .finishing, .admitted:
        break
      }
    }
  }

  /// Takes frames from the core one at a time, in order, and hands each to the queue. The core ends the connection
  /// when the phone goes silent or breaks the protocol, and `recv` then fails.
  private func receive() {
    Task { [self] in
      do {
        while true {
          let frame = try await connection.recv()
          queue.async { [self] in handle(frame) }
        }
      } catch {
        log.info("Client \(self.id.uuidString, privacy: .public) ended: \(error.localizedDescription, privacy: .public)")
        queue.async { [self] in stop() }
      }
    }
  }

  private func handle(_ frame: Frame) {
    guard !stopped else { return }
    switch frame.channel {
    case .control:
      guard let request = decodeRequest(payload: frame.payload) else {
        return unreadable(frame)
      }
      return handleControl(request)
    case .input:
      // Before `sessionReady` there is no screen to act on, so it is a protocol error (`Host/Protocol/v1.md`, section 4).
      guard sessionReady, let event = decodeInput(payload: frame.payload) else { return unreadable(frame) }
      input.yield(.event(event))
    case .report:
      guard sessionReady, let report = decodeReceiverReport(payload: frame.payload) else { return unreadable(frame) }
      streamer?.report(report, pathQueueMs: connection.pathQueueMs())
    case .video:
      // The phone's camera, which the core has put back together from its parts.
      guard cameraAsked, let packet = VideoPacket(frame.payload) else { return unreadable(frame) }
      CameraFeed.shared.decode(packet, from: id)
    case .audio:
      // The phone's microphone, never empty (`Host/Protocol/v1.md`, section 7).
      guard microphoneAsked, !frame.payload.isEmpty else { return unreadable(frame) }
      MicrophoneFeed.shared.play(frame.payload, from: id)
    case .tunnel:
      // Only the Mac opens streams; data and closes for none open are dropped (`Host/Protocol/v1.md`, section 8).
      guard bridgeAdvert != nil, let message = decodeTunnel(payload: frame.payload) else { return unreadable(frame) }
      if case .open = message { return unreadable(frame) }
      bridge?.receive(message)
    case .file:
      // Only a phone sends files, so it never says how far it took one (`Host/Protocol/v1.md`, section 8).
      guard sessionReady, let message = decodeFile(payload: frame.payload) else { return unreadable(frame) }
      switch message {
      case .took, .kept: return unreadable(frame)
      case .offer, .data, .end, .cancel: break
      }
      let inbox = files ?? FileInbox { [weak self] reply in
        self?.queue.async { [weak self] in self?.enqueue(Frame(channel: .file, payload: reply.encode()), kind: .control) }
      }
      files = inbox
      inbox.receive(message)
    case .pong, .bottle:
      return
    case .ping, .videoPart, .blob:
      // The core answers pings and refuses these from a phone.
      return unreadable(frame)
    }
  }

  /// Ends a connection that outstays its closing limit, or that isn't let in within the admission limit
  /// (`Host/Protocol/v1.md`, section 6). Silence is the core's to judge.
  private func startDeadlines() {
    let timer = DispatchSource.makeTimerSource(queue: queue)
    timer.schedule(deadline: .now() + 1, repeating: 1)
    timer.setEventHandler { [weak self] in self?.checkDeadlines() }
    timer.resume()
    deadlines = timer
  }

  private func checkDeadlines() {
    let now = ContinuousClock.now
    if let closingSince, closingSince.duration(to: now) >= .seconds(Relay.closingTimeout) { return stop() }
    guard phase == .admission, began.duration(to: now) >= .seconds(Relay.admissionTimeout) else { return }
    log.info("Client \(self.id.uuidString, privacy: .public) wasn't let in in time; closing")
    stop()
  }

  private func unreadable(_ frame: Frame) {
    log.error("Unexpected or unreadable frame from \(self.id.uuidString, privacy: .public) (\(frame.payload.count) bytes)")
    stop()
  }

  /// The phase the connection is in (`Host/Protocol/v1.md`, section 6).
  private var phase: RelayPhase {
    switch admission {
    case .admitted where sessionReady: .session
    case .admitted where sessionStarted: .starting
    case .admitted: .admitted
    case .checking, .pairingOffered, .awaitingCode, .passkey, .awaitingPassword, .finishing: .admission
    }
  }

  /// A request the phase or the order of the exchange doesn't allow: the connection ends. Only the case's name is
  /// logged, since an `authenticate` carries a password.
  private func violation(_ request: ControlRequest) {
    let name = String(describing: request).prefix { $0 != "(" }
    log.error("Protocol violation from \(self.id.uuidString, privacy: .public): \(String(name), privacy: .public) in \(String(describing: self.phase), privacy: .public)")
    stop()
  }

  private func handleControl(_ request: ControlRequest) {
    // Heard after a refusal went out: ignored, so a request already on its way doesn't cut the refusal off.
    guard closingSince == nil else { return }
    guard request.phases().contains(phase) else { return violation(request) }
    switch admission {
    case .checking, .finishing:
      return violation(request)
    case .pairingOffered:
      guard case .requestCode(let client) = request,
            Pairing.deviceName(client.name) == client.name
      else {
        return violation(request)
      }
      return offerCode(client)
    case .awaitingCode:
      guard case .passkeyCommit(0, let commitment) = request else { return violation(request) }
      return beginCodeAttempt(phoneCommitment: commitment)
    case .passkey(let code, let round, let phoneCommitment, let hostNonce):
      return passkeyRound(request, code: code, round: round, phoneCommitment: phoneCommitment, hostNonce: hostNonce)
    case .awaitingPassword(let paired):
      switch request {
      case .authenticate(let password, let client) where Pairing.deviceName(client.name) == client.name:
        return admit(password: password, client: client, paired: paired)
      case .requestPairing where !paired:
        return pairAnyway()
      default:
        return violation(request)
      }
    case .admitted:
      break
    }
    // Every case is named, so a request added to the protocol doesn't build until it is given a place here.
    switch request {
    case .requestPairing:
      pairAnyway()
    case .beginSession(let options, let role):
      beginSession(options, role: role)
    case .bridgeDevice(let advert):
      // The phone sends one each time it renames its advert; only the first asks for the bridge, which the server then
      // hands over on this queue, after the advert is kept.
      if bridgeAdvert == nil { onBridgeWanted() }
      bridgeAdvert = advert
      bridge?.advert = advert
    case .fetchPreview:
      Task { [weak self] in
        let jpeg = await ScreenPreview.capture()
        self?.queue.async { [weak self] in self?.sendBlob(.preview(jpeg: jpeg)) }
      }
    case .resizeDisplay(let display):
      // Taken up by the `displayResized` the resize leads to.
      streamer?.clientScale = display.scale
      Task { [onResize] in await onResize(display) }
    case .requestKeyframe:
      streamer?.requestKeyframe()
    case .setStream(let options):
      streamer?.setStream(options)
    case .text(let text):
      input.yield(.text(text))
    case .captureFailed(let source, let reason):
      log.notice("Client \(self.id.uuidString, privacy: .public) can't send its \(String(describing: source), privacy: .public): \(String(describing: reason), privacy: .public)")
    case .leave:
      leftDeliberately = true
      stop()
    case .requestCode, .passkeyCommit, .passkeyReveal, .authenticate:
      // Admission's, which `phases()` has already refused once the client is in.
      violation(request)
    case .takeControl, .leaveTextInput, .fetchMenuBar, .fetchMenu, .pressMenuItem, .fetchTouchBar, .touchBarItem,
      .fetchLauncher, .openApp, .showWindow, .closeWindow, .unlock, .fetchThreads, .startThread, .thread, .fetchModels,
      .setPasteboard:
      let reply = Reply(
        control: { [weak self] in self?.sendAdmitted($0) },
        blob: { [weak self] in self?.sendAdmitted($0) }
      )
      Task { [onControl] in await onControl(request, reply) }
    }
  }

  private func greet(standing: DeviceTrust.Standing, mayPair: Bool, capabilities: HostInfo) {
    guard !stopped else { return }
    switch standing {
    case .approved:
      letIn(capabilities)
    case .onAccount:
      askPassword(paired: false)
    case .unknown:
      // Turned away before pairing starts, so nothing shows at the Mac and no password is heard.
      guard mayPair else { return sendControl(.authenticationFailed(reason: .pairingClosed), closesAfter: true) }
      offerPairing()
    }
  }

  /// Says `hello`: from here on the phone may send the longer requests of a session, and no longer counts as a
  /// connection the Mac hasn't let in.
  private func letIn(_ capabilities: HostInfo) {
    admission = .admitted
    connection.admit()
    onAdmitted()
    sendControl(.hello(host: capabilities))
  }

  private func offerPairing() {
    admission = .pairingOffered
    sendControl(.pairingRequired)
  }

  /// A phone that doesn't know this Mac's key yet asks to pair though the Mac knows it, which needs the window too.
  private func pairAnyway() {
    admission = .checking
    Task { [weak self, trust] in
      let open = await trust.isPairingOpen
      self?.queue.async { [weak self] in
        guard let self, !stopped else { return }
        if open { return offerPairing() }
        sendControl(.authenticationFailed(reason: .pairingClosed), closesAfter: true)
      }
    }
  }

  /// Asks for the login password, naming whose it is, so the phone can show the user's name and picture.
  private func askPassword(paired: Bool) {
    admission = .checking
    Task { [weak self] in
      let user = await LocalMac.user()
      self?.queue.async { [weak self] in
        guard let self, !stopped, case .checking = admission else { return }
        admission = .awaitingPassword(paired: paired)
        sendControl(.passwordRequired(user: user))
      }
    }
  }

  /// The client asked to pair: the host shows the code to type.
  private func offerCode(_ client: ClientInfo) {
    admission = .checking
    log.info("Client \(self.id.uuidString, privacy: .public) typing a code as \(client.name, privacy: .public) from \(self.source, privacy: .public)")
    Task { [weak self, trust] in
      let failure = await trust.requestCode(client)
      self?.queue.async { [weak self] in
        guard let self, !stopped, case .checking = admission else { return }
        if let failure { return sendControl(.authenticationFailed(reason: failure), closesAfter: true) }
        admission = .awaitingCode
        sendControl(.enterCode)
      }
    }
  }

  /// Round 0 of an attempt at the code: the Mac picks the code to check, which the attempt uses up, and commits to its
  /// first bit.
  private func beginCodeAttempt(phoneCommitment: Data) {
    admission = .checking
    Task { [weak self, trust, id] in
      let attempt = await trust.beginCodeAttempt(connection: id)
      self?.queue.async { [weak self] in
        guard let self else { return }
        guard !stopped, case .checking = admission else {
          // Gone, or the window closed meanwhile: the attempt is given up.
          if case .check = attempt { Task { [trust, id] in _ = await trust.codeAttemptFailed(connection: id) } }
          return
        }
        switch attempt {
        case .check(let code):
          commit(code: code, round: 0, phoneCommitment: phoneCommitment)
        case .tooSoon:
          admission = .awaitingCode
          sendControl(.codeRejected(reason: .tooSoon))
        case .closed:
          sendControl(.authenticationFailed(reason: .pairingClosed), closesAfter: true)
        case .exhausted:
          sendControl(.authenticationFailed(reason: .codesUsedUp), closesAfter: true)
        }
      }
    }
  }

  private func commit(code: String, round: Int, phoneCommitment: Data) {
    guard let key = peerKey, let bit = Passkey.bit(round, of: code) else {
      return failCodeAttempt("no key or bit for round \(round)")
    }
    let nonce = Pairing.random(count: Passkey.nonceLength)
    admission = .passkey(code: code, round: round, phoneCommitment: phoneCommitment, hostNonce: nonce)
    sendControl(.passkeyCommit(
      round: round,
      commitment: Passkey.commitment(role: .host, ownKey: hostKey, peerKey: key, round: round, nonce: nonce, bit: bit)
    ))
  }

  /// One step of `Passkey`: the phone's commitment for `round`, or its reveal, which the Mac checks before it
  /// reveals its own. A reveal that doesn't open its commitment is a wrong code; anything out of order is a violation.
  private func passkeyRound(
    _ request: ControlRequest, code: String, round: Int, phoneCommitment: Data?, hostNonce: Data?
  ) {
    switch request {
    case .passkeyCommit(round, let commitment) where phoneCommitment == nil:
      commit(code: code, round: round, phoneCommitment: commitment)
    case .passkeyReveal(round, let nonce) where phoneCommitment != nil:
      guard let phoneCommitment, let hostNonce, let key = peerKey, let bit = Passkey.bit(round, of: code),
            Passkey.opens(
              phoneCommitment, by: .phone, ownKey: hostKey, peerKey: key, round: round, nonce: nonce, bit: bit
            )
      else { return failCodeAttempt("the phone's commitment for round \(round) didn't open") }
      guard round + 1 == Passkey.rounds else {
        sendControl(.passkeyReveal(round: round, nonce: hostNonce))
        admission = .passkey(code: code, round: round + 1, phoneCommitment: nil, hostNonce: nil)
        return
      }
      // The last reveal goes out only if this is still the attempt the Mac is running: one that ran out of time was
      // counted as failed, and its code may not let anyone in.
      admission = .checking
      Task { [weak self, trust, id] in
        let passed = await trust.codeAttemptPassed(connection: id)
        self?.queue.async { [weak self] in
          guard let self, !stopped, case .checking = admission else { return }
          guard passed else { return sendControl(.authenticationFailed(reason: .denied), closesAfter: true) }
          sendControl(.passkeyReveal(round: round, nonce: hostNonce))
          askPassword(paired: true)
        }
      }
    default:
      violation(request)
    }
  }

  /// The attempt didn't pass: its code is used up, and the phone may try the next one, unless that was the last.
  private func failCodeAttempt(_ why: String) {
    log.notice("Client \(self.id.uuidString, privacy: .public) failed its code attempt: \(why, privacy: .public)")
    admission = .checking
    Task { [weak self, trust, id] in
      let exhausted = await trust.codeAttemptFailed(connection: id)
      self?.queue.async { [weak self] in
        guard let self, !stopped, case .checking = admission else { return }
        if exhausted { return sendControl(.authenticationFailed(reason: .codesUsedUp), closesAfter: true) }
        admission = .awaitingCode
        sendControl(.codeRejected(reason: .wrong))
      }
    }
  }

  /// Checks the password the client gave, and lets it in, asks again after a wrong one, or closes the connection.
  private func admit(password: String, client: ClientInfo, paired: Bool) {
    guard let key = peerKey else { return stop() }
    let sameTailnet = connection.isSameTailnetUser()
    admission = .finishing
    log.info("Client \(self.id.uuidString, privacy: .public) gave the password as \(client.name, privacy: .public) from \(self.source, privacy: .public)")
    pairingTask = Task { [weak self, trust, capabilities] in
      let failure = await trust.admit(
        key: key, client: client, password: password, paired: paired, sameTailnetAccount: sameTailnet
      )
      let told = await capabilities(key)
      self?.queue.async { [weak self] in
        guard let self, !stopped else { return }
        pairingTask = nil
        switch failure {
        case nil:
          letIn(told)
        case .wrongPassword:
          admission = .awaitingPassword(paired: paired)
          sendControl(.passwordRejected)
        case let failure?:
          // The panel shows the codes again, for the next phone.
          if paired { Task { [trust] in await trust.passwordAbandoned() } }
          sendControl(.authenticationFailed(reason: failure), closesAfter: true)
        }
      }
    }
  }

  private func beginSession(_ requested: SessionOptions, role: SessionRole) {
    guard let key = peerKey else { return }
    sessionStarted = true
    // What the decoders here play: HEVC video and AAC-ELD sound, the only codecs this Mac encodes.
    guard requested.videoCodecs.contains(.hevc), requested.audioCodecs.contains(.aacEld) else {
      return sendControl(.sessionFailed(failure: .unsupportedCodecs), closesAfter: true)
    }
    let options = requested.sentByThisMac
    log.info("beginSession(\(self.id.uuidString, privacy: .public)) \(options.display.size.width)x\(options.display.size.height) at \(options.display.scale) px/pt, mode \(String(describing: options.display.mode), privacy: .public), max \(options.stream.maxBitrate) bps, \(options.stream.maxFps ?? 60) fps, spread \(options.stream.frameSpread), fits content \(options.stream.fitsContent), audio \(options.stream.audio), 4:4:4 \(options.fullChroma), HDR \(options.hdr), \(String(describing: role), privacy: .public)")
    Task { [weak self, onBeginSession] in
      do {
        let start = try await onBeginSession(options, role, key)
        self?.queue.async { [weak self] in self?.startStreaming(start, options: options) }
      } catch {
        let failure = (error as? HostFailure)?.failure ?? Failure(error)
        self?.queue.async { [weak self] in self?.sendControl(.sessionFailed(failure: failure), closesAfter: true) }
      }
    }
  }

  private func startStreaming(_ start: RelayServer.SessionStart, options: SessionOptions) {
    guard !stopped else { return }
    connection.enterSession()
    sessionReady = true
    sendControl(.sessionReady(display: start.display, videoCodec: .hevc, audioCodec: .aacEld))
    sendControl(.controller(controller: start.controller, showsWindow: start.showsWindow))
    if start.controller == .you {
      if let closeButton = start.closeButton { sendControl(.closeButton(rect: closeButton)) }
      if let cursor = start.cursor { sendBlob(.cursor(png: cursor)) }
    }
    // `hello` said whether the screen was locked; a change since then wasn't sent (`Host/Protocol/v1.md`, 5.2).
    if ScreenLock.isLocked {
      Task { [weak self] in
        let user = await LocalMac.user()
        // Unlocked meanwhile, its `screenLock` without a user may be out already.
        self?.queue.async { [weak self] in if ScreenLock.isLocked { self?.sendControl(.screenLock(user: user)) } }
      }
    } else {
      sendControl(.screenLock(user: nil))
    }
    let streamer = ScreenStreamer(
      displayID: start.displayID,
      area: start.area,
      clientScale: options.display.scale,
      stream: options.stream,
      desktop: start.desktop,
      fullChromaAllowed: options.fullChroma,
      hdrAllowed: options.hdr && start.highDynamicRange,
      queue: queue,
      // Pictures go out whole: the core splits each into parts, so sound and replies go between them.
      send: { [weak self] channel, data in
        self?.enqueue(Frame(channel: channel, payload: data), kind: channel == .video ? .video : .audio)
      },
      onQuality: { [weak self] in self?.sendControl(.quality($0)) },
      onFailure: { [weak self] failure in self?.sendControl(.sessionFailed(failure: failure), closesAfter: true) },
      // The core takes a picture on at once and writes it in the background, so most of the backlog is its own.
      backlog: { [weak self] in self.map { $0.pendingVideoBytes + Int($0.connection.videoBacklog()) } ?? 0 }
    )
    self.streamer = streamer
    askForCamera()
    MicrophoneFeed.shared.claim(id) { [weak self] wanted in self?.want(microphone: wanted) }
    Task { [weak self] in
      do {
        try await streamer.start()
      } catch {
        log.error("Capture failed: \(error, privacy: .public)")
        let failure = Failure(error)
        self?.queue.async { [weak self] in self?.sendControl(.sessionFailed(failure: failure), closesAfter: true) }
      }
    }
  }

  /// Takes the camera over from any other session, if the Mac has the extension's; the phone is asked for its pictures
  /// while apps read it.
  private func askForCamera() {
    CameraFeed.shared.claim(
      id, requestKeyframe: { [weak self] in self?.send(.requestCameraKeyframe) },
      want: { [weak self] want in self?.want(camera: want) })
  }

  private func want(camera: CameraWant?) {
    queue.async { [self] in
      guard sessionReady else { return }
      if camera != nil { cameraAsked = true }
      wantedCamera = camera
      sendControl(.captureWanted(camera: camera, microphone: wantedMicrophone))
    }
  }

  private func want(microphone: Bool) {
    queue.async { [self] in
      guard sessionReady else { return }
      if microphone { microphoneAsked = true }
      wantedMicrophone = microphone
      sendControl(.captureWanted(camera: wantedCamera, microphone: microphone))
    }
  }

  /// A refusal that closes the connection starts `closingSince`: the core may drop frames it hasn't written when it is
  /// closed, so the connection is left open for the phone to take the refusal, or until `Relay.closingTimeout`.
  private func sendControl(_ response: ControlResponse, closesAfter: Bool = false) {
    if closesAfter, closingSince == nil { closingSince = .now }
    enqueue(Frame(channel: .control, payload: response.encode()), kind: .control)
  }

  /// Blobs ride the control lane, so a picture never waits behind the video backlog.
  private func sendBlob(_ blob: Blob) {
    enqueue(Frame(channel: .blob, payload: blob.encode()), kind: .control)
  }

  private func enqueue(_ frame: Frame, kind: Kind, sent: (@Sendable () -> Void)? = nil) {
    guard !stopped else { return }
    if kind == .video { pendingVideoBytes += frame.payload.count }
    outbox.append((frame, kind, sent))
    pump()
  }

  /// Hands the most urgent queued frame to the core. The core takes it on as it is sent, so the next one goes once it
  /// has.
  private func pump() {
    guard !outboxBusy, !stopped,
          let index = outbox.indices.min(by: { outbox[$0].kind < outbox[$1].kind })
    else { return }
    let item = outbox.remove(at: index)
    outboxBusy = true
    Task { [self] in
      do {
        try await connection.send(frame: item.frame)
        queue.async { [self] in
          outboxBusy = false
          if item.kind == .video { pendingVideoBytes -= item.frame.payload.count }
          item.sent?()
          pump()
        }
      } catch {
        log.info("Relay send failed: \(error.localizedDescription, privacy: .public)")
        queue.async { [self] in stop() }
      }
    }
  }

  private func stop() {
    guard !stopped else { return }
    stopped = true
    input.finish()
    pairingTask = nil
    // An attempt at the code given up halfway uses its code up like a wrong one.
    if case .passkey(_, let round, _, _) = admission {
      log.notice("Client \(self.id.uuidString, privacy: .public) went away in round \(round) of its code attempt")
    }
    if case .passkey = admission { Task { [trust, id] in _ = await trust.codeAttemptFailed(connection: id) } }
    if case .checking = admission { Task { [trust, id] in _ = await trust.codeAttemptFailed(connection: id) } }
    if case .awaitingPassword(paired: true) = admission { Task { [trust] in await trust.passwordAbandoned() } }
    deadlines?.cancel()
    deadlines = nil
    streamer?.stop()
    streamer = nil
    bridge?.stop()
    bridge = nil
    files?.stop()
    files = nil
    CameraFeed.shared.leave(id)
    MicrophoneFeed.shared.leave(id)
    connection.close()
    let wasAdmitted = if case .admitted = admission { true } else { false }
    onFinished(sessionStarted || wasAdmitted, leftDeliberately)
  }
}

private extension SessionOptions {
  /// What this Mac sends for a request. Intel Macs send SDR 4:2:0 only: VideoToolbox offers no 4:4:4 HEVC there, and
  /// their 10-bit encoders aren't probed. The display is made SDR too, so the picture and the screen agree.
  nonisolated var sentByThisMac: SessionOptions {
    #if arch(x86_64)
    var sent = self
    sent.fullChroma = false
    sent.hdr = false
    return sent
    #else
    return self
    #endif
  }
}
