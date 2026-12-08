import Foundation
import Network

/// A JSON-RPC connection to the Codex app-server daemon: the one process per `~/.codex` that the `codex` CLI, the
/// ChatGPT app's remote control and Pinnace share, so every client subscribed to a thread sees the same live turn.
/// The daemon speaks WebSocket over a Unix socket, which Network.framework's WebSocket can't, so the framing is here.
actor CodexAppServer {
  enum Incoming: Sendable {
    /// `message` is the whole JSON-RPC message; decode its `params` with `Params`.
    case notification(method: String, message: Data)
    case request(id: RequestID, method: String, message: Data)
    /// The daemon went away, and every subscription with it. The next call connects again.
    case dropped
  }

  static let cli = (
    [".codex/packages/standalone/current/bin/codex", ".local/bin/codex"]
      .map { FileManager.default.homeDirectoryForCurrentUser.appending(path: $0) }
      + [URL(filePath: "/Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex")]
  ).first { FileManager.default.isExecutableFile(atPath: $0.path) }

  /// Notifications and server requests, in the order the daemon sent them, across reconnects.
  nonisolated let incoming: AsyncStream<Incoming>
  private let incomingContinuation: AsyncStream<Incoming>.Continuation
  private let socket: String
  private let queue = DispatchQueue(label: "CodexAppServer")
  private var connection: NWConnection?
  private var connecting: Task<NWConnection, Error>?
  private var pending: [Int: CheckedContinuation<Data, Error>] = [:]
  private var lastID = 0

  init(socket: String = FileManager.default.homeDirectoryForCurrentUser
    .appending(path: ".codex/app-server-control/app-server-control.sock").path)
  {
    self.socket = socket
    (incoming, incomingContinuation) = AsyncStream.makeStream()
  }

  func call<Result: Decodable & Sendable>(_ method: String, _ params: JSON, as _: Result.Type) async throws -> Result {
    let message = try await request(method, params, on: try await connected())
    return try JSONDecoder().decode(Reply<Result>.self, from: message).result
  }

  func call(_ method: String, _ params: JSON) async throws {
    _ = try await request(method, params, on: try await connected())
  }

  func respond(to id: RequestID, _ result: JSON) throws {
    try reply(id, ["result": result])
  }

  func reject(to id: RequestID, code: Int, message: String) throws {
    try reply(id, ["error": ["code": .int(code), "message": .string(message)]])
  }

  /// Throws when the daemon is gone, since the request it answers died with it.
  private func reply(_ id: RequestID, _ body: [String: JSON]) throws {
    guard let connection else { throw AgentError.actionFailed("The Codex app-server isn't connected") }
    send(.text, try JSONEncoder().encode(JSON.object(body.merging(["id": id.json]) { $1 })), on: connection)
  }

  private func connected() async throws -> NWConnection {
    if let connection { return connection }
    if let connecting { return try await connecting.value }
    let task = Task { try await open() }
    connecting = task
    defer { connecting = nil }
    let opened = try await task.value
    connection = opened
    return opened
  }

  /// Connects to the running daemon, starting it once if it isn't there.
  private func open() async throws -> NWConnection {
    if let connection = try? await handshake() { return connection }
    guard let cli = Self.cli else { throw AgentError.appNotInstalled("Codex") }
    let process = Process()
    process.executableURL = cli
    process.arguments = ["app-server", "daemon", "start"]
    try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, Error>) in
      process.terminationHandler = { _ in continuation.resume() }
      do { try process.run() } catch { continuation.resume(throwing: error) }
    }
    return try await handshake()
  }

  private func handshake() async throws -> NWConnection {
    let connection = NWConnection(to: .unix(path: socket), using: .tcp)
    try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, Error>) in
      connection.stateUpdateHandler = { state in
        switch state {
        case .ready:
          connection.stateUpdateHandler = nil
          continuation.resume()
        case .waiting(let error), .failed(let error):
          connection.stateUpdateHandler = nil
          connection.cancel()
          continuation.resume(throwing: error)
        default:
          break
        }
      }
      connection.start(queue: queue)
    }
    let key = Data((0..<16).map { _ in UInt8.random(in: 0...255) }).base64EncodedString()
    let upgrade = "GET /rpc HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
      + "Sec-WebSocket-Key: \(key)\r\nSec-WebSocket-Version: 13\r\n\r\n"
    connection.send(content: Data(upgrade.utf8), completion: .contentProcessed { _ in })
    var head: [UInt8] = []
    while head.firstRange(of: [13, 10, 13, 10]) == nil {
      head += try await Self.receive(connection)
    }
    let end = head.firstRange(of: [13, 10, 13, 10])!.upperBound
    guard String(decoding: head[..<end], as: UTF8.self).hasPrefix("HTTP/1.1 101") else {
      connection.cancel()
      throw AgentError.actionFailed("Codex app-server refused the WebSocket upgrade")
    }
    Task { await read(connection, WebSocketReader(buffer: Array(head[end...]))) }
    _ = try await request(
      "initialize",
      ["clientInfo": ["name": "pinnace", "version": "1"], "capabilities": ["experimentalApi": true]],
      on: connection
    )
    send(.text, try JSONEncoder().encode(JSON.object(["method": "initialized"])), on: connection)
    return connection
  }

  private func request(_ method: String, _ params: JSON, on connection: NWConnection) async throws -> Data {
    lastID += 1
    let id = lastID
    let body = try JSONEncoder().encode(JSON.object(["id": .int(id), "method": .string(method), "params": params]))
    Task { try? await Task.sleep(for: .seconds(30)); expire(id) }
    return try await withCheckedThrowingContinuation { continuation in
      pending[id] = continuation
      send(.text, body, on: connection)
    }
  }

  /// Fails a request the daemon hasn't answered in 30 s. One it did answer is no longer pending, so this does nothing.
  private func expire(_ id: Int) {
    pending.removeValue(forKey: id)?.resume(throwing: AgentError.actionFailed("The Codex app-server didn't answer"))
  }

  private func read(_ connection: NWConnection, _ reader: WebSocketReader) async {
    var reader = reader
    do {
      while true {
        while let frame = reader.next() {
          switch frame {
          case .message(let message): dispatch(Data(message))
          case .ping(let payload): send(.pong, Data(payload), on: connection)
          case .close: throw AgentError.actionFailed("Codex app-server closed the connection")
          }
        }
        reader.buffer += try await Self.receive(connection)
      }
    } catch {
      connection.cancel()
      pending.values.forEach { $0.resume(throwing: error) }
      pending = [:]
      guard self.connection === connection else { return }
      self.connection = nil
      incomingContinuation.yield(.dropped)
    }
  }

  private func dispatch(_ message: Data) {
    guard let envelope = try? JSONDecoder().decode(Envelope.self, from: message) else { return }
    switch (envelope.id, envelope.method) {
    case (let id?, let method?):
      incomingContinuation.yield(.request(id: id, method: method, message: message))
    case (.int(let id)?, nil):
      let continuation = pending.removeValue(forKey: id)
      if let error = envelope.error {
        continuation?.resume(throwing: AgentError.actionFailed(error.message))
        return
      }
      continuation?.resume(returning: message)
    case (nil, let method?):
      incomingContinuation.yield(.notification(method: method, message: message))
    default:
      break
    }
  }

  private func send(_ opcode: WebSocketReader.Opcode, _ payload: Data, on connection: NWConnection) {
    connection.send(content: WebSocketReader.frame(opcode, Array(payload)), completion: .contentProcessed { _ in })
  }

  private static func receive(_ connection: NWConnection) async throws -> [UInt8] {
    try await withCheckedThrowingContinuation { continuation in
      connection.receive(minimumIncompleteLength: 1, maximumLength: 1 << 20) { data, _, _, error in
        if let error { return continuation.resume(throwing: error) }
        guard let data, !data.isEmpty else {
          return continuation.resume(throwing: AgentError.actionFailed("Codex app-server closed the connection"))
        }
        continuation.resume(returning: Array(data))
      }
    }
  }
}

