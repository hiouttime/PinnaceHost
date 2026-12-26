import AppKit
import PinnaceCore
import PinnaceProtocol
import SwiftUI

/// Compact 3-tab status bar popover: Connections (vertical extensible channels), Devices (iCloud & manual devices with
/// inline renaming and animated 6-digit pairing), and Settings (permissions, virtual camera extension, microphone
/// driver, launch-at-login, and updates).
struct HostPanel: View {
  enum Tab: Hashable, CaseIterable {
    case connections, devices, settings

    var title: LocalizedStringResource {
      switch self {
      case .connections: .Panel.tabConnections
      case .devices: .Panel.tabDevices
      case .settings: .Panel.tabSettings
      }
    }
  }

  private enum Channel {
    case lan, icloud, tailscale, cloudflare, nat
  }

  let model: HostModel
  let permissions: HostPermissions
  let updater: HostUpdater
  let state: HostPanelState

  @State private var tab = Tab.connections
  @State private var didOpenOnce = false
  @State private var expanded: Channel?
  @State private var lastPairingWindow: DeviceTrust.PairingWindow?
  @State private var nat: NatReport?
  @State private var natProbing = false

  var body: some View {
    TopAnchoredLayout {
      VStack(alignment: .leading, spacing: 0) {
        header
        alertBanner
        Picker("", selection: $tab) {
          ForEach(Tab.allCases, id: \.self) { item in
            Text(item.title).tag(item)
          }
        }
        .pickerStyle(.segmented)
        .labelsHidden()
        .padding(.horizontal, 14)
        .padding(.bottom, 10)

        Group {
          switch tab {
          case .connections: connectionsTab
          case .devices: devicesTab
          case .settings: settingsTab
          }
        }
        .padding(.horizontal, 14)
        .padding(.bottom, 12)

        Divider()
        footer
      }
      .frame(width: 332)
    }
    .frame(width: 332)
    .onChange(of: state.isShown, initial: true) { _, isShown in
      guard isShown else { return }
      probeNat()
      if !didOpenOnce {
        didOpenOnce = true
        if !permissions.allGranted { tab = .settings }
      }
      if tab == .devices, let trust = model.trust {
        Task { await trust.syncAccount() }
      }
      if expanded == .cloudflare {
        model.remote?.refreshUsage()
      }
    }
    .onChange(of: tab) { _, newTab in
      if newTab == .devices, state.isShown, let trust = model.trust {
        Task { await trust.syncAccount() }
      }
    }
    .onChange(of: model.trust?.isPairingOpen, initial: true) { _, isOpen in
      if isOpen == true, let currentWindow = model.trust?.pairingWindow {
        lastPairingWindow = currentWindow
      }
    }
  }

  // MARK: - Header & Alert

  private var header: some View {
    HStack(spacing: 9) {
      Image(nsImage: NSApp.applicationIconImage)
        .resizable()
        .frame(width: 28, height: 28)

      Text(LocalMac.name)
        .font(.system(size: 13, weight: .semibold))
        .lineLimit(1)

      Spacer(minLength: 8)

      HStack(spacing: 5) {
        Circle()
          .fill(serviceIndicator.color)
          .frame(width: 7, height: 7)
        serviceIndicator.label
          .font(serviceIndicator.monospaced ? .system(size: 11, design: .monospaced) : .system(size: 11))
          .foregroundStyle(.secondary)
      }
      .help(Text(serviceIndicator.tooltip))
    }
    .padding(.horizontal, 14)
    .padding(.top, 12)
    .padding(.bottom, 10)
  }

  private var serviceIndicator: (color: Color, label: Text, monospaced: Bool, tooltip: LocalizedStringResource) {
    if model.trust == nil {
      return (.red, Text(.Panel.statusError), false, .Panel.keyUnreadable)
    }
    if let failure = model.relayFailure {
      return (.red, Text(.Panel.statusError), false, failure.message)
    }
    guard let port = model.relayPort else {
      return (.orange, Text(.Panel.statusStarting), false, .Panel.relayStarting)
    }
    if !permissions.allGranted {
      let missing = String(localized: .Panel.permissionsMissing(count: permissions.missingCount))
      return (.orange, Text(verbatim: ":\(port)"), true, .Panel.listeningWithMissing(port: String(port), missing: missing))
    }
    return (.green, Text(verbatim: ":\(port)"), true, .Panel.runningOnPort(port: String(port)))
  }

