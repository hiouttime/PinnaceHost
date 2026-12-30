import SwiftUI

/// What the host can't do without, and the optional camera and microphone.
struct SetupPermissionsStep: View {
  let model: HostModel
  let permissions: HostPermissions

  var body: some View {
    SetupStep(title: .Setup.permissionsTitle, detail: .Setup.permissionsDetail) {
      Section {
        permission(
          "accessibility", .Panel.accessibility, .Setup.accessibilityDetail,
          status: permissions.accessibility, request: permissions.requestAccessibility
        )
        permission(
          "rectangle.dashed.badge.record", .Panel.screenRecording, .Setup.screenRecordingDetail,
          status: permissions.screenRecording, request: permissions.requestScreenRecording
        )
        permission(
          "waveform", .Setup.recordAudio, .Setup.recordAudioDetail,
          status: permissions.audioCapture, request: permissions.requestAudioCapture
        )
      } footer: {
        Text(.Setup.permissionsManualHint)
      }
      Section {
        item("video", .Setup.camera, cameraDetail) { CameraControl(camera: model.camera) }
        item("mic", .Setup.microphone, microphoneDetail) { MicrophoneControl(microphone: model.microphone) }
      } header: {
        Text(.Setup.optional)
      }
    }
  }

  private func permission(
    _ symbol: String, _ title: LocalizedStringResource, _ detail: LocalizedStringResource,
    status: HostPermissions.Status, request: @escaping () -> Void
  ) -> some View {
    item(symbol, title, status == .needsRelaunch ? .Setup.needsRelaunch : detail) {
      PermissionControl(status: status, request: request, relaunch: permissions.relaunch)
    }
  }

  private func item(
    _ symbol: String, _ title: LocalizedStringResource, _ detail: LocalizedStringResource,
    @ViewBuilder control: () -> some View
  ) -> some View {
    LabeledContent {
      control()
    } label: {
      Label {
        Text(title)
        Text(detail)
      } icon: {
        Image(systemName: symbol)
          .frame(width: 22)
      }
    }
  }

  private var cameraDetail: LocalizedStringResource {
    switch model.camera.status {
    case .unknown, .installing: .Setup.cameraChecking
    case .notInstalled: .Setup.cameraNotInstalled
    case .awaitingApproval: .Setup.cameraAwaitingApproval
    case .installed: .Setup.cameraInstalled
    case .failed: .Setup.cameraFailed
    }
  }

  private var microphoneDetail: LocalizedStringResource {
    switch model.microphone.status {
    case .notInstalled, .installing: .Setup.microphoneNotInstalled
    case .installed: .Setup.microphoneInstalled
    case .failed: .Setup.cameraFailed
    }
  }
}
