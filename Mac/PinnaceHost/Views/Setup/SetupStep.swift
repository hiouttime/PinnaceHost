import SwiftUI

/// A step of setup: its title over its form.
struct SetupStep<Content: View>: View {
  let title: LocalizedStringResource
  let detail: LocalizedStringResource
  @ViewBuilder let content: Content

  var body: some View {
    VStack(alignment: .leading, spacing: 0) {
      VStack(alignment: .leading, spacing: 6) {
        Text(title).font(.largeTitle.bold())
        Text(detail)
          .foregroundStyle(.secondary)
      }
      .padding(.horizontal, 28)
      .padding(.top, 28)
      Form { content }
        .formStyle(.grouped)
    }
  }
}
