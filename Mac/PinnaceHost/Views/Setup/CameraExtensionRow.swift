import Foundation
import SwiftUI

/// The optional camera extension: installed on asking here, then allowed once in System Settings.
struct CameraExtensionRow: View {
  let camera: CameraExtension

  var body: some View {
    HStack(spacing: 14) {
      Image(systemName: "video")
        .font(.title2)
        .foregroundStyle(.white)
        .frame(width: 36, height: 36)
        .background(.tint, in: .rect(cornerRadius: 8))
      VStack(alignment: .leading, spacing: 2) {
        Text(.Setup.camera).font(.headline)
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
    switch camera.status {
    case .unknown, .installing: .Setup.cameraChecking
    case .notInstalled: .Setup.cameraNotInstalled
    case .awaitingApproval: .Setup.cameraAwaitingApproval
    case .installed: .Setup.cameraInstalled
    case .failed: .Setup.cameraFailed
    }
  }

  @ViewBuilder private var control: some View {
    switch camera.status {
    case .unknown, .installing:
      ProgressView().controlSize(.small)
    case .notInstalled, .failed:
      Button(
        camera.status == .failed ? String(localized: .Common.retry) : String(localized: .Setup.install),
        action: camera.install
      )
        .buttonStyle(.borderedProminent)
    case .awaitingApproval:
      Button(String(localized: .Common.openSystemSettings), action: camera.openSettings)
        .buttonStyle(.borderedProminent)
    case .installed:
      Label { Text(.Setup.installed) } icon: { Image(systemName: "checkmark.circle.fill") }
        .foregroundStyle(.green)
        .fontWeight(.medium)
    }
  }
}
