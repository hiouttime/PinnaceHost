import Foundation
import ImageIO
import Network
import OpenDirectory
import PinnaceHostKit
import PinnaceProtocol
import SystemConfiguration
import UniformTypeIdentifiers
import os

/// Whether the user's account was found to have a login password (`LocalMac.loginMethod`).
nonisolated private let hasPassword = OSAllocatedUnfairLock(initialState: false)

/// What this Mac tells phones about itself: its name, its user, where it answers, and whether a password is its
/// user's login password.
nonisolated enum LocalMac {
  /// Checked the way the login window checks it, so it counts toward the account's failed attempts the same way.
  @concurrent static func isLoginPassword(_ password: String) async -> Bool {
    let node = try? ODNode(session: .default(), type: ODNodeType(kODNodeTypeAuthentication))
    let record = try? node?.record(withRecordType: kODRecordTypeUsers, name: NSUserName(), attributes: nil)
    return (try? record?.verifyPassword(password)) != nil
  }

  /// How this Mac's user gives their login password: typed, or not at all where they have none, so that a phone is
  /// asked for none. Only the empty one tells, and on an account that has a password it is a wrong one, which counts as
  /// a failed attempt: once it was wrong, it isn't tried again.
  @concurrent static func loginMethod() async -> UnlockMethod {
    if hasPassword.withLock({ $0 }) { return .password }
    let none = await isLoginPassword("")
    hasPassword.withLock { $0 = !none }
    return none ? .nothing : .password
  }

  /// Whose password the phone is asked for: this Mac's user, with their account picture made small enough to send.
  @concurrent static func user() async -> HostUser {
    let node = try? ODNode(session: .default(), type: ODNodeType(kODNodeTypeAuthentication))
    let record = try? node?.record(
      withRecordType: kODRecordTypeUsers, name: NSUserName(),
      attributes: [kODAttributeTypeJPEGPhoto, kODAttributeTypePicture]
    )
    // The picture is kept in the record, despite the attribute's name not always as JPEG, or else as a file.
    let photo = (try? record?.values(forAttribute: kODAttributeTypeJPEGPhoto))?.first as? Data
    let path = (try? record?.values(forAttribute: kODAttributeTypePicture))?.first as? String
    let source = photo.flatMap { CGImageSourceCreateWithData($0 as CFData, nil) }
      ?? path.flatMap { CGImageSourceCreateWithURL(URL(fileURLWithPath: $0) as CFURL, nil) }
    let thumbnail = source.flatMap {
      CGImageSourceCreateThumbnailAtIndex($0, 0, [
        kCGImageSourceThumbnailMaxPixelSize: 240,
        kCGImageSourceCreateThumbnailFromImageAlways: true,
        kCGImageSourceCreateThumbnailWithTransform: true,
      ] as CFDictionary)
    }
    let fullName = NSFullUserName()
    return HostUser(
      name: fullName.isEmpty ? NSUserName() : fullName, picture: thumbnail?.encoded(as: .jpeg, quality: 0.8),
      computerName: name,
      method: await loginMethod()
    )
  }

  /// This Mac's name, as in its Sharing settings.
  static var name: String {
    SCDynamicStoreCopyComputerName(nil, nil) as String? ?? "Mac"
  }

  /// This Mac's name on its own network, such as `studio.local`, which follows it as its IP address changes.
  static var localName: String? {
    (SCDynamicStoreCopyLocalHostName(nil) as String?).map { $0 + ".local" }
  }

  /// Where phones on this Mac's network reach it, as they find it over Bonjour and list it from iCloud and the
  /// Cloudflare mailbox: its local name, which follows it as its IP address changes, then the IP addresses the person
  /// kept, for a network that doesn't resolve local names. A phone keeps the first three.
  static var addresses: [String] {
    let hidden = hiddenIPs
    return (localName.map { [$0] } ?? []) + ips.filter { !hidden.contains($0) }
  }

  /// IP addresses the person chose in setup not to give phones, such as a VPN's. Kept as those left out, so an address
  /// the Mac gets later is given until they say otherwise.
  static var hiddenIPs: Set<String> {
    get { Set(UserDefaults.standard.stringArray(forKey: "hiddenAddresses") ?? []) }
    set { UserDefaults.standard.set(newValue.sorted(), forKey: "hiddenAddresses") }
  }

  /// The IPv4 addresses of this Mac's Wi-Fi and Ethernet.
  static var ips: [String] {
    // One self-assigned is link-local: no network gave the Mac an address, and no phone reaches it there.
    InterfaceAddress.all
      .filter { $0.isRunning && $0.interface.hasPrefix("en") }
      .compactMap { $0.ip as? IPv4Address }
      .filter { !$0.isLinkLocal }
      .map { "\($0)" }
  }
}
