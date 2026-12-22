import AppKit
import PinnaceProtocol
import SwiftUI

/// Walks someone at the Mac through what the host needs before a phone can use it: the permissions, how phones find
/// it, and adding the first phone. Shown by itself until finished once; the step reached is kept, so
/// a relaunch for the Screen Recording permission comes back to it.
struct SetupView: View {
  let model: HostModel
  let permissions: HostPermissions
  @AppStorage(Self.finishedKey) private var finished = false
  @AppStorage("setupStep") private var step = Step.welcome
  @Environment(\.dismissWindow) private var dismissWindow
  @State private var welcomeShown = false
  @State private var checkingNetwork = false
  @State private var warnsNetwork = false

  static let windowID = "setup"
  static let finishedKey = "setupFinished"
  /// Set when the app quits with this window open, for the next launch to bring it back in place.
  static let resumesKey = "setupResumes"

  static func isSetupWindow(_ window: NSWindow) -> Bool {
    window.identifier?.rawValue.hasPrefix(windowID) == true
  }

  enum Step: String, CaseIterable {
    case welcome, permissions, network, clients
  }

  var body: some View {
    VStack(spacing: 0) {
      ScrollView {
        switch step {
        case .welcome: welcome
        case .permissions: permissionList
        case .network: SetupNetworkStep(model: model)
        case .clients: SetupClientsStep(trust: model.trust, remote: model.remote, permissions: permissions)
        }
      }
      .contentMargins(.horizontal, 40, for: .scrollContent)
      .contentMargins(.top, 36, for: .scrollContent)
      .scrollBounceBehavior(.basedOnSize)
      // A new scroll view per step, so each opens at its top.
      .id(step)
      .background { if step == .welcome { SailingBoats() } }
      footer
    }
    .frame(width: 600, height: 620)
    .task { await permissions.watch() }
    // System Settings is where the permissions are given; the window comes back forward once each is.
    .onChange(of: permissions.accessibility) { if $1 == .granted { NSApp.activate() } }
    .onChange(of: permissions.screenRecording) { if $1 != .missing { NSApp.activate() } }
    // A Dock icon while the window shows, as Ice has, so it can be found again after a trip to System Settings.
    .onAppear {
      NSApp.setActivationPolicy(.regular)
      NSApp.activate()
      // Where it was last, and after a quit for a permission without the zoom in, so it reads as having stayed.
      if let window = NSApp.windows.first(where: Self.isSetupWindow) {
        window.setFrameAutosaveName("Setup")
        if UserDefaults.standard.bool(forKey: Self.resumesKey) { window.animationBehavior = .none }
      }
      UserDefaults.standard.set(false, forKey: Self.resumesKey)
    }
    .onDisappear { NSApp.setActivationPolicy(.accessory) }
  }

  private var welcome: some View {
    VStack(spacing: 14) {
      Image(nsImage: NSApp.applicationIconImage)
        .resizable()
        .frame(width: 128, height: 128)
      Group {
        Text(.Setup.welcomeTitle)
          .font(.largeTitle.bold())
        Text(.Setup.welcomeSubtitle)
          .font(.title3)
          .foregroundStyle(.secondary)
        VStack(alignment: .leading, spacing: 16) {
          feature("hand.tap", .Setup.featureMobileTitle, .Setup.featureMobileDetail)
          feature("point.3.connected.trianglepath.dotted", .Setup.featureConnectionTitle, .Setup.featureConnectionDetail)
          feature("lock.shield", .Setup.featurePrivacyTitle, .Setup.featurePrivacyDetail)
        }
        .padding(.top, 18)
      }
      .opacity(welcomeShown ? 1 : 0)
      .offset(y: welcomeShown ? 0 : 12)
    }
    .onAppear { withAnimation(.smooth(duration: 0.7).delay(0.15)) { welcomeShown = true } }
  }

  private func feature(
    _ symbol: String, _ title: LocalizedStringResource, _ detail: LocalizedStringResource
  ) -> some View {
    HStack(alignment: .top, spacing: 14) {
      Image(systemName: symbol)
        .font(.title2)
        .foregroundStyle(.tint)
        .frame(width: 32)
      VStack(alignment: .leading, spacing: 2) {
        Text(title).font(.headline)
        Text(detail)
          .foregroundStyle(.secondary)
      }
    }
  }

