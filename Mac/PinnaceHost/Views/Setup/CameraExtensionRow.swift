import SwiftUI

/// The optional camera extension: installed on asking here, then allowed once in System Settings.
struct CameraExtensionRow: View {
  let camera: CameraExtension

  var body: some View {
    SetupItemRow(symbol: "video", title: .Setup.camera, detail: detail) {
      switch camera.status {
      case .unknown, .installing:
        ProgressView().controlSize(.small)
      case .notInstalled, .failed:
        Button(
          camera.status == .failed ? String(localized: .Common.retry) : String(localized: .Setup.install),
          action: camera.install
        )
      case .awaitingApproval:
        Button(String(localized: .Common.openSystemSettings), action: camera.openSettings)
      case .installed:
        SetupItemDone(text: .Setup.installed)
      }
    }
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
}