  @ViewBuilder private var alertBanner: some View {
    if let issue = fatalIssue {
      HStack(spacing: 8) {
        Image(systemName: "exclamationmark.octagon.fill")
          .foregroundStyle(.red)
        Text(issue)
          .font(.caption)
          .fixedSize(horizontal: false, vertical: true)
        Spacer(minLength: 0)
      }
      .padding(.horizontal, 10)
      .padding(.vertical, 7)
      .background(.quaternary.opacity(0.25), in: .rect(cornerRadius: 8))
      .overlay {
        RoundedRectangle(cornerRadius: 8, style: .continuous)
          .strokeBorder(.red.opacity(0.45), lineWidth: 0.5)
      }
      .padding(.horizontal, 14)
      .padding(.bottom, 10)
    } else if !permissions.allGranted {
      HStack(spacing: 8) {
        Circle()
          .fill(.orange)
          .frame(width: 6, height: 6)
        Text(.Panel.permissionsMissing(count: permissions.missingCount))
          .font(.system(size: 12, weight: .medium))
          .foregroundStyle(.orange)
        Spacer()
        if tab != .settings {
          Button(String(localized: .Panel.goToSettings)) { tab = .settings }
            .controlSize(.small)
        }
      }
      .padding(.horizontal, 10)
      .padding(.vertical, 6.5)
      .background(.quaternary.opacity(0.25), in: .rect(cornerRadius: 8))
      .overlay {
        RoundedRectangle(cornerRadius: 8, style: .continuous)
          .strokeBorder(.orange.opacity(0.45), lineWidth: 0.5)
      }
      .padding(.horizontal, 14)
      .padding(.bottom, 10)
    }
  }

  private var fatalIssue: LocalizedStringResource? {
    if model.trust == nil { return .Panel.keyUnreadable }
    return model.relayFailure?.message
  }

  // MARK: - Tab 1: Connections

  private var connectionsTab: some View {
    SectionBox {
      lanRow
      if let cloudKit = model.cloudKitChannel {
        Divider()
        icloudRow(cloudKit)
      }
      if let tailscale = model.tailscale {
        Divider()
        tailscaleRow(tailscale)
      }
      if let remote = model.remote {
        Divider()
        cloudflareRow(remote)
      }
      Divider()
      natRow
    }
  }

  /// How readily devices on other networks reach this Mac directly, probed each time the panel opens since the Mac may
  /// have moved networks in between.
  private var natRow: some View {
    DisclosureChannelRow(isExpanded: expanded == .nat, onToggle: { toggle(.nat) }) {
      Image(systemName: "point.3.filled.connected.trianglepath.dotted")
        .font(.system(size: 12, weight: .semibold))
        .foregroundStyle(.secondary)
        .frame(width: 18, height: 18)
      ChannelTitle(
        title: Text(.Panel.natTitle),
        subtitle: Text(natProbing ? .Panel.natProbing : nat?.kind.rating ?? .Panel.natProbeFailed),
        monospacedSubtitle: false,
        warns: !natProbing && nat?.kind.warns != false
      )
      Spacer(minLength: 4)
    } detail: {
      VStack(alignment: .leading, spacing: 5) {
        if !natProbing {
          Text(nat?.kind.explanation ?? .Panel.natProbeFailedDetail)
            .font(.caption)
            .foregroundStyle(.secondary)
        }
        HStack {
          if nat?.kind.warns == true, !natProbing {
            // A placeholder until the page is written.
            Link(String(localized: .Panel.natImprove), destination: URL(string: "https://pinnace.app/help/network")!)
              .font(.caption)
          }
          Spacer()
          Button(String(localized: .Panel.natProbeAgain)) { probeNat() }
            .controlSize(.small)
            .disabled(natProbing)
        }
      }
    }
  }

  private func probeNat() {
    guard !natProbing else { return }
    natProbing = true
    Task {
      nat = try? await PinnaceCore.probeNat()
      natProbing = false
    }
  }

