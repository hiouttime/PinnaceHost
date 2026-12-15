import Foundation
import PinnaceProtocol
import Testing

@Test func greetingForEachClientLayout() throws {
  let host = HostInfo(
    computerName: "Mac", platform: .macos, version: "0.1.7", features: [.launcher],
    agentProviders: [], controller: "iPad", locked: MacUser(name: "Ann", picture: nil, computerName: "Mac"),
    update: "0.1.8"
  )
  let legacy = HostControlCodec(legacy: true)
  let current = HostControlCodec(legacy: false)
  let payload = try #require(legacy.encode(.hello(host: host)))
  // v0.1.6 has controller at 3 and locked at 4; no version, update or empty provider list.
  #expect(payload == Data([
    0xa1, 0x00, 0xa1, 0x00, 0xa5, 0x00, 0x63, 0x4d, 0x61, 0x63,
    0x01, 0x00, 0x02, 0x81, 0x00, 0x03, 0x64, 0x69, 0x50, 0x61, 0x64,
    0x04, 0xa2, 0x00, 0x63, 0x41, 0x6e, 0x6e, 0x02, 0x63, 0x4d, 0x61, 0x63,
  ]))
  #expect(current.encode(.hello(host: host)) == ControlResponse.hello(host: host).encode())
  #expect(legacy.encode(.pasteboard(text: "local")) == nil)
  #expect(current.encode(.pasteboard(text: "local")) != nil)
  let cursor = Blob.cursor(png: Data([0x89, 0x50]))
  #expect(legacy.encode(cursor) == nil)
  #expect(current.encode(cursor) == cursor.encode())
  let preview = Blob.preview(jpeg: Data([0xff, 0xd8]))
  #expect(legacy.encode(preview) == preview.encode())
  #expect(legacy.encode(.authenticationFailed(reason: .pairingClosed)) ==
    current.encode(.authenticationFailed(reason: .pairingClosed)))
}

@Test func legacyStreamChangesAreScopedToOneConnection() throws {
  var first = HostControlCodec(legacy: true)
  var second = HostControlCodec(legacy: true)
  var current = HostControlCodec(legacy: false)
  // The legacy beginSession test vector with the optional maxFps set to 30.
  let begin = Data([
    0xa1, 6, 0xa2, 0, 0xa9, 0, 0xa2, 0, 0x19, 4, 0x9c, 1, 0x19, 9, 0xfc,
    1, 0x1a, 1, 0x31, 0x2d, 0, 2, 0xf5, 3, 0xf4, 4, 0x18, 30,
    5, 0xf5, 6, 0x82, 0, 1, 7, 0x82, 0, 1, 8, 0xf5, 1, 0,
  ])
  let request = first.decode(begin)
  guard case .beginSession(let options, .control) = request else {
    Issue.record("Expected the legacy session options")
    return
  }
  #expect(request?.phases() == [.admitted])
  #expect(options.display == DisplayRequest(size: .init(width: 1180, height: 2556), mode: .windowed, scale: 2))
  #expect(current.decode(begin) == nil)
  let rate = Data([0xa1, 10, 0xa1, 0, 0x19, 0x03, 0xe8])
  var stream = StreamOptions(maxBitrate: 1000, maxFps: 30, frameSpread: 1, fitsContent: true, audio: true)
  #expect(first.decode(rate) == .setStream(stream))
  #expect(second.decode(rate) == nil)
  #expect(current.decode(rate) == nil)
  stream.audio = false
  #expect(first.decode(Data([0xa1, 0x18, 24, 0xa1, 0, 0xf4])) == .setStream(stream))
  stream.fitsContent = false
  #expect(first.decode(Data([0xa1, 11, 0xa1, 0, 0xf4])) == .setStream(stream))
  let modern = ControlRequest.setStream(stream)
  #expect(current.decode(modern.encode()) == modern)
  #expect(first.decode(modern.encode()) == nil)
  #expect(first.decode(Data([0xa1, 0x18, 44, 0xa0])) == .leave)
  #expect(current.decode(Data([0xa1, 0x18, 44, 0xa0])) == nil)
}
