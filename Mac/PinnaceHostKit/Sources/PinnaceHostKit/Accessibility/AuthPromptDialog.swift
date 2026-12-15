import AppKit
import ApplicationServices

/// The Mac's authentication prompt, as Touch ID and Safari's autofill raise it. Found by the identifiers the system gives it,
/// or by the marks of the unnamed sheet over Safari's Passwords sheet, which are the same in every language. Passwords' own
/// lock page is no sheet, so it is found in Passwords alone. Nothing here reads or keeps the password typed into it.
public enum AuthPromptDialog {
  /// What the prompt in front asks, its first line; nil when none is up.
  @concurrent
  public static func text() async -> String? {
    promptParts().map { parts in
      parts.lazy.filter { $0.value(kAXRoleAttribute) as? String == kAXStaticTextRole }
        .compactMap { $0.value(kAXValueAttribute) as? String }
        .first ?? ""
    }
  }

  /// Types `password` into the prompt's password field, after offering the field in place of Touch ID. Typed only once a
  /// password field of the prompt has focus, so never into a web page's; false when none does within two seconds, as once
  /// the prompt has gone.
  @concurrent
  public static func enterPassword(_ password: String) async -> Bool {
    guard let parts = promptParts() else { return false }
    // Return offers the password, as the prompt's default button does. Not with Cancel alone, nor once the password field
    // shows.
    let buttons = parts.filter { $0.value(kAXRoleAttribute) as? String == kAXButtonRole }
    if buttons.count > 1, !parts.contains(where: isPasswordField) {
      PasswordTyping.pressReturn()
    }
    // The lock page takes no focus of its own, as the system's prompts do.
    if TargetApp.frontmost?.bundleIdentifier == passwordsBundle, let field = parts.first(where: isPasswordField) {
      field.set(kAXFocusedAttribute, kCFBooleanTrue)
    }
    for _ in 0..<40 {
      // Looked for again: the system's dialog shows its password field in a window of its own.
      if promptParts()?.contains(where: { isPasswordField($0) && $0.value(kAXFocusedAttribute) as? Bool == true }) == true {
        PasswordTyping.submit(password)
        return true
      }
      try? await Task.sleep(for: .milliseconds(50))
    }
    return false
  }

  /// Passwords, whose lock page is found by its marks alone.
  private static let passwordsBundle = "com.apple.Passwords"

  /// The parts of the prompt in the frontmost app, which the system's dialog is while it is up.
  private static func promptParts() -> [AXUIElement]? {
    guard let app = TargetApp.frontmost else { return nil }
    let windows = AXUIElementCreateApplication(app.processIdentifier).value(kAXWindowsAttribute) as? [AXUIElement] ?? []
    let prompt = windows.lazy.compactMap { window -> AXUIElement? in
      let parts = window.descendants(depth: 1)
      // The system names the window, the sheet over it, or the group that fills it.
      if let named = ([window] + parts).first(where: isNamed) { return isSheet(named) ? named : window }
      // The prompt over Safari's Passwords sheet, a sheet of that sheet, goes unnamed.
      return parts.lazy.filter(isSheet).flatMap { $0.descendants(depth: 1) }
        .first { isSheet($0) && $0.descendants(depth: 3).contains(where: isMark) }
    }.first ?? passwordsLockPage(app, windows)
    return prompt?.descendants(depth: 4)
  }

  /// Passwords' lock page is the window's own content, with no sheet: the group that holds its lock and its password field.
  private static func passwordsLockPage(_ app: NSRunningApplication, _ windows: [AXUIElement]) -> AXUIElement? {
    guard app.bundleIdentifier == passwordsBundle else { return nil }
    return windows.lazy.flatMap { $0.descendants(depth: 2) }.first { group in
      let parts = group.descendants(depth: 1)
      return parts.contains(where: isMark) && parts.contains(where: isPasswordField)
    }
  }

  /// Named as the system names its prompts: the Touch ID stage of its dialog, the password window that stage hands over to,
  /// and autofill's sheet.
  private static func isNamed(_ element: AXUIElement) -> Bool {
    ["authentication_ui", "com.apple.LocalAuthentication.PasscodeDialog", "AutoFillAuthenticationSheet"]
      .contains(element.value(kAXIdentifierAttribute) as? String)
  }

  /// Marked as the unnamed prompt is: with Touch ID's mark, then with a lock once it asks for the password.
  private static func isMark(_ element: AXUIElement) -> Bool {
    ["touchid", "lock.fill"].contains(element.value(kAXIdentifierAttribute) as? String)
  }

  private static func isSheet(_ element: AXUIElement) -> Bool {
    element.value(kAXRoleAttribute) as? String == kAXSheetRole
  }

  private static func isPasswordField(_ element: AXUIElement) -> Bool {
    element.value(kAXSubroleAttribute) as? String == kAXSecureTextFieldSubrole
  }
}
