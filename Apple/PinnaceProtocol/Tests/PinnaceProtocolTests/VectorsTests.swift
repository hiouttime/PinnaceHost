import Foundation
@testable import PinnaceProtocol
import Testing

/// The shared vectors, `Host/Protocol/vectors/v1.json`, read through the bindings: every example decodes and encodes back
/// to its bytes on this side of UniFFI too. The Rust codec writes the file; regenerate it after a deliberate protocol change with
/// `PINNACE_WRITE_VECTORS=1 cargo test -p pinnace-ffi --test vectors vectors_file_is_what_the_encoders_write` in
/// `Host/Core`.
private let vectorsFile = URL(filePath: #filePath)
  .deletingLastPathComponent()
  .appending(path: "../../../../Protocol/vectors/v1.json")
  .standardizedFileURL

@Test func vectorMessagesRoundTripThroughTheBindings() throws {
  let vectors = try Vectors.load()
  for message in vectors.messages {
    let bytes = try #require(Data(hex: message.cbor))
    let encoded: Data? = switch message.direction {
    case "request": decodeRequest(payload: bytes)?.encode()
    case "response": decodeResponse(payload: bytes)?.encode()
    default: nil
    }
    #expect(encoded == bytes, "\(message.direction) \(message.cbor)")
  }
}

@Test func vectorSimulatorsMessagesRoundTripThroughTheBindings() throws {
  for example in try Vectors.load().simulators {
    let bytes = try #require(Data(hex: example.message))
    let encoded: Data? = switch example.direction {
    case "request": decodeSimulatorsRequest(message: bytes)?.encode()
    case "response": decodeSimulatorsResponse(message: bytes)?.encode()
    default: nil
    }
    #expect(encoded == bytes, "\(example.direction) \(example.message)")
  }
}

@Test func vectorPayloadsRoundTripThroughTheBindings() throws {
  let vectors = try Vectors.load()
  for input in vectors.inputs {
    let bytes = try #require(Data(hex: input.payload))
    #expect(decodeInput(payload: bytes)?.encode() == bytes, "input \(input.payload)")
  }
  for blob in vectors.blobs {
    let bytes = try #require(Data(hex: blob.payload))
    #expect(decodeBlob(payload: bytes)?.encode() == bytes, "blob \(blob.payload)")
  }
  for tunnel in vectors.tunnels {
    let bytes = try #require(Data(hex: tunnel.payload))
    #expect(decodeTunnel(payload: bytes)?.encode() == bytes, "tunnel \(tunnel.payload)")
  }
  for file in vectors.files {
    let bytes = try #require(Data(hex: file.payload))
    #expect(decodeFile(payload: bytes)?.encode() == bytes, "file \(file.payload)")
  }
  for packet in vectors.videoPackets {
    let bytes = try #require(Data(hex: packet.payload))
    #expect(VideoPacket(bytes)?.encode() == bytes, "video packet \(packet.payload)")
  }
}

/// The parts of the file read here; the rest is the Rust core's to check.
private struct Vectors: Decodable {
  struct Message: Decodable {
    var direction: String
    var cbor: String
  }

  struct PortholeMessage: Decodable {
    var direction: String
    var message: String
  }

  struct Payload: Decodable {
    var payload: String
  }

  var messages: [Message]
  var simulators: [PortholeMessage]
  var inputs: [Payload]
  var blobs: [Payload]
  var tunnels: [Payload]
  var files: [Payload]
  var videoPackets: [Payload]

  static func load() throws -> Vectors {
    try JSONDecoder().decode(Vectors.self, from: Data(contentsOf: vectorsFile))
  }
}

private extension Data {
  init?(hex: String) {
    let digits = Array(hex.utf8)
    guard digits.count.isMultiple(of: 2) else { return nil }
    var bytes = [UInt8]()
    for index in stride(from: 0, to: digits.count, by: 2) {
      guard let byte = UInt8(String(decoding: digits[index...index + 1], as: UTF8.self), radix: 16) else { return nil }
      bytes.append(byte)
    }
    self.init(bytes)
  }
}
