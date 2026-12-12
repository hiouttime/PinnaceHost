/// The channels of a connection, numbered as `Host/Protocol/v1.md` section 4 has them. The core frames, deflates,
/// splits and checks them; this is how the apps name the channel of a frame they send or get.
public enum RelayChannel: UInt8, Sendable, Equatable {
  /// One CBOR `ControlRequest` or `ControlResponse`.
  case control = 0x01
  /// One `VideoPacket`: the Mac's screen from the host, the phone's camera from the client.
  case video = 0x02
  /// One audio packet.
  case audio = 0x03
  /// One `InputEvent`.
  case input = 0x04
  /// One `Blob`.
  case blob = 0x05
  /// Eight bytes the sender chooses; the other end answers with `pong` carrying the same bytes.
  case ping = 0x06
  case pong = 0x07
  /// One `ReceiverReport` from the phone, once the session is ready: how video arrived.
  case report = 0x08
  /// A part of a `VideoPacket` that isn't its last, which comes as `video`. The core joins them.
  case videoPart = 0x09
  /// One `TunnelMessage`, in the session: a TCP connection the Mac relays to a port of the phone itself.
  case tunnel = 0x0A
  /// Text a host sends after its preamble that the other end never has to act on.
  case bottle = 0x42
}
