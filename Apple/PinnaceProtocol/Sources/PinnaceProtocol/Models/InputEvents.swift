import Foundation
import PinnaceCore

/// Pointer buttons held, as `InputEvent.pointer` sends them.
public struct PointerButtons: OptionSet, Sendable, Hashable {
  public let rawValue: UInt8

  public init(rawValue: UInt8) {
    self.rawValue = rawValue
  }

  public static let left = PointerButtons(rawValue: 1 << 0)
  public static let right = PointerButtons(rawValue: 1 << 1)
  public static let middle = PointerButtons(rawValue: 1 << 2)
}

/// X11 keysyms, which `InputEvent.key` carries: a few named keys, and Unicode characters as themselves below U+0100
/// and as `0x0100_0000 | scalar` above.
public enum Keysym {
  public static let backSpace: UInt32 = 0xFF08
  public static let tab: UInt32 = 0xFF09
  public static let returnKey: UInt32 = 0xFF0D
  public static let escape: UInt32 = 0xFF1B
  public static let delete: UInt32 = 0xFFFF

  public static let home: UInt32 = 0xFF50
  public static let left: UInt32 = 0xFF51
  public static let up: UInt32 = 0xFF52
  public static let right: UInt32 = 0xFF53
  public static let down: UInt32 = 0xFF54
  public static let pageUp: UInt32 = 0xFF55
  public static let pageDown: UInt32 = 0xFF56
  public static let end: UInt32 = 0xFF57

  public static let f1: UInt32 = 0xFFBE
  public static let f2: UInt32 = 0xFFBF
  public static let f3: UInt32 = 0xFFC0
  public static let f4: UInt32 = 0xFFC1
  public static let f5: UInt32 = 0xFFC2
  public static let f6: UInt32 = 0xFFC3
  public static let f7: UInt32 = 0xFFC4
  public static let f8: UInt32 = 0xFFC5
  public static let f9: UInt32 = 0xFFC6
  public static let f10: UInt32 = 0xFFC7
  public static let f11: UInt32 = 0xFFC8
  public static let f12: UInt32 = 0xFFC9

  public static let shiftLeft: UInt32 = 0xFFE1
  public static let shiftRight: UInt32 = 0xFFE2
  public static let controlLeft: UInt32 = 0xFFE3
  public static let controlRight: UInt32 = 0xFFE4
  public static let capsLock: UInt32 = 0xFFE5
  public static let optionLeft: UInt32 = 0xFFE7
  public static let optionRight: UInt32 = 0xFFE8
  public static let commandLeft: UInt32 = 0xFFEB
  public static let commandRight: UInt32 = 0xFFEC

  public static func forScalar(_ scalar: Unicode.Scalar) -> UInt32? {
    switch scalar.value {
    case 0x0A, 0x0D:
      return returnKey
    case 0x09:
      return tab
    case 0x08, 0x7F:
      return backSpace
    case 0x1B:
      return escape
    case 0x20...0x7E, 0xA0...0xFF:
      return scalar.value
    case 0x0100...0x10_FFFF:
      return 0x0100_0000 | scalar.value
    default:
      return nil
    }
  }
}