  private var lanRow: some View {
    let activeIPs = state.lanIPs.filter { !state.hiddenIPs.contains($0) }
    let primary = activeIPs.first ?? state.localName
    let summary: Text = switch activeIPs.count {
    case 0: state.localName.map { Text(verbatim: $0) } ?? Text(.Panel.notConnected)
    case 1: Text(verbatim: activeIPs[0])
    default: Text(verbatim: "\(activeIPs[0]) +\(activeIPs.count - 1)")
    }
    let isExpanded = expanded == .lan

    return DisclosureChannelRow(
      isExpanded: isExpanded,
      onToggle: { toggle(.lan) }
    ) {
      LinkIcon(kind: .lan, active: primary != nil && model.relayFailure == nil)
      ChannelTitle(title: Text(.Panel.localNetwork), subtitle: summary, monospacedSubtitle: primary != nil)
      Spacer(minLength: 4)
      if let primary {
        CopyIconButton(text: primary)
      }
    } detail: {
      VStack(alignment: .leading, spacing: 5) {
        if state.lanIPs.isEmpty {
          Text(.Panel.noLocalNetwork)
            .font(.caption)
            .foregroundStyle(.secondary)
        } else {
          ForEach(state.lanIPs, id: \.self) { ip in
            HStack {
              Toggle(
                isOn: Binding(
                  get: { !state.hiddenIPs.contains(ip) },
                  set: { setIPVisible(ip, $0) }
                )
              ) {
                Text(ip)
                  .font(.system(size: 11, design: .monospaced))
              }
              .toggleStyle(.checkbox)
              .controlSize(.small)
              Spacer()
              CopyIconButton(text: ip)
            }
          }
        }
        if let localName = state.localName {
          if !state.lanIPs.isEmpty { Divider() }
          HStack {
            Text(localName)
              .font(.system(size: 11, design: .monospaced))
              .foregroundStyle(.secondary)
              .lineLimit(1)
            Spacer()
            CopyIconButton(text: localName)
          }
        }
      }
    }
  }

  private func setIPVisible(_ ip: String, _ visible: Bool) {
    if visible { state.hiddenIPs.remove(ip) } else { state.hiddenIPs.insert(ip) }
    LocalMac.hiddenIPs = state.hiddenIPs
    model.remote?.relist()
    if let trust = model.trust {
      Task { await trust.syncAccount() }
    }
  }

  private func icloudRow(_ cloudKit: CloudKitSignalChannel) -> some View {
    let issue = model.trust?.accountFailure ?? cloudKit.failure
    let isExpanded = expanded == .icloud
    return DisclosureChannelRow(
      isExpanded: isExpanded,
      onToggle: { toggle(.icloud) }
    ) {
      LinkIcon(kind: .icloud, active: issue == nil)
      ChannelTitle(
        title: Text(verbatim: "iCloud"),
        subtitle: Text(issue == nil ? LocalizedStringResource.Panel.connected : .Panel.statusError),
        monospacedSubtitle: false,
        warns: issue != nil
      )
      Spacer(minLength: 4)
    } detail: {
      VStack(alignment: .leading, spacing: 5) {
        Text(.Panel.icloudHint)
          .font(.caption)
          .foregroundStyle(.secondary)
          .fixedSize(horizontal: false, vertical: true)
        if let published = model.trust?.accountPublished {
          Text(.Panel.icloudPublished(time: published.formatted(date: .abbreviated, time: .shortened)))
            .font(.caption)
            .foregroundStyle(.secondary)
            .fixedSize(horizontal: false, vertical: true)
        }
        if let issue {
          Text(issue)
            .font(.caption)
            .foregroundStyle(.orange)
            .fixedSize(horizontal: false, vertical: true)
            .textSelection(.enabled)
        }
      }
    }
  }

  private func tailscaleRow(_ tailscale: TailscaleAccess) -> some View {
    let isBusy = tailscale.phase == .signingIn
    let isExpanded = expanded == .tailscale || isBusy || tailscale.phase == .configuring
    let ip: String? = if case .on(let s) = tailscale.phase, !s.ipv4.isEmpty { s.ipv4 } else { nil }
    let isActive: Bool = if case .on(let s) = tailscale.phase { s.connected } else { false }
    let warns: Bool = switch tailscale.phase {
    case .on(let s): !s.connected
    case .signingIn, .configuring: false
    case .off: tailscale.failure != nil
    }
    let summary: Text = switch tailscale.phase {
    case .on(let s) where !s.ipv4.isEmpty: Text(verbatim: s.ipv4)
    case .on(let s): Text(s.connected ? LocalizedStringResource.Panel.connected : .Remote.reconnecting)
    case .signingIn: Text(.Remote.signingIn)
    case .configuring, .off: Text(.Panel.notConnected)
    }

    return DisclosureChannelRow(
      isExpanded: isExpanded,
      onToggle: { toggle(.tailscale) }
    ) {
      LinkIcon(kind: .tailscale, active: isActive || isBusy)
      ChannelTitle(title: Text(verbatim: "Tailscale"), subtitle: summary, monospacedSubtitle: ip != nil, warns: warns)
      Spacer(minLength: 4)
      if let ip {
        CopyIconButton(text: ip)
      }
    } detail: {
      VStack(alignment: .leading, spacing: 8) {
        Text(.Panel.tailscaleHint)
          .font(.caption)
          .foregroundStyle(.secondary)
          .fixedSize(horizontal: false, vertical: true)
        TailscaleSection(tailscale: tailscale, showsIPAddress: false)
      }
    }
  }

