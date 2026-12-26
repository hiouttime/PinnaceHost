import AppKit
import ApplicationServices

/// The Mac's authentication prompt, as Touch ID and Safari's autofill raise it, and Passwords' own lock page. Found by
/// identifiers alone, which are the same in every language. Nothing here reads or keeps the password typed into it.
public enum AuthPromptDialog {
  /// What the prompt in front asks, its first line; nil when none is up.
  @concurrent
  public static func text() async -> String? {
    guard let parts = promptParts() else { return nil }
    return parts.firstNonNil { $0.role == kAXStaticTextRole ? $0.value(kAXValueAttribute) as? String : nil } ?? ""
  }

  /// Types `password` into the prompt's password field, after offering the field in place of Touch ID. Typed only once a
  /// password field of the prompt has focus, so never into a web page's; false when none does within two seconds, as once
  /// the prompt has gone.
  @concurrent
  public static func enterPassword(_ password: String) async -> Bool {
    guard let parts = promptParts() else { return false }
    if let field = parts.first(where: \.isPasswordField) {
      // The system's prompts focus their field themselves; Passwords' lock page doesn't.
      field.set(kAXFocusedAttribute, kCFBooleanTrue)
    } else if parts.count(where: { $0.role == kAXButtonRole }) > 1 {
      // Return offers the field, as the prompt's default button does. Not with Cancel alone.
      PasswordTyping.pressReturn()
    }
    for _ in 0..<40 {
      // Looked for again: the system's dialog shows its password field in a window of its own.
      if promptParts()?.contains(where: { $0.isPasswordField && $0.value(kAXFocusedAttribute) as? Bool == true }) == true {
        PasswordTyping.submit(password)
        return true
      }
      try? await Task.sleep(for: .milliseconds(50))
    }
    return false
  }

  /// The parts of the prompt in the frontmost app, which the system's dialog is while it is up.
  private static func promptParts() -> [AXUIElement]? {
    guard let app = TargetApp.frontmost else { return nil }
    let windows = AXUIElementCreateApplication(app.processIdentifier).value(kAXWindowsAttribute) as? [AXUIElement] ?? []
    // Only Passwords is searched for its lock page: with no sheet around it, its marks could be any window's.
    let isPasswords = app.bundleIdentifier == "com.apple.Passwords"
    return windows.firstNonNil { prompt(in: $0) ?? (isPasswords ? lockPage(in: $0) : nil) }?.descendants(depth: 4)
  }

  private static func prompt(in window: AXUIElement) -> AXUIElement? {
    let parts = window.descendants(depth: 1)
    // The system names the window, the sheet over it, or the group that fills it.
    if let named = ([window] + parts).first(where: \.isNamedPrompt) { return named.isSheet ? named : window }
    // Unnamed, the prompt is a sheet on the window, as in System Settings, or a sheet over Safari's Passwords sheet. The
    // nested one is checked first: a search three levels into the Passwords sheet reaches the prompt's marks too.
    let sheets = parts.filter(\.isSheet)
    let nested = sheets.flatMap { $0.descendants(depth: 1) }.filter(\.isSheet)
    return (nested + sheets).first { $0.descendants(depth: 3).contains(where: \.isPromptMark) }
  }

  /// Passwords' lock page is the window's own content: the group that holds its lock and its password field.
  private static func lockPage(in window: AXUIElement) -> AXUIElement? {
    window.descendants(depth: 2).first { group in
      let parts = group.descendants(depth: 1)
      return parts.contains(where: \.isPromptMark) && parts.contains(where: \.isPasswordField)
    }
  }
}

extension AXUIElement {
  fileprivate var role: String? { value(kAXRoleAttribute) as? String }
  fileprivate var identifier: String? { value(kAXIdentifierAttribute) as? String }

  fileprivate var isSheet: Bool { role == kAXSheetRole }
  fileprivate var isPasswordField: Bool { value(kAXSubroleAttribute) as? String == kAXSecureTextFieldSubrole }

  /// Named as the system names its prompts: the Touch ID stage of its dialog, the password window that stage hands over to,
  /// and autofill's sheet.
  fileprivate var isNamedPrompt: Bool {
    ["authentication_ui", "com.apple.LocalAuthentication.PasscodeDialog", "AutoFillAuthenticationSheet"].contains(identifier)
  }

  /// Marked as an unnamed prompt is: with Touch ID's mark, then with a lock once it asks for the password.
  fileprivate var isPromptMark: Bool { ["touchid", "lock.fill"].contains(identifier) }
}