  private var permissionList: some View {
    VStack(alignment: .leading, spacing: 18) {
      SetupHeader(title: .Setup.permissionsTitle, detail: .Setup.permissionsDetail)
      VStack(spacing: 0) {
        PermissionRow(
          symbol: "accessibility", title: .Panel.accessibility,
          detail: .Setup.accessibilityDetail,
          status: permissions.accessibility, request: permissions.requestAccessibility, relaunch: permissions.relaunch
        )
        Divider().padding(.leading, 64)
        PermissionRow(
          symbol: "rectangle.dashed.badge.record", title: .Panel.screenRecording,
          detail: .Setup.screenRecordingDetail,
          status: permissions.screenRecording, request: permissions.requestScreenRecording, relaunch: permissions.relaunch
        )
        Divider().padding(.leading, 64)
        PermissionRow(
          symbol: "waveform", title: .Setup.recordAudio,
          detail: .Setup.recordAudioDetail,
          status: permissions.audioCapture, request: permissions.requestAudioCapture, relaunch: permissions.relaunch
        )
      }
      .background(.background.secondary, in: .rect(cornerRadius: 12))
      Text(.Setup.permissionsManualHint)
        .font(.callout)
        .foregroundStyle(.secondary)
      SetupSection(title: .Setup.optional, footer: .Setup.optionalFooter) {
        CameraExtensionRow(camera: model.camera)
        Divider().padding(.leading, 64)
        MicrophoneDriverRow(microphone: model.microphone)
      }
    }
  }

  private var footer: some View {
    HStack {
      HStack(spacing: 6) {
        ForEach(Step.allCases, id: \.self) { item in
          Circle()
            .fill(item == step ? AnyShapeStyle(.tint) : AnyShapeStyle(.quaternary))
            .frame(width: 7, height: 7)
        }
      }
      Spacer()
      if let previous {
        Button(String(localized: .Setup.previous)) { withAnimation { step = previous } }
          .controlSize(.large)
          .disabled(checkingNetwork)
      }
      if let next {
        Button {
          if step == .network { return leaveNetwork(to: next) }
          withAnimation { step = next }
        } label: {
          HStack(spacing: 6) {
            if checkingNetwork { ProgressView().controlSize(.small) }
            Text(
              checkingNetwork ? .Setup.checkingNetwork
                : step == .permissions && !permissions.allGranted ? .Setup.later : .Common.continueAction
            )
          }
        }
        .controlSize(.large)
        .buttonStyle(.borderedProminent)
        .tint(step == .permissions && !permissions.allGranted ? .secondary : .accentColor)
        .keyboardShortcut(.defaultAction)
        .disabled(checkingNetwork)
        .alert(String(localized: .Setup.networkWarningTitle), isPresented: $warnsNetwork) {
          Button(String(localized: .Common.continueAction)) { withAnimation { step = next } }
          Button(String(localized: .Common.ok), role: .cancel) {}
        } message: {
          Text(.Setup.networkWarningMessage)
        }
      } else {
        Button(String(localized: .Common.done)) {
          finished = true
          step = .welcome
          dismissWindow(id: Self.windowID)
        }
        .controlSize(.large)
        .buttonStyle(.borderedProminent)
        .keyboardShortcut(.defaultAction)
      }
    }
    .padding(.horizontal, 24)
    .padding(.vertical, 18)
  }

  /// With iCloud the only way in from afar, a network hole punching can't get through leaves phones elsewhere none, so
  /// that's said before going on, as the app's welcome does. Tailscale and Cloudflare relay what can't connect directly,
  /// and a global IPv6 address needs no punching.
  private func leaveNetwork(to next: Step) {
    let relays = switch (model.tailscale?.phase, model.remote?.phase) {
    case (.on, _), (_, .on): true
    default: false
    }
    guard model.cloudKitChannel != nil, !relays else { return withAnimation { step = next } }
    checkingNetwork = true
    Task {
      let nat = try? await probeNat()
      checkingNetwork = false
      guard let nat, nat.kind.warns, !nat.hasIpv6 else { return withAnimation { step = next } }
      warnsNetwork = true
    }
  }

  private var previous: Step? {
    Step.allCases.firstIndex(of: step).flatMap { $0 > 0 ? Step.allCases[$0 - 1] : nil }
  }

  private var next: Step? {
    Step.allCases.firstIndex(of: step).flatMap { $0 + 1 < Step.allCases.count ? Step.allCases[$0 + 1] : nil }
  }
}

struct SetupHeader: View {
  let title: LocalizedStringResource
  let detail: LocalizedStringResource

  var body: some View {
    VStack(alignment: .leading, spacing: 6) {
      Text(title).font(.largeTitle.bold())
      Text(detail)
        .foregroundStyle(.secondary)
    }
  }
}

/// A titled group of rows on a rounded card, with an optional note under it.
struct SetupSection<Content: View>: View {
  let title: LocalizedStringResource
  var footer: LocalizedStringResource?
  @ViewBuilder let content: Content

  var body: some View {
    VStack(alignment: .leading, spacing: 8) {
      Text(title).font(.headline)
      VStack(alignment: .leading, spacing: 0) { content }
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(.background.secondary, in: .rect(cornerRadius: 12))
      if let footer {
        Text(footer)
          .font(.callout)
          .foregroundStyle(.secondary)
      }
    }
  }
}

/// One line of a `SetupSection`.
struct SetupRow<Content: View>: View {
  @ViewBuilder let content: Content

  var body: some View {
    HStack { content }
      .padding(.horizontal, 14)
      .frame(minHeight: 36)
  }
}
