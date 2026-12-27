import SwiftUI

/// One thing setup asks for: its symbol, title and what it is for, and the control that gets it.
struct SetupItemRow<Control: View>: View {
  let symbol: String
  let title: LocalizedStringResource
  let detail: LocalizedStringResource
  @ViewBuilder let control: Control

  var body: some View {
    HStack(spacing: 14) {
      Image(systemName: symbol)
        .font(.title2)
        .foregroundStyle(.white)
        .frame(width: 36, height: 36)
        .background(.tint, in: .rect(cornerRadius: 8))
      VStack(alignment: .leading, spacing: 2) {
        Text(title).font(.headline)
        Text(detail)
          .font(.callout)
          .foregroundStyle(.secondary)
      }
      Spacer(minLength: 12)
      control
        .buttonStyle(.borderedProminent)
    }
    .padding(14)
  }
}

/// What a `SetupItemRow` shows once there is nothing left to do.
struct SetupItemDone: View {
  let text: LocalizedStringResource

  var body: some View {
    Label { Text(text) } icon: { Image(systemName: "checkmark.circle.fill") }
      .foregroundStyle(.green)
      .fontWeight(.medium)
  }
}