/// Splits a server's WebSocket byte stream into messages (RFC 6455), and frames a client's.
struct WebSocketReader {
  enum Opcode: UInt8 {
    case continuation = 0, text = 1, binary = 2, close = 8, ping = 9, pong = 10
  }

  enum Frame: Equatable {
    case message([UInt8])
    case ping([UInt8])
    case close
  }

  var buffer: [UInt8]
  private var fragments: [UInt8] = []

  init(buffer: [UInt8]) {
    self.buffer = buffer
  }

  mutating func next() -> Frame? {
    guard buffer.count >= 2 else { return nil }
    let shortLength = Int(buffer[1] & 0x7F)
    let lengthBytes = shortLength == 126 ? 2 : shortLength == 127 ? 8 : 0
    let masked = buffer[1] & 0x80 != 0
    let header = 2 + lengthBytes + (masked ? 4 : 0)
    guard buffer.count >= header else { return nil }
    let length = lengthBytes == 0 ? shortLength : buffer[2..<2 + lengthBytes].reduce(0) { $0 << 8 | Int($1) }
    guard buffer.count >= header + length else { return nil }
    let payload = masked
      ? buffer[header..<header + length].enumerated().map { $1 ^ buffer[header - 4 + $0 % 4] }
      : Array(buffer[header..<header + length])
    let opcode = Opcode(rawValue: buffer[0] & 0x0F)
    let isFinal = buffer[0] & 0x80 != 0
    buffer.removeFirst(header + length)
    switch opcode {
    case .close: return .close
    case .ping: return .ping(payload)
    case .pong, nil: return next()
    case .continuation, .text, .binary:
      fragments += payload
      guard isFinal else { return next() }
      defer { fragments = [] }
      return .message(fragments)
    }
  }