  private func cloudflareRow(_ remote: RemoteAccess) -> some View {
    let isBusy: Bool = switch remote.phase {
    case .signingIn, .settingUp, .turningOff: true
    case .off, .confirming, .on: false
    }
    let isConfirming: Bool = if case .confirming = remote.phase { true } else { false }
    let isExpanded = expanded == .cloudflare || isBusy || isConfirming
    let isActive: Bool = if case .on = remote.phase { true } else { isBusy }
    let warns: Bool = switch remote.phase {
    case .off, .confirming: remote.failure != nil
    case .signingIn, .settingUp, .turningOff, .on: false
    }
    let summary: LocalizedStringResource = switch remote.phase {
    case .on: .Panel.remoteOn
    case .signingIn, .settingUp: .Panel.remoteSettingUp
    case .turningOff: .Remote.turningOff
    case .confirming, .off: .Panel.remoteOff
    }

    return DisclosureChannelRow(
      isExpanded: isExpanded,
      onToggle: { toggle(.cloudflare) }
    ) {
      LinkIcon(kind: .cloudflare, active: isActive)
      ChannelTitle(title: Text(verbatim: "Cloudflare"), subtitle: Text(summary), monospacedSubtitle: false, warns: warns)
      Spacer(minLength: 4)
    } detail: {
      VStack(alignment: .leading, spacing: 8) {
        Text(.Panel.cloudflareHint)
          .font(.caption)
          .foregroundStyle(.secondary)
          .fixedSize(horizontal: false, vertical: true)
        RemoteSection(remote: remote)
      }
    }
  }

  private func toggle(_ channel: Channel) {
    expanded = expanded == channel ? nil : channel
  }

  // MARK: - Tab 2: Devices

  @ViewBuilder private var devicesTab: some View {
    if let trust = model.trust {
      let accountClients = trust.accountDevices.filter { $0.role == .client }
      let accountKeys = Set(accountClients.map(\.key))
      let manualClients = trust.approved.filter { !accountKeys.contains($0.key) }

      VStack(alignment: .leading, spacing: 10) {
        if trust.containerIdentifier != nil {
          VStack(alignment: .leading, spacing: 4) {
            SectionCaption(title: .Devices.onICloudAccount)
            SectionBox {
              if accountClients.isEmpty {
                EmptyGroupRow(text: trust.accountFailure ?? .Devices.noDevices)
              } else {
                ForEach(Array(accountClients.enumerated()), id: \.element.key) { index, entry in
                  let displayName = trust.displayName(for: entry.key, fallback: entry.name)
                  if index > 0 { Divider() }
                  DeviceItemRow(
                    kind: entry.kind,
                    name: displayName,
                    placeholder: entry.name,
                    onRename: { newName in
                      trust.rename(entry.key, to: newName, defaultName: entry.name)
                    }
                  )
                }
              }
            }
          }
        }

        VStack(alignment: .leading, spacing: 4) {
          HStack {
            SectionCaption(title: .Devices.pairedManually)
            Spacer()
            Button(
              trust.isPairingOpen ? String(localized: .Common.cancel) : String(localized: .Devices.addNewDeviceButton)
            ) {
              if trust.isPairingOpen {
                trust.closePairingWindow()
              } else {
                trust.openPairingWindow()
                lastPairingWindow = trust.pairingWindow
              }
            }
            .buttonStyle(.plain)
            .font(.system(size: 11.5, weight: .medium))
            .foregroundStyle(Color.accentColor)
          }

          SectionBox {
            CollapsibleSection(isExpanded: trust.isPairingOpen) {
              if let window = trust.pairingWindow ?? lastPairingWindow {
                VStack(alignment: .leading, spacing: 0) {
                  PairingView(trust: trust, window: window, showsHeader: false)
                    .padding(.horizontal, 11)
                    .padding(.vertical, 10)
                  if !manualClients.isEmpty {
                    Divider()
                  }
                }
                .background(.quaternary.opacity(0.32), in: .rect)
              }
            }

            if manualClients.isEmpty {
              CollapsibleSection(isExpanded: !trust.isPairingOpen) {
                EmptyGroupRow(text: .Devices.noDevices)
              }
            } else {
              ForEach(Array(manualClients.enumerated()), id: \.element.id) { index, device in
                let displayName = trust.displayName(for: device.key, fallback: device.name)
                if index > 0 { Divider() }
                DeviceItemRow(
                  kind: device.kind,
                  name: displayName,
                  placeholder: device.name,
                  onRename: { newName in
                    trust.rename(device.key, to: newName, defaultName: device.name)
                  },
                  onRemove: {
                    trust.remove(device.key)
                  }
                )
              }
            }
          }
        }
      }
    } else {
      EmptyGroupRow(text: .Panel.keyUnreadable)
    }
  }

