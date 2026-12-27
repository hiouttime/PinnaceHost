import SwiftUI

/// The optional microphone driver: installed on asking here, with an administrator's password.
struct MicrophoneDriverRow: View {
  let microphone: MicrophoneDriver

  var body: some View {
    SetupItemRow(symbol: "mic", title: .Setup.microphone, detail: detail) {
      switch microphone.status {
      case .installing:
        ProgressView().controlSize(.small)
      case .notInstalled, .failed:
        Button(
          microphone.status == .failed ? String(localized: .Common.retry) : String(localized: .Setup.install),
          action: microphone.install
        )
      case .installed:
        SetupItemDone(text: .Setup.installed)
      }
    }
  }

  private var detail: LocalizedStringResource {
    switch microphone.status {
    case .notInstalled, .installing: .Setup.microphoneNotInstalled
    case .installed: .Setup.microphoneInstalled
    case .failed: .Setup.cameraFailed
    }
  }
}