  /// A client's frame, which RFC 6455 has masked.
  static func frame(_ opcode: Opcode, _ payload: [UInt8]) -> Data {
    let mask = (0..<4).map { _ in UInt8.random(in: 0...255) }
    let length: [UInt8] = switch payload.count {
    case ..<126: [0x80 | UInt8(payload.count)]
    case ..<65536: [0x80 | 126, UInt8(payload.count >> 8), UInt8(payload.count & 0xFF)]
    default: [0x80 | 127] + (0..<8).reversed().map { UInt8(truncatingIfNeeded: payload.count >> ($0 * 8)) }
    }
    return Data([0x80 | opcode.rawValue] + length + mask + payload.enumerated().map { $1 ^ mask[$0 % 4] })
  }
}

/// A JSON value for request parameters, written as literals.
enum JSON: Codable, Sendable, ExpressibleByStringLiteral, ExpressibleByBooleanLiteral, ExpressibleByIntegerLiteral,
  ExpressibleByArrayLiteral, ExpressibleByDictionaryLiteral
{
  case null
  case bool(Bool)
  case int(Int)
  case double(Double)
  case string(String)
  case array([JSON])
  case object([String: JSON])

  init(stringLiteral value: String) { self = .string(value) }
  init(booleanLiteral value: Bool) { self = .bool(value) }
  init(integerLiteral value: Int) { self = .int(value) }
  init(arrayLiteral elements: JSON...) { self = .array(elements) }
  init(dictionaryLiteral elements: (String, JSON)...) { self = .object(Dictionary(uniqueKeysWithValues: elements)) }

  init(from decoder: any Decoder) throws {
    let container = try decoder.singleValueContainer()
    self = if container.decodeNil() { .null }
      else if let value = try? container.decode(Bool.self) { .bool(value) }
      else if let value = try? container.decode(Int.self) { .int(value) }
      else if let value = try? container.decode(Double.self) { .double(value) }
      else if let value = try? container.decode(String.self) { .string(value) }
      else if let value = try? container.decode([JSON].self) { .array(value) }
      else { .object(try container.decode([String: JSON].self)) }
  }

  func encode(to encoder: any Encoder) throws {
    var container = encoder.singleValueContainer()
    switch self {
    case .null: try container.encodeNil()
    case .bool(let value): try container.encode(value)
    case .int(let value): try container.encode(value)
    case .double(let value): try container.encode(value)
    case .string(let value): try container.encode(value)
    case .array(let value): try container.encode(value)
    case .object(let value): try container.encode(value)
    }
  }
}

/// A JSON-RPC id, which the daemon may send as either.
enum RequestID: Decodable, Hashable, Sendable {
  case int(Int)
  case string(String)

  init(from decoder: any Decoder) throws {
    let container = try decoder.singleValueContainer()
    self = if let value = try? container.decode(Int.self) { .int(value) } else { .string(try container.decode(String.self)) }
  }

  var json: JSON {
    switch self {
    case .int(let value): .int(value)
    case .string(let value): .string(value)
    }
  }
}

struct Params<Value: Decodable>: Decodable {
  let params: Value
}

private struct Reply<Result: Decodable>: Decodable {
  let result: Result
}

private struct Envelope: Decodable {
  struct Problem: Decodable {
    let message: String
  }

  let id: RequestID?
  let method: String?
  let error: Problem?
}
