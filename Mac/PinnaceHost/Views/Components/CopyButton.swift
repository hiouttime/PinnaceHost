import AppKit
import SwiftUI

/// Copies text to the pasteboard, and says so for a moment.
struct CopyButton: View {
  let text: String
  @State private var copied = false

  var body: some View {
    Button(String(localized: .Panel.copyValue(value: text)), systemImage: copied ? "checkmark" : "doc.on.doc") {
      NSPasteboard.general.clearContents()
      NSPasteboard.general.setString(text, forType: .string)
      copied = true
      Task {
        try? await Task.sleep(for: .seconds(1.2))
        copied = false
      }
    }
    .labelStyle(.iconOnly)
    .buttonStyle(.borderless)
    .contentTransition(.symbolEffect(.replace))
    .help(Text(.Panel.copyValue(value: text)))
  }
}