  // MARK: - Tab 3: Settings

  private var settingsTab: some View {
    VStack(alignment: .leading, spacing: 10) {
      VStack(alignment: .leading, spacing: 4) {
        SectionCaption(title: .Panel.permissionsAndExtensions)
        SectionBox {
          settingPermissionRow(
            title: .Panel.accessibility,
            status: permissions.accessibility,
            request: permissions.requestAccessibility
          )
          Divider()
          settingPermissionRow(
            title: .Panel.screenRecording,
            status: permissions.screenRecording,
            request: permissions.requestScreenRecording
          )
          Divider()
          settingPermissionRow(
            title: .Panel.systemAudio,
            status: permissions.audioCapture,
            request: permissions.requestAudioCapture
          )
          Divider()
          cameraSettingRow
          Divider()
          microphoneSettingRow
          if model.microphone.status == .installed {
            Divider()
            microphoneSwitchRow
          }
        }
      }

      VStack(alignment: .leading, spacing: 4) {
        SectionCaption(title: .Panel.general)
        SectionBox {
          HStack {
            Text(.Panel.openAtLogin)
              .font(.system(size: 12.5))
            Spacer()
            Toggle(
              "",
              isOn: Binding(
                get: { permissions.launchesAtLogin },
                set: { permissions.setLaunchesAtLogin($0) }
              )
            )
            .labelsHidden()
            .toggleStyle(.switch)
            .controlSize(.mini)
          }
          .padding(.horizontal, 11)
          .frame(minHeight: 36)

          Divider()

          HStack {
            Text(.Updates.automaticUpdates)
              .font(.system(size: 12.5))
            Spacer()
            Toggle("", isOn: Bindable(updater).automaticallyUpdates)
              .labelsHidden()
              .toggleStyle(.switch)
              .controlSize(.mini)
          }
          .padding(.horizontal, 11)
          .frame(minHeight: 36)
        }
      }

      if model.disconnectedDisplays > 0 {
        Text(.Panel.leftoverDisplays(count: model.disconnectedDisplays))
          .font(.caption)
          .foregroundStyle(.orange)
          .fixedSize(horizontal: false, vertical: true)
          .textSelection(.enabled)
          .padding(.horizontal, 3)
      }
    }
  }

  private func settingPermissionRow(
    title: LocalizedStringResource,
    status: HostPermissions.Status,
    request: @escaping () -> Void
  ) -> some View {
    HStack(spacing: 8) {
      VStack(alignment: .leading, spacing: 1.5) {
        Text(title)
          .font(.system(size: 12.5))
        if status == .needsRelaunch {
          Text(.Panel.needsReopen)
            .font(.system(size: 10.5))
            .foregroundStyle(.orange)
        }
      }
      Spacer()
      switch status {
      case .granted:
        Image(systemName: "checkmark")
          .font(.system(size: 11.5, weight: .bold))
          .foregroundStyle(.green)
      case .needsRelaunch:
        Button(String(localized: .Panel.reopen), action: permissions.relaunch)
          .controlSize(.small)
      case .missing:
        Button(String(localized: .Setup.allow), action: request)
          .buttonStyle(.borderedProminent)
          .controlSize(.small)
      }
    }
    .padding(.horizontal, 11)
    .padding(.vertical, 7)
    .frame(minHeight: 36)
  }

  private var cameraSettingRow: some View {
    let status = model.camera.status
    return HStack(spacing: 8) {
      VStack(alignment: .leading, spacing: 1.5) {
        Text(.Panel.virtualCamera)
          .font(.system(size: 12.5))
        if status == .awaitingApproval {
          Text(.Panel.cameraNotEnabled)
            .font(.system(size: 10.5))
            .foregroundStyle(.orange)
        } else if status == .failed {
          Text(.Panel.cameraIncomplete)
            .font(.system(size: 10.5))
            .foregroundStyle(.orange)
        }
      }
      Spacer()
      switch status {
      case .installed:
        Image(systemName: "checkmark")
          .font(.system(size: 11.5, weight: .bold))
          .foregroundStyle(.green)
      case .unknown, .installing:
        ProgressView().controlSize(.small)
      case .awaitingApproval:
        Button(String(localized: .Panel.openSettings), action: model.camera.openSettings)
          .controlSize(.small)
      case .notInstalled, .failed:
        Button(
          status == .failed ? String(localized: .Common.retry) : String(localized: .Panel.enable),
          action: model.camera.install
        )
          .controlSize(.small)
      }
    }
    .padding(.horizontal, 11)
    .padding(.vertical, 7)
    .frame(minHeight: 36)
  }

