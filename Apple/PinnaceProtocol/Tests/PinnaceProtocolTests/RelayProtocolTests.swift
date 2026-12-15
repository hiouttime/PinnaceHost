import Foundation
@testable import PinnaceProtocol
import Testing

@Test func videoPacketRoundTrip() throws {
  let units = [Data([0x40, 0x01, 0x0C]), Data([0x42, 0x01, 0x01, 0x60]), Data([0x26, 0x01, 0xAF, 0x09])]
  let nalUnits = units.reduce(into: Data()) { data, unit in
    withUnsafeBytes(of: UInt32(unit.count).bigEndian) { data.append(contentsOf: $0) }
    data.append(unit)
  }
  let packet = VideoPacket(keyframe: true, sequence: 0x0A0B_0C0D, sentAt: 0x0102_0304_0506_0708, nalUnits: nalUnits)
  let decoded = try #require(VideoPacket(packet.encode()))
  #expect(decoded == packet)
  #expect(decoded.units == units)
  #expect(packet.encode().prefix(13) == Data([1, 0x0A, 0x0B, 0x0C, 0x0D, 1, 2, 3, 4, 5, 6, 7, 8]))
  let header = Data([1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0])
  #expect(VideoPacket(Data([1, 2, 3])) == nil)
  #expect(VideoPacket(header) == nil)
  #expect(VideoPacket(header + Data([0, 0, 0, 0])) == nil)
  #expect(VideoPacket(header + Data([0, 0, 0, 5, 1, 2])) == nil)
  #expect(VideoPacket(header + Data([0, 0, 0, 1, 1, 0])) == nil)
  #expect(VideoPacket(Data([0x81]) + header.dropFirst() + Data([0, 0, 0, 1, 1])) == nil)
  // A packet cut out of a longer buffer reads the same as one that starts its own.
  #expect(VideoPacket((Data([9, 9]) + packet.encode()).dropFirst(2)) == packet)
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
