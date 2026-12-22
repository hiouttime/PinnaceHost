import SwiftUI

/// The optional microphone driver: installed on asking here, with an administrator's password.
struct MicrophoneDriverRow: View {
  let microphone: MicrophoneDriver

  var body: some View {
    HStack(spacing: 14) {
      Image(systemName: "mic")
        .font(.title2)
        .foregroundStyle(.white)
        .frame(width: 36, height: 36)
        .background(.tint, in: .rect(cornerRadius: 8))
      VStack(alignment: .leading, spacing: 2) {
        Text(.Setup.microphone).font(.headline)
        Text(detail)
          .font(.callout)
          .foregroundStyle(.secondary)
      }
      Spacer(minLength: 12)
      control
    }
    .padding(14)
  }

  private var detail: LocalizedStringResource {
    switch microphone.status {
    case .notInstalled, .installing: .Setup.microphoneNotInstalled
    case .installed: .Setup.microphoneInstalled
    case .failed: .Setup.cameraFailed
    }
  }

  @ViewBuilder private var control: some View {
    switch microphone.status {
    case .installing:
      ProgressView().controlSize(.small)
    case .notInstalled, .failed:
      Button(
        microphone.status == .failed ? String(localized: .Common.retry) : String(localized: .Setup.install),
        action: microphone.install
      )
        .buttonStyle(.borderedProminent)
    case .installed:
      Label { Text(.Setup.installed) } icon: { Image(systemName: "checkmark.circle.fill") }
        .foregroundStyle(.green)
        .fontWeight(.medium)
    }
  }
}
