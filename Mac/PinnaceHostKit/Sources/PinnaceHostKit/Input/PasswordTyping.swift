import CoreGraphics

/// Types a password into the focused field as someone at the Mac would, then Return. As the characters themselves, so the
/// password comes out the same whatever keyboard layout is up.
enum PasswordTyping {
  static func submit(_ password: String) {
    let source = CGEventSource(stateID: .hidSystemState)
    password.forEach { character in
      let units = Array(String(character).utf16)
      [true, false].forEach { down in
        let event = CGEvent(keyboardEventSource: source, virtualKey: 0x31, keyDown: down)
        event?.keyboardSetUnicodeString(stringLength: units.count, unicodeString: units)
        event?.post(tap: .cghidEventTap)
      }
    }
    pressReturn()
  }

  static func pressReturn() {
    let source = CGEventSource(stateID: .hidSystemState)
    [true, false].forEach { CGEvent(keyboardEventSource: source, virtualKey: 0x24, keyDown: $0)?.post(tap: .cghidEventTap) }
  }
}
