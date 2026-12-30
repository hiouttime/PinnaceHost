import SwiftUI

/// What is wrong, by what it concerns.
struct WarningText: View {
  let text: LocalizedStringResource

  var body: some View {
    Text(text)
      .font(.subheadline)
      .foregroundStyle(.orange)
      .fixedSize(horizontal: false, vertical: true)
      .textSelection(.enabled)
  }
}