  private var microphoneSettingRow: some View {
    let status = model.microphone.status
    return HStack(spacing: 8) {
      VStack(alignment: .leading, spacing: 1.5) {
        Text(.Panel.virtualMicrophone)
          .font(.system(size: 12.5))
        if status == .failed {
          Text(.Setup.cameraFailed)
            .font(.system(size: 10.5))
            .foregroundStyle(.orange)
        } else if status != .installed {
          // Said before the button is pressed: it asks for a password and cuts the Mac's sound for a moment.
          Text(.Setup.microphoneNotInstalled)
            .font(.system(size: 10.5))
            .foregroundStyle(.secondary)
            .fixedSize(horizontal: false, vertical: true)
        }
      }
      Spacer()
      switch status {
      case .installed:
        Image(systemName: "checkmark")
          .font(.system(size: 11.5, weight: .bold))
          .foregroundStyle(.green)
      case .installing:
        ProgressView().controlSize(.small)
      case .notInstalled, .failed:
        Button(
          status == .failed ? String(localized: .Common.retry) : String(localized: .Setup.install),
          action: model.microphone.install
        )
          .controlSize(.small)
      }
    }
    .padding(.horizontal, 11)
    .padding(.vertical, 7)
    .frame(minHeight: 36)
  }

  private var microphoneSwitchRow: some View {
    HStack(spacing: 8) {
      Text(.Panel.microphoneSwitchesInput)
        .font(.system(size: 12.5))
      Spacer()
      Toggle("", isOn: Bindable(model.microphone).switchesInput)
        .labelsHidden()
        .toggleStyle(.switch)
        .controlSize(.mini)
    }
    .padding(.horizontal, 11)
    .padding(.vertical, 7)
    .frame(minHeight: 36)
  }

  // MARK: - Footer

  private var footer: some View {
    HStack(spacing: 8) {
      Text(verbatim: "v\(HostUpdater.currentVersion)")
        .font(.system(size: 11, design: .monospaced))
        .foregroundStyle(.secondary)
      updateStatus
        .font(.system(size: 11))
        .foregroundStyle(.secondary)
        .controlSize(.mini)
      Spacer()
      Button(String(localized: .Panel.quit), action: HostAppDelegate.quit)
        .buttonStyle(.plain)
        .font(.system(size: 11.5))
        .foregroundStyle(.secondary)
        .keyboardShortcut("q")
    }
    .padding(.horizontal, 14)
    .padding(.vertical, 7.5)
  }

  @ViewBuilder private var updateStatus: some View {
    switch updater.phase {
    case .idle:
      checkButton
    case .failed(let failure):
      HStack(spacing: 3) {
        Image(systemName: "exclamationmark.triangle.fill")
          .foregroundStyle(.orange)
        checkButton
      }
      .help(Text(failure.message))
    case .checking:
      ProgressView()
    case .updating(let version):
      Label { Text(.Updates.updatingTo(version: version)) } icon: { ProgressView() }
    case .upToDate:
      Text(.Updates.upToDate)
    case .available(let release):
      Button(String(localized: .Updates.updateTo(version: release.version))) { updater.install(release) }
        .buttonStyle(.borderedProminent)
    }
  }

  private var checkButton: some View {
    Button(String(localized: .Updates.checkForUpdates), action: updater.checkNow)
      .buttonStyle(.link)
  }
}

// MARK: - Layout & Surface Primitives

/// Pins the panel's root content to `.topLeading` even when `NSHostingView`'s window frame lags ideal height by a
/// display tick, eliminating vertical centering bounce inside `NSPopover`.
private struct TopAnchoredLayout: Layout {
  func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
    guard let subview = subviews.first else { return .zero }
    let ideal = subview.sizeThatFits(ProposedViewSize(width: proposal.width, height: nil))
    return CGSize(width: ideal.width, height: proposal.height ?? ideal.height)
  }

  func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
    guard let subview = subviews.first else { return }
    let ideal = subview.sizeThatFits(ProposedViewSize(width: bounds.width, height: nil))
    subview.place(
      at: CGPoint(x: bounds.minX, y: bounds.minY),
      anchor: .topLeading,
      proposal: ProposedViewSize(width: bounds.width, height: ideal.height)
    )
  }
}

/// Animates arbitrary auto-sized content smoothly between `0` and its intrinsic height without fixed frame heights.
private struct CollapsibleLayout: Layout, Animatable {
  var progress: Double

  var animatableData: Double {
    get { progress }
    set { progress = newValue }
  }

