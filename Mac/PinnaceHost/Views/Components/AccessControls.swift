import SwiftUI

/// The button that gets the host a permission, or that it is given.
struct PermissionControl: View {
  let status: HostPermissions.Status
  let request: () -> Void
  let relaunch: () -> Void

  var body: some View {
    switch status {
    case .granted:
      DoneLabel(text: .Setup.allowed)
    case .needsRelaunch:
      Button(String(localized: .Setup.reopenApp), action: relaunch)
    case .missing:
      Button(String(localized: .Setup.allow), action: request)
        .buttonStyle(.borderedProminent)
    }
  }
}

/// The optional camera extension: installed on asking here, then allowed once in System Settings.
struct CameraControl: View {
  let camera: CameraExtension

  var body: some View {
    switch camera.status {
    case .unknown, .installing:
      ProgressView().controlSize(.small)
    case .notInstalled:
      Button(String(localized: .Setup.install), action: camera.install)
    case .failed:
      Button(String(localized: .Common.retry), action: camera.install)
    case .awaitingApproval:
      Button(String(localized: .Panel.openSettings), action: camera.openSettings)
    case .installed:
      DoneLabel(text: .Setup.installed)
    }
  }
}

/// The optional microphone driver: installed on asking here, with an administrator's password.
struct MicrophoneControl: View {
  let microphone: MicrophoneDriver

  var body: some View {
    switch microphone.status {
    case .installing:
      ProgressView().controlSize(.small)
    case .notInstalled:
      Button(String(localized: .Setup.install), action: microphone.install)
    case .failed:
      Button(String(localized: .Common.retry), action: microphone.install)
    case .installed:
      DoneLabel(text: .Setup.installed)
    }
  }
}

/// Stands where the control was once there is nothing left to do.
struct DoneLabel: View {
  let text: LocalizedStringResource

  var body: some View {
    Label { Text(text) } icon: { Image(systemName: "checkmark.circle.fill") }
      .foregroundStyle(.green)
  }
}
