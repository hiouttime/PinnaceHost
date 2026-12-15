import Foundation
import PinnaceCore
import Testing

/// The Rust core as the apps will call it: a host listening on loopback, a client's path group finding it by the host's
/// key, and frames crossing both ways from Swift's own executors. What the bindings do is checked in
/// `Host/Core/ffi/tests/bindings.rs`; this is the generated Swift around them.
struct BindingTests {
  @Test func framesCrossBothWays() async throws {
    let host = try Identity.generate()
    let client = try Identity.generate()
    let listener = try await Listener.bind(identity: host, port: 0)
    async let accepting = listener.accept()
    let group = try PathGroup(identity: client, hostKeys: [host.key()])
    try await group.addAddress(host: "localhost", port: listener.port())
    let connected = try await group.connect()
    let accepted = try await accepting

    #expect(connected.carrier() == .quic)
    #expect(accepted.peerKey() == client.key())
    #expect(try await connected.recv().channel == .bottle)

    let request = Frame(channel: .control, payload: Data("hello from the phone".utf8))
    try await connected.send(frame: request)
    #expect(try await accepted.recv() == request)

    accepted.admit()
    let reply = Frame(channel: .control, payload: Data(repeating: 7, count: 300_000))
    try await accepted.send(frame: reply)
    #expect(try await connected.recv() == reply)

    async let waiting = accepted.recv()
    try await Task.sleep(for: .milliseconds(100))
    accepted.close()
    do {
      _ = try await waiting
      Issue.record("recv went on after close")
    } catch PinnaceError.Closed {}
    listener.close()
  }
}
