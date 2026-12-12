import Darwin
import Dispatch
import dnssd
import Foundation
import Network
import os
import PinnaceCore
import PinnaceHostKit
import PinnaceProtocol

private nonisolated let log = Logger.host("DeviceBridge")

/// Lets Xcode on this Mac install to and debug a phone that is away, through the phone's session. A prototype, on with
/// `defaults write <host bundle id> deviceBridge -bool YES`; the phone must have been paired with this Mac's Xcode.
///
/// Xcode finds a phone by its `_remotepairing._tcp` advert on the Wi‑Fi, pairs over the advert's port, then dials a
/// tunnel port the phone picks for that pairing. The phone gives its advert over its session, which is published again
/// at this Mac's address, and each port Xcode dials there is relayed over the tunnel channel to the same port of the
/// phone, which reaches itself through a loopback VPN (`Host/Protocol/v1.md`, section 8).
///
/// Confined to the session's queue.
nonisolated final class DeviceBridge: @unchecked Sendable {
  /// The phone's advert as it last gave it, for the next time it is published: publishing it at once would make Xcode
  /// pair again. The phone renames it every half minute; one a minute or two old still finds it, but remotepairingd
  /// ignored one the phone had last announced 26 minutes before.
  var advert: PairingAdvert

  private let queue: DispatchQueue
  /// Hands a message to the session's outbox, with what to do once it went.
  private let send: (TunnelMessage, (@Sendable () -> Void)?) -> Void
  private var lan: LAN
  private var stopped = false

  /// The port Xcode pairs over, which the published advert names.
  private var controlPort: UInt16?
  /// The advert's registration with mDNSResponder, which withdraws it when this process ends.
  private var standIn: DNSServiceRef?
  /// The host the advert names, at this Mac's address.
  private let standInName = "pinnace-bridge-\(String(UInt32.random(in: 0...UInt32.max), radix: 16)).local"
  private var watcher: Process?
  /// Each relay, by the phone's port it goes to.
  private var relays: [UInt16: NWListener] = [:]
  /// Each stream's connection, the phone's port it goes to, and the bytes it moved both ways.
  private var streams: [UInt32: (connection: NWConnection, port: UInt16, moved: Int)] = [:]
  private var nextStream: UInt32 = 0

  /// Starts the bridge for the phone that connected from `address` and gave `advert`, unless it is off, the phone is on
  /// this Mac's network, where Xcode finds it itself, or this Mac is on no Wi‑Fi or Ethernet. Called on `queue`.
  init?(
    address: String,
    advert: PairingAdvert,
    queue: DispatchQueue,
    send: @escaping (TunnelMessage, (@Sendable () -> Void)?) -> Void
  ) {
    guard UserDefaults.standard.bool(forKey: "deviceBridge") else { return nil }
    guard let lan = LAN.current() else {
      log.notice("No Wi‑Fi or Ethernet address for Xcode to find the phone at")
      return nil
    }
    guard !lan.holds(address) else {
      log.info("The phone at \(address, privacy: .public) is on this Mac's network, where Xcode finds it itself")
      return nil
    }
    self.advert = advert
    self.queue = queue
    self.send = send
    self.lan = lan
    // Off the session's queue: probing an address that an interface doesn't reach waits out a timeout.
    DispatchQueue.global().async { [weak self, queue] in
      let reachable = lan.reachable()
      queue.async { [weak self] in
        guard let self, !stopped else { return }
        self.lan = reachable
        relay(on: 0, to: advert.port) { [weak self] port in
          guard let self, controlPort == nil else { return }
          controlPort = port
          announce()
          log.info("Published advert \(self.advert.name, privacy: .public) at \(self.lan.ip.debugDescription, privacy: .public):\(port)")
        }
        watch()
      }
    }
  }

  /// Takes a tunnel frame from the phone, which the session has checked isn't an `open`.
  func receive(_ message: TunnelMessage) {
    switch message {
    case .open:
      break
    case .data(let stream, let bytes):
      streams[stream]?.moved += bytes.count
      streams[stream]?.connection.send(content: bytes, completion: .idempotent)
    case .close(let stream):
      guard let connection = streams.removeValue(forKey: stream)?.connection else { break }
      log.info("The phone ended stream \(stream)")
      // After what the phone sent before it has gone.
      connection.send(content: nil, contentContext: .finalMessage, isComplete: true, completion: .contentProcessed { _ in
        connection.cancel()
      })
    }
  }

  /// Ends every stream, telling the phone, and withdraws the advert.
  func stop() {
    guard !stopped else { return }
    stopped = true
    streams.keys.forEach(end)
    relays.values.forEach { $0.cancel() }
    standIn.map(DNSServiceRefDeallocate)
    watcher?.terminate()
  }

  /// Publishes the advert, afresh if it was already, which makes Xcode pair again. It gets a host of its own at this
  /// Mac's address, as `dns-sd -P` does: Network framework only advertises this Mac's own name, which Xcode may reach
  /// at an address the relays aren't on. remotepairingd ignores an advert published to this Mac alone. With a second
  /// interface on the same network the advert comes back on it too, and Xcode dials from whichever it resolved it on.
  private func announce() {
    guard !stopped, let controlPort else { return }
    standIn.map(DNSServiceRefDeallocate)
    standIn = nil
    var connection: DNSServiceRef?
    guard DNSServiceCreateConnection(&connection) == kDNSServiceErr_NoError, let connection else {
      return log.error("Couldn't reach mDNSResponder")
    }
    let interface = if_nametoindex(lan.interface)
    var record: DNSRecordRef?
    lan.ip.rawValue.withUnsafeBytes {
      _ = DNSServiceRegisterRecord(
        connection, &record, DNSServiceFlags(kDNSServiceFlagsUnique), interface, standInName, UInt16(kDNSServiceType_A),
        UInt16(kDNSServiceClass_IN), 4, $0.baseAddress, 120, { _, _, _, error, _ in
          if error != kDNSServiceErr_NoError { log.error("The stand-in's address wasn't published: \(error)") }
        }, nil
      )
    }
    // TXT strings, each after its length.
    let txt = advert.txt.reduce(into: Data()) { data, entry in
      data.append(UInt8(entry.utf8.count))
      data.append(contentsOf: entry.utf8)
    }
    // A registration on a shared connection starts out as that connection. The advert keeps the phone's name, or fails.
    var service: DNSServiceRef? = connection
    txt.withUnsafeBytes {
      _ = DNSServiceRegister(
        &service, DNSServiceFlags(kDNSServiceFlagsShareConnection | kDNSServiceFlagsNoAutoRename), interface,
        advert.name, "_remotepairing._tcp", "local", standInName, controlPort.bigEndian, UInt16(txt.count),
        $0.baseAddress, { _, _, error, _, _, _, _ in
          if error != kDNSServiceErr_NoError { log.error("The stand-in advert wasn't published: \(error)") }
        }, nil
      )
    }
    DNSServiceSetDispatchQueue(connection, queue)
    standIn = connection
  }

  /// Follows remotepairingd's log for the tunnel port each pairing is given: its `tunnel-N: Got tunnel endpoint:
  /// '<address>:<port>'` for the phone published at this Mac's address. It writes IPv6 ports after a dot; IPv4 ones are
  /// taken after either. `log stream` refuses a user who isn't an admin.
  private func watch() {
    let process = Process()
    process.executableURL = URL(fileURLWithPath: "/usr/bin/log")
    process.arguments = [
      "stream", "--style", "ndjson", "--predicate",
      #"process == "remotepairingd" AND (processImagePath BEGINSWITH "/System/" OR processImagePath BEGINSWITH "/Library/Apple/") AND eventMessage CONTAINS "Got tunnel endpoint""#,
    ]
    let pipe = Pipe()
    process.standardOutput = pipe
    process.standardError = FileHandle.nullDevice
    guard (try? process.run()) != nil else { return log.error("Couldn't run log stream") }
    watcher = process
    Task { [weak self, queue, address = lan.ip.debugDescription, output = pipe.fileHandleForReading] in
      do {
        for try await line in output.bytes.lines {
          guard let match = line.firstMatch(of: /tunnel-\d+: Got tunnel endpoint: '([0-9.]+?)(?:%[^' ]*)?[:.](\d+)'/),
                match.1 == address, let port = UInt16(match.2) else { continue }
          queue.async { [weak self] in self?.tunnelGiven(port) }
        }
      } catch {
        log.error("Lost remotepairingd's log: \(error.localizedDescription, privacy: .public)")
      }
    }
  }

  /// Relays the tunnel port Xcode was given and the 16 after it, which the phone hands out in turn. Xcode dials the
  /// port at once, before its relay is up, so the advert is published afresh to make it pair again.
  private func tunnelGiven(_ port: UInt16) {
    guard !stopped else { return }
    let ready = relays[port] != nil
    (port...(port > .max - 16 ? .max : port + 16)).filter { relays[$0] == nil }.forEach { relay(on: $0, to: $0) }
    log.info("Tunnel port \(port) given, \(ready ? "relayed already" : "publishing the advert afresh", privacy: .public)")
    if !ready { announce() }
  }

  /// Listens on `port` of this Mac's address, or any free one for 0, and carries each connection to `devicePort` of
  /// the phone. `ready` gets the port once listening.
  private func relay(on port: UInt16, to devicePort: UInt16, ready: (@Sendable (UInt16) -> Void)? = nil) {
    let parameters = NWParameters.tcp
    parameters.requiredLocalEndpoint = .hostPort(host: .ipv4(lan.ip), port: NWEndpoint.Port(rawValue: port) ?? .any)
    guard let listener = try? NWListener(using: parameters) else { return log.error("Couldn't listen on port \(port)") }
    listener.newConnectionHandler = { [weak self] connection in self?.accept(connection, to: devicePort) }
    listener.stateUpdateHandler = { [weak listener] state in
      switch state {
      case .ready:
        if let bound = listener?.port?.rawValue { ready?(bound) }
      case .failed(let error):
        log.error("Relay on port \(port) failed: \(error.localizedDescription, privacy: .public)")
      default:
        break
      }
    }
    listener.start(queue: queue)
    relays[devicePort] = listener
  }

  private func accept(_ connection: NWConnection, to devicePort: UInt16) {
    // The relay is on an address the Wi‑Fi reaches; only remotepairingd on this Mac is let through. With Wi‑Fi and
    // Ethernet on one network it dials from whichever it resolved the advert on, or through the router (`LAN.own`).
    guard !stopped, case .hostPort(host: .ipv4(let ip), port: _) = connection.endpoint, lan.own.contains(ip.rawValue) else {
      log.notice("Refused \(connection.endpoint.debugDescription, privacy: .public) on the relay to port \(devicePort)")
      return connection.cancel()
    }
    // remotepairingd adds a standby connection to the tunnel each time it rebuilds the control channel, about every
    // 39 s, and never closes one. Past 8 the oldest that has moved next to nothing makes room; the live one moves
    // heartbeats.
    let tunnel = streams.filter { $0.value.port != advert.port }
    if devicePort != advert.port, tunnel.count >= 8, let idle = tunnel.filter({ $0.value.moved < 16 << 10 }).keys.min() {
      log.info("Ending standby stream \(idle) to make room")
      end(idle)
    }
    nextStream &+= 1
    let stream = nextStream
    streams[stream] = (connection, devicePort, 0)
    log.info("Stream \(stream) from \(connection.endpoint.debugDescription, privacy: .public) to the phone's port \(devicePort)")
    connection.start(queue: queue)
    send(.open(stream: stream, port: devicePort), nil)
    read(stream, from: connection)
  }

  /// Reads the next chunk only once the last one went, so an install waits for the phone's link rather than filling
  /// memory.
  private func read(_ stream: UInt32, from connection: NWConnection) {
    connection.receive(minimumIncompleteLength: 1, maximumLength: TunnelMessage.maxData) { [weak self] data, _, complete, error in
      guard let self, streams[stream] != nil else { return }
      let more = !complete && error == nil
      guard let data, !data.isEmpty else { return more ? read(stream, from: connection) : end(stream) }
      streams[stream]?.moved += data.count
      send(.data(stream: stream, bytes: data)) { [weak self] in
        guard let self, streams[stream] != nil else { return }
        more ? read(stream, from: connection) : end(stream)
      }
    }
  }

  /// Ends a stream from this side and tells the phone.
  private func end(_ stream: UInt32) {
    guard let connection = streams.removeValue(forKey: stream)?.connection else { return }
    connection.cancel()
    send(.close(stream: stream), nil)
  }
}

