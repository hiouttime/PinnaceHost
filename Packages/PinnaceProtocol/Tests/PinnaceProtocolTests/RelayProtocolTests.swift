import Foundation
@testable import PinnaceProtocol
import Testing

@Test func requestsAreAllowedOnlyInTheirPhases() {
  #expect(ControlRequest.passkeyCommit(round: 0, commitment: Data()).phases == [.admission])
  #expect(ControlRequest.authenticate(password: "pw", client: ClientInfo(name: "iPhone", kind: .iphone)).phases == [.admission])
  #expect(ControlRequest.requestPairing.phases == [.admission, .admitted])
  #expect(ControlRequest.beginSession(options: SessionOptions(
    display: DisplaySize(width: 1, height: 1), maxBitrate: 1, fullChroma: false,
    hdr: false, maxFps: nil, fitsContent: false, videoCodecs: [.h264], audioCodecs: [.opus], audio: false, frameSpread: 1
  ), role: .control).phases == [.admitted])
  #expect(ControlRequest.leave.phases == [.admitted, .starting, .session])
  #expect(ControlRequest.fetchPreview.phases == [.admitted, .session])
  #expect(ControlRequest.fetchThreads(provider: nil).phases == [.admitted, .session])
  #expect(ControlRequest.watchThread(provider: "codex", id: "1").phases == [.admitted, .session])
  #expect(ControlRequest.unwatchThread(provider: "codex", id: "1").phases == [.admitted, .session])
  #expect(ControlRequest.interruptThread(provider: "codex", id: "1").phases == [.admitted, .session])
  #expect(ControlRequest.resizeDisplay(DisplaySize(width: 1, height: 1)).phases == [.session])
  #expect(ControlRequest.unlock(password: "pw", target: .screen).phases == [.session])
  #expect(ControlRequest.setAudio(on: true).phases == [.session])
  #expect(ControlRequest.captureFailed(reason: .denied).phases == [.session])
}

@Test func videoPacketRoundTrip() throws {
  let units = [Data([0x40, 0x01, 0x0C]), Data([0x42, 0x01, 0x01, 0x60]), Data([0x26, 0x01, 0xAF, 0x09])]
  let nalUnits = units.reduce(into: Data()) { data, unit in
    withUnsafeBytes(of: UInt32(unit.count).bigEndian) { data.append(contentsOf: $0) }
    data.append(unit)
  }
  let packet = VideoPacket(keyframe: true, sequence: 0x0A0B_0C0D, sentAt: 0x0102_0304_0506_0708, nalUnits: nalUnits)
  let decoded = try VideoPacket(packet.encode())
  #expect(decoded == packet)
  #expect(decoded.units == units)
  #expect(packet.encode().prefix(13) == Data([1, 0x0A, 0x0B, 0x0C, 0x0D, 1, 2, 3, 4, 5, 6, 7, 8]))
  let header = Data([1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0])
  #expect(throws: WireError.malformed(.video)) { try VideoPacket(Data([1, 2, 3])) }
  #expect(throws: WireError.malformed(.video)) { try VideoPacket(header) }
  #expect(throws: WireError.malformed(.video)) { try VideoPacket(header + Data([0, 0, 0, 0])) }
  #expect(throws: WireError.malformed(.video)) { try VideoPacket(header + Data([0, 0, 0, 5, 1, 2])) }
  #expect(throws: WireError.malformed(.video)) { try VideoPacket(header + Data([0, 0, 0, 1, 1, 0])) }
  #expect(throws: WireError.malformed(.video)) { try VideoPacket(Data([0x81]) + header.dropFirst() + Data([0, 0, 0, 1, 1])) }
  // A packet cut out of a longer buffer reads the same as one that starts its own.
  #expect(try VideoPacket((Data([9, 9]) + packet.encode()).dropFirst(2)) == packet)
}

/// The Swift side of the refusals: each one a reader throws carries the channel it came in on.
@Test func refusedPayloadsAreMalformedOnTheirChannel() {
  #expect(throws: WireError.malformed(.control)) { try ControlRequest.decode(Data([0xA1, 0x18, 0x18, 0xA0])) }
  #expect(throws: WireError.malformed(.input)) { _ = try InputEvent(Data([9])) }
  #expect(throws: WireError.malformed(.blob)) { _ = try Blob(Data([9, 0, 0])) }
  #expect(throws: WireError.malformed(.report)) { _ = try ReceiverReport(Data(count: 23)) }
  #expect(throws: WireError.malformed(.video)) { _ = try VideoPacket(Data([1, 2, 3])) }
}

@Test func menuSeparatorsAreUntitledAndDisabled() {
  let items = [
    MenuItem(title: "Open"),
    MenuItem(title: "", isEnabled: false),
    MenuItem(title: "Recent", submenu: [MenuItem(title: "Clear", isEnabled: false)]),
    MenuItem(title: "", isEnabled: true),
  ]
  #expect(items.map(\.isSeparator) == [false, true, false, false])
}
