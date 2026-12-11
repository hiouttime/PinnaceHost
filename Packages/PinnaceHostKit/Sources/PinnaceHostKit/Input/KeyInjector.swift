import Carbon
import CoreGraphics
import PinnaceProtocol

/// Types on the Mac for a remote keyboard: keys by X11 keysym, with modifiers held across them, and text.
public struct KeyInjector {
  private static let keyCodes: [UInt32: CGKeyCode] = [
    Keysym.backSpace: 0x33, Keysym.tab: 0x30, Keysym.returnKey: 0x24, Keysym.escape: 0x35, Keysym.delete: 0x75,
    Keysym.home: 0x73, Keysym.end: 0x77, Keysym.pageUp: 0x74, Keysym.pageDown: 0x79,
    Keysym.left: 0x7B, Keysym.right: 0x7C, Keysym.down: 0x7D, Keysym.up: 0x7E,
    Keysym.f1: 0x7A, Keysym.f2: 0x78, Keysym.f3: 0x63, Keysym.f4: 0x76, Keysym.f5: 0x60, Keysym.f6: 0x61,
    Keysym.f7: 0x62, Keysym.f8: 0x64, Keysym.f9: 0x65, Keysym.f10: 0x6D, Keysym.f11: 0x67, Keysym.f12: 0x6F,
  ]
  private static let modifiers: [UInt32: (code: CGKeyCode, flag: CGEventFlags)] = [
    Keysym.shiftLeft: (0x38, .maskShift), Keysym.shiftRight: (0x3C, .maskShift),
    Keysym.controlLeft: (0x3B, .maskControl), Keysym.controlRight: (0x3E, .maskControl),
    Keysym.optionLeft: (0x3A, .maskAlternate), Keysym.optionRight: (0x3D, .maskAlternate),
    Keysym.commandLeft: (0x37, .maskCommand), Keysym.commandRight: (0x36, .maskCommand),
    Keysym.capsLock: (0x39, .maskAlphaShift),
  ]

  private var held: CGEventFlags = []
  /// The key that types each character on the Mac's keyboard layout, and whether it needs Shift.
  private var layout: [Character: (code: CGKeyCode, shift: Bool)] = [:]

  public init() {}

  public mutating func key(_ keysym: UInt32, down: Bool) {
    if let modifier = Self.modifiers[keysym] {
      if down { held.insert(modifier.flag) } else { held.remove(modifier.flag) }
      return post(modifier.code, down: down, flags: held, type: .flagsChanged)
    }
    if let code = Self.keyCodes[keysym] { return post(code, down: down, flags: held) }
    let value = keysym & 0x0100_0000 != 0 ? keysym & 0x00FF_FFFF : keysym
    guard let scalar = Unicode.Scalar(value) else { return }
    post(Character(scalar), down: down)
  }

  /// Releases every modifier still held, as when the phone went with one down. Caps Lock is a toggle the phone set on
  /// purpose, so it stays.
  public mutating func releaseModifiers() {
    Self.modifiers.filter { $0.value.flag != .maskAlphaShift && held.contains($0.value.flag) }
      .forEach { key($0.key, down: false) }
  }

  /// Types `text`, with the modifiers held.
  public mutating func type(_ text: String) {
    text.forEach { character in
      post(character, down: true)
      post(character, down: false)
    }
  }

  /// Presses the character's own key when the layout has one, so shortcuts such as ⌘C work; anything else, such as
  /// Chinese, goes in as the character itself.
  private mutating func post(_ character: Character, down: Bool) {
    if layout.isEmpty { layout = Self.readLayout() }
    if character.isNewline { return post(0x24, down: down, flags: held) }
    if let key = layout[character] { return post(key.code, down: down, flags: key.shift ? held.union(.maskShift) : held) }
    let units = Array(String(character).utf16)
    let event = CGEvent(keyboardEventSource: nil, virtualKey: 0, keyDown: down)
    event?.flags = held
    event?.keyboardSetUnicodeString(stringLength: units.count, unicodeString: units)
    event?.post(tap: .cghidEventTap)
  }

  private func post(_ code: CGKeyCode, down: Bool, flags: CGEventFlags, type: CGEventType? = nil) {
    let event = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: down)
    if let type { event?.type = type }
    event?.flags = flags
    event?.post(tap: .cghidEventTap)
  }

  /// Every character the current keyboard layout types with one key, alone or with Shift.
  private static func readLayout() -> [Character: (code: CGKeyCode, shift: Bool)] {
    let source = TISCopyCurrentASCIICapableKeyboardLayoutInputSource().takeRetainedValue()
    guard let pointer = TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData) else { return [:] }
    let data = Unmanaged<CFData>.fromOpaque(pointer).takeUnretainedValue() as Data
    return data.withUnsafeBytes { bytes in
      let keyboard = bytes.bindMemory(to: UCKeyboardLayout.self).baseAddress!
      let keys = { (shift: Bool) -> [Character: (code: CGKeyCode, shift: Bool)] in
        var map: [Character: (code: CGKeyCode, shift: Bool)] = [:]
        for code in CGKeyCode(0)..<128 {
          var deadKeys: UInt32 = 0
          var length = 0
          var characters = [UniChar](repeating: 0, count: 4)
          UCKeyTranslate(
            keyboard, code, UInt16(kUCKeyActionDown), shift ? UInt32(shiftKey >> 8) : 0, UInt32(LMGetKbdType()),
            OptionBits(kUCKeyTranslateNoDeadKeysBit), &deadKeys, 4, &length, &characters
          )
          guard length == 1, let character = String(utf16CodeUnits: characters, count: 1).first,
                character.unicodeScalars.first!.value >= 0x20
          else { continue }
          // The main keys come before the keypad's, which apps tell apart.
          if map[character] == nil { map[character] = (code, shift) }
        }
        return map
      }
      // A character typed either way gets its plain key.
      return keys(true).merging(keys(false)) { $1 }
    }
  }
}