/// This Mac's IPv4 on its Wi‑Fi or Ethernet, where Xcode looks for phones.
private nonisolated struct LAN {
  /// An address of this Mac with its mask, IPv4 or IPv6, each in network order.
  struct Subnet {
    let ip: Data
    let mask: Data

    func contains(_ other: Data) -> Bool {
      other.count == ip.count && zip(zip(other, ip), mask).allSatisfy { $0.0 & $1 == $0.1 & $1 }
    }
  }

  var interface: String
  var ip: IPv4Address
  /// The `en` interfaces up on this network, this one among them, each with its IPv4.
  let members: [(name: String, ip: IPv4Address)]
  /// The IPv4 addresses remotepairingd's connections come from: this Mac's, on any interface, and any that one between
  /// its interfaces arrives from.
  var own: Set<Data>
  /// The networks of this Mac's Wi‑Fi and Ethernet.
  let networks: [Subnet]

  /// Whether `address` is on this Mac's own network, where Xcode finds the phone without a stand-in. An IPv6 address
  /// in the dual-stack form is an IPv4 one.
  func holds(_ address: String) -> Bool {
    let v6 = IPv6Address(address)
    guard let ip = v6?.asIPv4?.rawValue ?? v6?.rawValue ?? IPv4Address(address)?.rawValue else { return false }
    return v6?.isLinkLocal == true || networks.contains { $0.contains(ip) }
  }

  /// This network at the first member's address that a connection from every member carries data both ways to, or as
  /// it is if there's none. With Wi‑Fi and Ethernet on one network, Xcode dials from either, and a connection from
  /// one to the other's address may go wrong: from the Wi‑Fi to the Ethernet's it delivers what it sends but nothing
  /// sent back reaches it, and from the Ethernet to the Wi‑Fi's it may go through the router, arriving from its address.
  func reachable() -> LAN {
    guard members.count > 1 else { return self }
    return members.lazy.compactMap { target -> LAN? in
      let arrivals = members.compactMap { Self.arrival(from: $0.name, to: target.ip) }
      guard arrivals.count == members.count else { return nil }
      var lan = self
      lan.interface = target.name
      lan.ip = target.ip
      lan.own.formUnion(arrivals)
      return lan
    }.first ?? self
  }

  /// The address that a connection made from `interface` to `ip`, an address of this Mac, arrives from, if it carries
  /// a byte each way, each within a second.
  private static func arrival(from interface: String, to ip: IPv4Address) -> Data? {
    let listener = socket(AF_INET, SOCK_STREAM, 0)
    let client = socket(AF_INET, SOCK_STREAM, 0)
    defer {
      close(listener)
      close(client)
    }
    var address = sockaddr_in()
    address.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
    address.sin_family = sa_family_t(AF_INET)
    address.sin_addr = ip.rawValue.withUnsafeBytes { $0.loadUnaligned(as: in_addr.self) }
    var length = socklen_t(MemoryLayout<sockaddr_in>.size)
    var index = if_nametoindex(interface)
    var seconds: Int32 = 1
    var timeout = timeval(tv_sec: 1, tv_usec: 0)
    var byte: UInt8 = 1
    let connected = withUnsafeMutablePointer(to: &address) {
      $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { address in
        bind(listener, address, length) == 0 && listen(listener, 1) == 0 && getsockname(listener, address, &length) == 0
          && setsockopt(client, IPPROTO_IP, IP_BOUND_IF, &index, socklen_t(MemoryLayout.size(ofValue: index))) == 0
          && setsockopt(client, IPPROTO_TCP, TCP_CONNECTIONTIMEOUT, &seconds, socklen_t(MemoryLayout.size(ofValue: seconds))) == 0
          && connect(client, address, length) == 0
      }
    }
    guard connected, send(client, &byte, 1, 0) == 1 else { return nil }
    // The connection's other end lands in `address`.
    let accepted = withUnsafeMutablePointer(to: &address) {
      $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { accept(listener, $0, &length) }
    }
    defer { close(accepted) }
    [client, accepted].forEach { setsockopt($0, SOL_SOCKET, SO_RCVTIMEO, &timeout, socklen_t(MemoryLayout.size(ofValue: timeout))) }
    guard recv(accepted, &byte, 1, 0) == 1, send(accepted, &byte, 1, 0) == 1, recv(client, &byte, 1, 0) == 1 else { return nil }
    return withUnsafeBytes(of: address.sin_addr) { Data($0) }
  }

  /// en0's, or else the first other `en` interface's that is up, leaving out self-assigned addresses.
  static func current() -> LAN? {
    var list: UnsafeMutablePointer<ifaddrs>?
    guard getifaddrs(&list) == 0, let first = list else { return nil }
    defer { freeifaddrs(list) }
    let up = UInt32(IFF_UP | IFF_RUNNING)
    let all = sequence(first: first) { $0.pointee.ifa_next }.compactMap { pointer -> (name: String, network: Subnet, up: Bool)? in
      let item = pointer.pointee
      guard let address = item.ifa_addr, let mask = item.ifa_netmask else { return nil }
      let family = Int32(address.pointee.sa_family)
      let bytes = { (socket: UnsafeMutablePointer<sockaddr>) -> Data? in
        switch family {
        case AF_INET: socket.withMemoryRebound(to: sockaddr_in.self, capacity: 1) { withUnsafeBytes(of: $0.pointee.sin_addr) { Data($0) } }
        case AF_INET6: socket.withMemoryRebound(to: sockaddr_in6.self, capacity: 1) { withUnsafeBytes(of: $0.pointee.sin6_addr) { Data($0) } }
        default: nil
        }
      }
      guard let ip = bytes(address), let mask = bytes(mask) else { return nil }
      return (String(cString: item.ifa_name), Subnet(ip: ip, mask: mask), item.ifa_flags & up == up)
    }
    let lan = all.filter { $0.up && $0.name.hasPrefix("en") }
    let found = lan.compactMap { entry in IPv4Address(entry.network.ip).map { (name: entry.name, ip: $0, network: entry.network) } }
      .filter { $0.ip.rawValue.prefix(2) != Data([169, 254]) }
    guard let chosen = found.first(where: { $0.name == "en0" }) ?? found.first else { return nil }
    return LAN(
      interface: chosen.name,
      ip: chosen.ip,
      members: found.filter { chosen.network.contains($0.ip.rawValue) }.map { (name: $0.name, ip: $0.ip) },
      own: Set(all.map(\.network.ip).filter { $0.count == 4 }),
      networks: lan.map(\.network)
    )
  }
}
