import Foundation
import PinnaceCore
import Security

/// Pairing lets a phone and a Mac that don't know each other's keys yet make sure they are talking to each other, and
/// not to a device between them or posing as the Mac, before the phone gives the Mac's login password. It works only
/// while the person at the Mac has opened the pairing window, and either way it needs someone who can see the Mac's
/// screen, so being on the same network, or knowing the Mac's address, is never enough.
///
/// The Mac shows a six-digit code that changes every 30 seconds (the core's `PairingGate`), which the person types on
/// the phone after it sends `ControlRequest.requestCode(deviceName:)`. The code itself never crosses the network: the
/// two ends prove to each other that they hold the same one with SPAKE2 over the code and both TLS keys
/// (`answerCodeExchange` is the Mac's end), so a device in between has one guess, one chance in a million, and learns
/// nothing to try other codes against. Each code is checked once: after any attempt the Mac shows a new one. Once the
/// code passed, the Mac asks for the password with `ControlResponse.passwordRequired`, and the phone gives it with
/// `ControlRequest.authenticate`.
public enum Pairing {
  /// A fresh random value, 32 bytes unless said otherwise.
  public static func random(count: Int = 32) -> Data {
    var bytes = [UInt8](repeating: 0, count: count)
    let status = SecRandomCopyBytes(kSecRandomDefault, bytes.count, &bytes)
    precondition(status == errSecSuccess, "No random bytes for pairing")
    return Data(bytes)
  }

  /// The code a window shows `index`-th, as six digits such as `042917`.
  public static func code(secret: Data, index: UInt64) -> String {
    pairingCode(secret: secret, index: index)
  }

  /// `name` as a `deviceName` goes over the wire: without control characters, and shortened to 48 UTF-8 bytes, about
  /// fifteen Chinese characters or a long English name. A host shows the name before it knows anything of the phone,
  /// and refuses any other.
  public static func deviceName(_ name: String) -> String {
    PinnaceCore.deviceName(name: name)
  }

  /// `042917` as `042 917`, for showing.
  public static func formatted(_ code: String) -> String {
    guard code.count == 6 else { return code }
    return "\(code.prefix(3)) \(code.suffix(3))"
  }

}
