import Foundation
import MachO

/// What this app's signature lets it use. Whoever signs the app again, as people do to install it themselves, may have
/// dropped or renamed what it was built with, which its Info.plist doesn't show. Read from the signature as loaded with
/// the app, since iOS has no public call for it.
public struct SignedEntitlements: Sendable {
  public static let current = SignedEntitlements()

  /// The CloudKit containers the app may open; CloudKit ends an app that opens another.
  public let cloudContainers: [String]
  public let appGroups: [String]

  private init() {
    let plist = Self.xml.flatMap { try? PropertyListSerialization.propertyList(from: $0, format: nil) } as? [String: Any]
    let strings = { (key: String) in plist?[key] as? [String] ?? [] }
    cloudContainers = strings("com.apple.developer.icloud-services").contains("CloudKit")
      ? strings("com.apple.developer.icloud-container-identifiers") : []
    appGroups = strings("com.apple.security.application-groups")
  }

  /// The entitlements of the running executable, which is always the first image; nil when it was signed with none.
  private static var xml: Data? {
    guard let image = _dyld_get_image_header(0) else { return nil }
    #if targetEnvironment(simulator)
      // The simulator takes them from a section of their own, and the signature has none.
      var size: UInt = 0
      let section = image.withMemoryRebound(to: mach_header_64.self, capacity: 1) {
        getsectiondata($0, "__TEXT", "__entitlements", &size)
      }
      return section.map { Data(bytes: $0, count: Int(size)) }
    #else
      // Where the file's first byte would be in memory, going by the segment last passed. The signature is at the end of
      // the last one, __LINKEDIT, and its command comes after all the segments'.
      var file = UnsafeRawPointer(image)
      var command = UnsafeRawPointer(image) + MemoryLayout<mach_header_64>.size
      for _ in 0..<image.pointee.ncmds {
        let header = command.load(as: load_command.self)
        if header.cmd == LC_SEGMENT_64 {
          let segment = command.load(as: segment_command_64.self)
          file = UnsafeRawPointer(bitPattern: Int(segment.vmaddr) + _dyld_get_image_vmaddr_slide(0) - Int(segment.fileoff))!
        } else if header.cmd == LC_CODE_SIGNATURE {
          return entitlements(in: file + Int(command.load(as: linkedit_data_command.self).dataoff))
        }
        command += Int(header.cmdsize)
      }
      return nil
    #endif
  }

  /// A signature (`CS_SuperBlob`) is a magic number, its length and a count, then the slot and offset of each of its parts
  /// (`CS_BlobIndex`), all big-endian words. The part in slot 5 (`CSSLOT_ENTITLEMENTS`) has a magic number and its length
  /// before the XML.
  private static func entitlements(in signature: UnsafeRawPointer) -> Data? {
    func word(_ offset: Int) -> Int {
      Int(UInt32(bigEndian: signature.loadUnaligned(fromByteOffset: offset, as: UInt32.self)))
    }
    guard let index = (0..<word(8)).first(where: { word(12 + 8 * $0) == 5 }) else { return nil }
    let part = word(16 + 8 * index)
    return Data(bytes: signature + part + 8, count: word(part + 4) - 8)
  }
}