  func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
    guard let subview = subviews.first else { return .zero }
    let full = subview.sizeThatFits(ProposedViewSize(width: proposal.width, height: nil))
    return CGSize(width: full.width, height: round(full.height * progress))
  }

  func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
    guard let subview = subviews.first else { return }
    let full = subview.sizeThatFits(ProposedViewSize(width: bounds.width, height: nil))
    subview.place(
      at: CGPoint(x: bounds.minX, y: bounds.minY),
      anchor: .topLeading,
      proposal: ProposedViewSize(width: bounds.width, height: full.height)
    )
  }
}

private struct CollapsibleSection<Content: View>: View {
  let isExpanded: Bool
  @ViewBuilder let content: () -> Content

  @State private var rendered = false
  @State private var progress: Double = 0

  var body: some View {
    CollapsibleLayout(progress: progress) {
      if rendered || isExpanded {
        content()
          .opacity(progress)
          .allowsHitTesting(isExpanded)
      }
    }
    .clipped()
    .onAppear {
      rendered = isExpanded
      progress = isExpanded ? 1 : 0
    }
    .onChange(of: isExpanded) { _, open in
      if open { rendered = true }
      withAnimation(.snappy(duration: 0.2, extraBounce: 0)) {
        progress = open ? 1 : 0
      } completion: {
        if !isExpanded { rendered = false }
      }
    }
  }
}

/// Elevated grouped section card using semantic system material hierarchy and explicit `.rect` clipping.
private struct SectionBox<Content: View>: View {
  @ViewBuilder let content: Content

  var body: some View {
    VStack(alignment: .leading, spacing: 0) {
      content
    }
    .frame(maxWidth: .infinity, alignment: .leading)
    .background(.quaternary.opacity(0.22), in: .rect(cornerRadius: 9))
    .clipShape(.rect(cornerRadius: 9))
    .overlay {
      RoundedRectangle(cornerRadius: 9, style: .continuous)
        .strokeBorder(.separator, lineWidth: 0.5)
    }
  }
}

/// Expandable channel row inside `SectionBox` with smooth height unfolding and a recessed secondary surface layer.
private struct DisclosureChannelRow<Header: View, Detail: View>: View {
  let isExpanded: Bool
  let onToggle: () -> Void
  @ViewBuilder let header: () -> Header
  @ViewBuilder let detail: () -> Detail
  @State private var hovered = false

  var body: some View {
    VStack(alignment: .leading, spacing: 0) {
      HStack(spacing: 10) {
        header()
        Image(systemName: "chevron.right")
          .font(.system(size: 10.5, weight: .semibold))
          .foregroundStyle(.secondary)
          .frame(width: 14, height: 14)
          .rotationEffect(.degrees(isExpanded ? 90 : 0))
          .animation(.snappy(duration: 0.2, extraBounce: 0), value: isExpanded)
      }
      .padding(.horizontal, 11)
      .padding(.vertical, 8.5)
      .frame(maxWidth: .infinity, alignment: .leading)
      .background(hovered ? AnyShapeStyle(.quaternary.opacity(0.28)) : AnyShapeStyle(.clear), in: .rect)
      .contentShape(.rect)
      .onTapGesture(perform: onToggle)
      .onHover { hovered = $0 }

      CollapsibleSection(isExpanded: isExpanded) {
        VStack(alignment: .leading, spacing: 0) {
          Divider()
          detail()
            .padding(.leading, 39)
            .padding(.trailing, 11)
            .padding(.vertical, 9)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .background(.quaternary.opacity(0.32), in: .rect)
      }
    }
  }
}

extension NatKind {
  /// The NAT in the network status row's plain words: what it means for devices on other networks.
  fileprivate var rating: LocalizedStringResource {
    switch self {
    case .open: .Panel.natOpen
    case .cone: .Panel.natCone
    case .symmetric: .Panel.natSymmetric
    case .blocked: .Panel.natBlocked
    // A probe that couldn't tell reads as one that failed: either way there is nothing to say about the network.
    case .unknown: .Panel.natProbeFailed
    }
  }

  /// Under the rating when the row is open: why devices on other networks reach this Mac the way they do.
  fileprivate var explanation: LocalizedStringResource {
    switch self {
    case .open: .Panel.natOpenDetail
    case .cone: .Panel.natConeDetail
    case .symmetric: .Panel.natSymmetricDetail
    case .blocked: .Panel.natBlockedDetail
    case .unknown: .Panel.natProbeFailedDetail
    }
  }
}

private struct ChannelTitle: View {
  let title: Text
  let subtitle: Text
  let monospacedSubtitle: Bool
  var warns = false

