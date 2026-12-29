import Foundation
import ImageIO
import IOKit
import Network
import OpenDirectory
import PinnaceHostKit
import PinnaceProtocol
import SystemConfiguration
import UniformTypeIdentifiers

/// What this Mac tells phones about itself: its name, its user, where it answers, and whether a password is its
/// user's login password.
nonisolated enum LocalMac {
  /// Checked the way the login window checks it, so it counts toward the account's failed attempts the same way.
  @concurrent static func isLoginPassword(_ password: String) async -> Bool {
    let node = try? ODNode(session: .default(), type: ODNodeType(kODNodeTypeAuthentication))
    let record = try? node?.record(withRecordType: kODRecordTypeUsers, name: NSUserName(), attributes: nil)
    return (try? record?.verifyPassword(password)) != nil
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
      name: fullName.isEmpty ? NSUserName() : fullName, picture: thumbnail?.encoded(as: .jpeg, quality: 0.8), computerName: name
    )
  }

  /// This Mac's name, as in its Sharing settings.
  static var name: String {
    SCDynamicStoreCopyComputerName(nil, nil) as String? ?? "Mac"
  }

  /// This Mac's hardware UUID, the same whatever its name or key, so a new key isn't taken for another Mac.
  static var machine: String? {
    let service = IOServiceGetMatchingService(kIOMainPortDefault, IOServiceMatching("IOPlatformExpertDevice"))
    defer { IOObjectRelease(service) }
    return IORegistryEntryCreateCFProperty(service, "IOPlatformUUID" as CFString, kCFAllocatorDefault, 0)?
      .takeRetainedValue() as? String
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
