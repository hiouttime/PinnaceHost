public import Foundation
public import PinnaceCore

/// Trades ICE offers and answers between devices on the same iCloud account, in the key-value store their apps share.
/// iCloud tells the other device of a new value at once, on a Mac too, where an app's CloudKit pushes can come half an
/// hour late. A device has one value for each device it writes to, so the store doesn't grow with the attempts.
public enum ICloudMailbox {
  public static func send(_ signal: SignalBody, from sender: String, to recipient: String) {
    let store = NSUbiquitousKeyValueStore.default
    store.set(
      ["sender": sender, "recipient": recipient, "body": encodeSignal(body: signal)],
      forKey: name(from: sender, to: recipient)
    )
    store.synchronize()
  }

  /// The offers for `host` in what a `didChangeExternallyNotification` tells of, each with the client that made it.
  public static func offers(in change: Notification, for host: String) -> [(client: String, offer: Ice)] {
    let names = change.userInfo?[NSUbiquitousKeyValueStoreChangedKeysKey] as? [String] ?? []
    return names.compactMap { name in
      guard let value = NSUbiquitousKeyValueStore.default.dictionary(forKey: name) as? [String: String],
            value["recipient"] == host, let client = value["sender"],
            case .offer(let offer) = value["body"].flatMap(decodeSignal)
      else { return nil }
      return (client, offer)
    }
  }

  /// What `host` answered `client`'s `attempt`; nil until iCloud has brought it to this device.
  public static func answer(to attempt: String, from host: String, for client: String) -> Ice? {
    let value = NSUbiquitousKeyValueStore.default.dictionary(forKey: name(from: host, to: client))
    guard case .answer(let answer) = (value?["body"] as? String).flatMap(decodeSignal), answer.attempt == attempt
    else { return nil }
    return answer
  }

  /// A name takes 64 bytes at most, which two whole device keys don't fit in.
  static func name(from sender: String, to recipient: String) -> String {
    "\(sender.prefix(31))-\(recipient.prefix(31))"
  }
}