  var body: some View {
    VStack(alignment: .leading, spacing: 1.5) {
      title
        .font(.system(size: 12.5, weight: .medium))
        .lineLimit(1)
      subtitle
        .font(monospacedSubtitle ? .system(size: 10.5, design: .monospaced) : .system(size: 11))
        .foregroundStyle(warns ? AnyShapeStyle(.orange) : AnyShapeStyle(.secondary))
        .lineLimit(1)
        .truncationMode(.middle)
    }
  }
}

private struct CopyIconButton: View {
  let text: String
  @State private var copied = false
  @State private var hovered = false

  var body: some View {
    Button {
      NSPasteboard.general.clearContents()
      NSPasteboard.general.setString(text, forType: .string)
      copied = true
      Task {
        try? await Task.sleep(for: .seconds(1.2))
        copied = false
      }
    } label: {
      Image(systemName: copied ? "checkmark" : "doc.on.doc")
        .font(.system(size: 11.5, weight: .medium))
        .foregroundStyle(
          copied ? AnyShapeStyle(.green) : (hovered ? AnyShapeStyle(.primary) : AnyShapeStyle(.secondary))
        )
        .contentTransition(.symbolEffect(.replace))
        .frame(width: 24, height: 24)
        .background(hovered ? AnyShapeStyle(.quaternary.opacity(0.45)) : AnyShapeStyle(.clear), in: .rect(cornerRadius: 5))
        .contentShape(.rect)
    }
    .buttonStyle(.plain)
    .onHover { hovered = $0 }
    .help(Text(.Panel.copyValue(value: text)))
    .accessibilityLabel(Text(.Panel.copyValue(value: text)))
  }
}

private struct RowActionButton: View {
  let symbol: String
  let tooltip: LocalizedStringResource
  var destructive = false
  let action: () -> Void
  @State private var hovered = false

  var body: some View {
    Button(action: action) {
      Image(systemName: symbol)
        .font(.system(size: 11.5, weight: destructive ? .semibold : .medium))
        .foregroundStyle(
          hovered
            ? (destructive ? AnyShapeStyle(.red) : AnyShapeStyle(.primary))
            : AnyShapeStyle(.secondary)
        )
        .frame(width: 24, height: 24)
        .background(hovered ? AnyShapeStyle(.quaternary.opacity(0.5)) : AnyShapeStyle(.clear), in: .rect(cornerRadius: 5))
        .contentShape(.rect)
    }
    .buttonStyle(.plain)
    .onHover { hovered = $0 }
    .help(Text(tooltip))
    .accessibilityLabel(Text(tooltip))
  }
}

private struct SectionCaption: View {
  let title: LocalizedStringResource

  var body: some View {
    Text(title)
      .font(.system(size: 11, weight: .medium))
      .foregroundStyle(.secondary)
      .padding(.leading, 2)
  }
}

private struct EmptyGroupRow: View {
  let text: LocalizedStringResource

  var body: some View {
    Text(text)
      .font(.system(size: 11.5))
      .foregroundStyle(.secondary)
      .padding(.horizontal, 11)
      .frame(minHeight: 36)
  }
}

private struct DeviceItemRow: View {
  let kind: DeviceKind
  let name: String
  let placeholder: String
  let onRename: (String) -> Void
  var onRemove: (() -> Void)? = nil

  @State private var isEditing = false
  @State private var draft = ""
  @FocusState private var fieldFocused: Bool

  var body: some View {
    HStack(spacing: 9) {
      DeviceIcon(kind: kind)
        .foregroundStyle(.secondary)
        .frame(width: 18, height: 18)

      if isEditing {
        TextField(placeholder, text: $draft)
          .textFieldStyle(.roundedBorder)
          .controlSize(.small)
          .font(.system(size: 12))
          .focused($fieldFocused)
          .onSubmit { commit() }
          .onExitCommand { cancel() }
          .onChange(of: fieldFocused) { _, focused in
            if !focused, isEditing { commit() }
          }

        RowActionButton(symbol: "checkmark", tooltip: .Devices.saveName, action: commit)
      } else {
        Text(name)
          .font(.system(size: 12.5))
          .lineLimit(1)
          .onTapGesture(count: 2) { beginEditing() }

        Spacer(minLength: 6)

        RowActionButton(symbol: "pencil", tooltip: .Devices.rename, action: beginEditing)

        if let onRemove {
          RowActionButton(symbol: "xmark", tooltip: .Common.remove, destructive: true, action: onRemove)
        }
      }
    }
    .padding(.horizontal, 11)
    .frame(minHeight: 36)
  }

  private func beginEditing() {
    draft = name
    isEditing = true
    fieldFocused = true
  }

  private func commit() {
    guard isEditing else { return }
    isEditing = false
    onRename(draft)
  }

  private func cancel() {
    isEditing = false
  }
}
