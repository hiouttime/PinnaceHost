import Foundation

public enum Relay {
  public static let defaultPort: UInt16 = 5988
  /// How long a host waits for the phone to be let in, and for a refusal to go out.
  public static let admissionTimeout: TimeInterval = 300
  public static let closingTimeout: TimeInterval = 5
  /// How many connections a host keeps that it hasn't let in, in all and from one address; the oldest makes room.
  public static let maxUnadmitted = 32
  public static let maxUnadmittedPerSource = 4

  /// How Pinnace Host advertises itself on the local network, only while its pairing window is open: a phone that
  /// saved it connects by address, so only one about to pair needs to find it. Its TXT record carries `txtKey` and
  /// `txtAddresses`.
  public static let bonjourType = "_pinnace._tcp"
  /// The host's key, as `Identity.key`. Anyone on the network can advertise any key, so a phone takes it only as
  /// a hint of which Mac is which, never as a reason to trust one: only the Mac's own screen tells it the key, through
  /// `Pairing`.
  public static let txtKey = "key"
  /// Where the host answers on its network, separated by commas: its local name, such as `studio.local`, then every IP
  /// address its user gives to devices.
  public static let txtAddresses = "addresses"
}
