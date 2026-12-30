import AppKit
import PinnaceCore
import PinnaceProtocol
import SwiftUI

/// Compact 3-tab status bar popover: Connections (vertical extensible channels), Devices (one list of every device,
/// each with the ways it gets here, over adding another), and Settings (permissions and the virtual camera and
/// microphone, each folded into a row, launch-at-login, and updates).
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

  /// A row that opens.
  private enum Row {
    case lan, icloud, tailscale, cloudflare, nat, permissions, capture
  }

  let model: HostModel
  let permissions: HostPermissions
  let updater: HostUpdater
  let state: HostPanelState

  @State private var tab = Tab.connections
  @State private var expanded: Row?
  @State private var showsAllDevices = false
  @State private var lastPairingWindow: PairingWindow?
  @State private var nat: NatReport?
  @State private var natProbing = false
  /// The keys of the devices connected now.
  @State private var connected: Set<String> = []
  /// The keys of the iCloud account's hosts that answered last.
  @State private var answeringHosts: Set<String> = []

  var body: some View {
    TopAnchoredLayout {
      VStack(alignment: .leading, spacing: 0) {
        header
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
      if !permissions.allGranted {
        tab = .settings
        expanded = .permissions
      }
      if tab == .devices {
        Task { await model.trust?.account?.sync() }
      }
      if expanded == .cloudflare {
        model.remote?.refreshUsage()
      }
    }
    .task(id: state.isShown) {
      while state.isShown, !Task.isCancelled {
        connected = model.connected
        try? await Task.sleep(for: .seconds(1))
      }
    }
    .task(id: state.isShown) {
      while state.isShown, !Task.isCancelled, let trust = model.trust {
        answeringHosts = await trust.answeringHosts()
        try? await Task.sleep(for: .seconds(10))
      }
    }
    .onChange(of: tab) { _, newTab in
      if newTab == .devices, state.isShown {
        Task { await model.trust?.account?.sync() }
      }
    }
    .onChange(of: model.trust?.isPairingOpen, initial: true) { _, isOpen in
      if isOpen == true, let currentWindow = model.trust?.pairingWindow {
        lastPairingWindow = currentWindow
      }
    }
  }

  // MARK: - Header

  private var header: some View {
    VStack(alignment: .leading, spacing: 8) {
      HStack(spacing: 9) {
        Image(nsImage: NSApp.applicationIconImage)
          .resizable()
          .frame(width: 28, height: 28)

        Text(LocalMac.name)
          .font(.headline)
          .lineLimit(1)

        Spacer(minLength: 8)

        HStack(spacing: 5) {
          Circle()
            .fill(status.color)
            .frame(width: 7, height: 7)
          Text(status.title)
            .font(.subheadline)
            .foregroundStyle(.secondary)
        }
        .help(Text(status.detail))
      }
      if let fatalIssue {
        Label { Text(fatalIssue) } icon: { Image(systemName: "exclamationmark.octagon.fill") }
          .font(.subheadline)
          .foregroundStyle(.red)
          .fixedSize(horizontal: false, vertical: true)
      }
    }
    .padding(.horizontal, 14)
    .padding(.top, 12)
    .padding(.bottom, 10)
  }

  private var status: (color: Color, title: LocalizedStringResource, detail: LocalizedStringResource) {
    if let fatalIssue { return (.red, .Panel.statusError, fatalIssue) }
    guard let port = model.relayPort else { return (.orange, .Panel.statusStarting, .Panel.relayStarting) }
    return (.green, .Panel.statusRunning, .Panel.runningOnPort(port: String(port)))
  }

  private var fatalIssue: LocalizedStringResource? {
    if model.trust == nil { return .Panel.keyUnreadable }
    return model.relayFailure?.message
  }

  // MARK: - Tab 1: Connections

  private var connectionsTab: some View {
    PanelBox {
      lanRow
      if let account = model.trust?.account {
        Divider()
        icloudRow(account)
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

  /// Which devices reach this Mac with what is signed in, and with a relay how readily those on other networks do so
  /// directly, probed each time the panel opens since the Mac may have moved networks in between.
  private var natRow: some View {
    let limit = natProbing ? nil : reachLimit
    let warns = !natProbing && limit == nil && nat?.kind.warns != false
    return DisclosureRow(
      title: Text(.Panel.natTitle),
      note: Text(natProbing ? .Panel.natProbing : limit?.rating ?? nat?.kind.rating ?? .Panel.natProbeFailed),
      warns: warns, isExpanded: expanded == .nat, onToggle: { toggle(.nat) }
    ) {
      RowSymbol(name: "point.3.filled.connected.trianglepath.dotted")
    } detail: {
      VStack(alignment: .leading, spacing: 5) {
        if !natProbing {
          Text(limit?.explanation ?? nat?.kind.explanation ?? .Panel.natProbeFailedDetail)
            .foregroundStyle(.secondary)
        }
        HStack {
          if warns, nat != nil {
            // A placeholder until the page is written.
            Link(String(localized: .Panel.natImprove), destination: URL(string: "https://pinnace.app/help/network")!)
          }
          Spacer()
          Button(String(localized: .Panel.natProbeAgain)) { probeNat() }
            .controlSize(.small)
            .disabled(natProbing)
        }
      }
    }
  }

  /// Who can connect at all, which says more than the NAT while neither Tailscale nor Cloudflare is on; nil with one of
  /// them on, or with no internet to connect over.
  private var reachLimit: (rating: LocalizedStringResource, explanation: LocalizedStringResource)? {
    guard !model.relays, let kind = nat?.kind, kind != .blocked, kind != .unknown else { return nil }
    guard model.trust?.account != nil else { return (.Panel.reachLanOnly, .Panel.reachLanOnlyDetail) }
    guard model.services.contains(.icloud) else {
      return (.Panel.reachLanOnly, .Panel.reachLanOnlyDetailWithICloud)
    }
    return (.Panel.reachICloud, .Panel.reachICloudDetail)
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
    case 0: state.localName.map { Text(verbatim: $0) } ?? Text(ServiceStatus.off.text)
    case 1: Text(verbatim: activeIPs[0])
    default: Text(verbatim: "\(activeIPs[0]) +\(activeIPs.count - 1)")
    }

    return DisclosureRow(
      title: Text(.Panel.localNetwork), note: summary, copies: primary,
      isExpanded: expanded == .lan, onToggle: { toggle(.lan) }
    ) {
      LinkIcon(kind: .lan, active: primary != nil && model.relayFailure == nil)
    } detail: {
      VStack(alignment: .leading, spacing: 5) {
        if state.lanIPs.isEmpty {
          Text(.Panel.noLocalNetwork)
            .foregroundStyle(.secondary)
        }
        ForEach(state.lanIPs, id: \.self) { ip in
          HStack {
            Toggle(
              isOn: Binding(
                get: { !state.hiddenIPs.contains(ip) },
                set: { setIPVisible(ip, $0) }
              )
            ) {
              Text(ip).monospacedDigit()
            }
            .toggleStyle(.checkbox)
            .controlSize(.small)
            Spacer()
            CopyButton(text: ip)
          }
        }
        if let localName = state.localName {
          HStack {
            Text(localName)
              .foregroundStyle(.secondary)
            Spacer()
            CopyButton(text: localName)
          }
        }
      }
    }
  }

  private func setIPVisible(_ ip: String, _ visible: Bool) {
    if visible { state.hiddenIPs.remove(ip) } else { state.hiddenIPs.insert(ip) }
    model.hideAddresses(state.hiddenIPs)
  }

  /// iCloud doesn't say which of the account's devices are online, so hosts count while they answer on the network and
  /// clients while connected here, and a Mac with both once.
  private func icloudRow(_ account: ICloudAccount) -> some View {
    let online = account.devices.filter { connected.union(answeringHosts).contains($0.key) }
    let status = account.status(online: Set(online.map { $0.machine ?? $0.key }).count)
    return DisclosureRow(
      title: Text(verbatim: "iCloud"), note: Text(status.text), warns: status.warns,
      isExpanded: expanded == .icloud, onToggle: { toggle(.icloud) }
    ) {
      LinkIcon(kind: .icloud, active: status.isLit)
    } detail: {
      VStack(alignment: .leading, spacing: 5) {
        Text(ICloudAccount.note)
        if let lastUpdate = account.lastUpdate { Text(lastUpdate) }
        if let failure = account.failure { WarningText(text: failure) }
      }
      .foregroundStyle(.secondary)
    }
  }

  private func tailscaleRow(_ tailscale: TailscaleAccess) -> some View {
    let status: ServiceStatus = switch tailscale.phase {
    case .on(let s): s.connected ? .connected(devices: Int(s.devicesOnline)) : .reconnecting
    case .signingIn: .connecting
    case .configuring: .off
    case .off: tailscale.failure == nil ? .off : .failed
    }

    return DisclosureRow(
      title: Text(verbatim: "Tailscale"), note: Text(status.text), warns: status.warns,
      isExpanded: expanded == .tailscale, onToggle: { toggle(.tailscale) }
    ) {
      LinkIcon(kind: .tailscale, active: status.isLit)
    } detail: {
      VStack(alignment: .leading, spacing: 8) {
        Text(.Panel.tailscaleHint)
          .foregroundStyle(.secondary)
        TailscaleSection(tailscale: tailscale)
      }
    }
  }

  private func cloudflareRow(_ remote: RemoteAccess) -> some View {
    // Of the account's other devices, only hosts tell it that they are online, so clients count while connected here.
    let clients = model.listedDevices.count { $0.ways.contains(.cloudflare) && connected.contains($0.id) }
    let status: ServiceStatus = switch remote.phase {
    case .on(_, let hostsOnline): .connected(devices: Int(hostsOnline) + clients)
    case .signingIn, .settingUp: .connecting
    case .turningOff: .off
    case .confirming, .off: remote.failure == nil ? .off : .failed
    }

    return DisclosureRow(
      title: Text(verbatim: "Cloudflare"), note: Text(status.text), warns: status.warns,
      isExpanded: expanded == .cloudflare, onToggle: { toggle(.cloudflare) }
    ) {
      LinkIcon(kind: .cloudflare, active: status.isLit)
    } detail: {
      VStack(alignment: .leading, spacing: 8) {
        Text(.Panel.cloudflareHint)
          .foregroundStyle(.secondary)
        RemoteSection(remote: remote)
      }
    }
  }

  private func toggle(_ row: Row) {
    expanded = expanded == row ? nil : row
  }

  // MARK: - Tab 2: Devices

  /// How many devices show before the rest fold away.
  private static let foldedDevices = 5

  @ViewBuilder private var devicesTab: some View {
    if let trust = model.trust {
      let devices = model.listedDevices
      VStack(alignment: .leading, spacing: 10) {
        PanelBox {
          if devices.isEmpty {
            Text(.Devices.noDevices)
              .foregroundStyle(.secondary)
              .padding(.horizontal, 11)
              .padding(.vertical, 8)
          }
          ForEach(devices.prefix(Self.foldedDevices)) { device in
            if device.id != devices.first?.id { Divider() }
            DeviceItemRow(device: device, trust: trust)
          }
          if devices.count > Self.foldedDevices {
            CollapsibleSection(isExpanded: showsAllDevices) {
              VStack(alignment: .leading, spacing: 0) {
                ForEach(devices.dropFirst(Self.foldedDevices)) { device in
                  Divider()
                  DeviceItemRow(device: device, trust: trust)
                }
              }
            }
            Divider()
            Button(String(localized: showsAllDevices ? .Devices.showLess : .Devices.showAll(count: devices.count))) {
              showsAllDevices.toggle()
            }
            .buttonStyle(.borderless)
            .frame(maxWidth: .infinity)
            .padding(.vertical, 8)
          }
        }

        if let failure = trust.account?.failure {
          WarningText(text: failure)
        }

        PanelBox {
          DisclosureRow(
            title: Text(.Devices.addNewDevice), indentsDetail: false, isExpanded: trust.isPairingOpen,
            onToggle: trust.isPairingOpen ? trust.closePairingWindow : trust.openPairingWindow
          ) {
            RowSymbol(name: "plus", color: .accentColor)
          } detail: {
            if let window = trust.pairingWindow ?? lastPairingWindow {
              PairingView(trust: trust, window: window, showsHeader: false)
            }
          }
        }
      }
    }
  }

  // MARK: - Tab 3: Settings

  private var settingsTab: some View {
    VStack(alignment: .leading, spacing: 10) {
      PanelBox {
        permissionsRow
        Divider()
        captureRow
        Divider()
        toggleRow(
          "power",
          .Panel.openAtLogin,
          isOn: Binding(
            get: { permissions.launchesAtLogin },
            set: { permissions.setLaunchesAtLogin($0) }
          )
        )
        Divider()
        toggleRow("arrow.triangle.2.circlepath", .Updates.automaticUpdates, isOn: Bindable(updater).automaticallyUpdates)
      }

      if model.disconnectedDisplays > 0 {
        WarningText(text: .Panel.leftoverDisplays(count: model.disconnectedDisplays))
      }
    }
  }

  private var permissionsRow: some View {
    DisclosureRow(
      title: Text(.Panel.permissions),
      note: Text(permissions.allGranted ? .Setup.allowed : .Panel.permissionsMissing(count: permissions.missingCount)),
      warns: !permissions.allGranted, isExpanded: expanded == .permissions, onToggle: { toggle(.permissions) }
    ) {
      RowSymbol(name: "lock.shield")
    } detail: {
      VStack(alignment: .leading, spacing: 7) {
        permission(.Panel.accessibility, permissions.accessibility, request: permissions.requestAccessibility)
        permission(.Panel.screenRecording, permissions.screenRecording, request: permissions.requestScreenRecording)
        permission(.Panel.systemAudio, permissions.audioCapture, request: permissions.requestAudioCapture)
      }
    }
  }

  private func permission(
    _ title: LocalizedStringResource, _ status: HostPermissions.Status, request: @escaping () -> Void
  ) -> some View {
    let needsReopen = status == .needsRelaunch
    return settingRow(title, note: needsReopen ? .Panel.needsReopen : nil, warns: needsReopen) {
      PermissionControl(status: status, request: request, relaunch: permissions.relaunch)
    }
  }

  /// The optional virtual camera and microphone. Open, the one with a problem says it itself.
  private var captureRow: some View {
    let problem = expanded == .capture ? nil : cameraProblem ?? microphoneProblem
    return DisclosureRow(
      title: Text(.Panel.continuity), note: Text(problem ?? .Panel.cameraAndMicrophone), warns: problem != nil,
      isExpanded: expanded == .capture, onToggle: { toggle(.capture) }
    ) {
      RowSymbol(name: "arrow.left.arrow.right")
    } detail: {
      VStack(alignment: .leading, spacing: 7) {
        settingRow(.Panel.virtualCamera, note: cameraProblem, warns: true) {
          CameraControl(camera: model.camera)
        }
        // Said before the button is pressed: it asks for a password and cuts the Mac's sound for a moment.
        settingRow(
          .Panel.virtualMicrophone,
          note: microphoneProblem ?? (model.microphone.status == .installed ? nil : .Setup.microphoneNotInstalled),
          warns: microphoneProblem != nil
        ) {
          MicrophoneControl(microphone: model.microphone)
        }
      }
    }
  }

  private var cameraProblem: LocalizedStringResource? {
    switch model.camera.status {
    case .awaitingApproval: .Panel.cameraNotEnabled
    case .failed: .Panel.cameraIncomplete
    case .unknown, .notInstalled, .installing, .installed: nil
    }
  }

  private var microphoneProblem: LocalizedStringResource? {
    model.microphone.status == .failed ? .Setup.cameraFailed : nil
  }

  private func toggleRow(_ symbol: String, _ title: LocalizedStringResource, isOn: Binding<Bool>) -> some View {
    Toggle(isOn: isOn) {
      HStack(spacing: 10) {
        RowSymbol(name: symbol)
        RowTitle(title: Text(title))
      }
      .frame(maxWidth: .infinity, alignment: .leading)
    }
    .toggleStyle(.switch)
    .controlSize(.mini)
    .padding(.horizontal, 11)
    .padding(.vertical, 8)
  }

  /// One setting of an open row: its title, over what is wrong with it or else what it does, and its control.
  private func settingRow(
    _ title: LocalizedStringResource, note: LocalizedStringResource?, warns: Bool,
    @ViewBuilder control: () -> some View
  ) -> some View {
    HStack(spacing: 8) {
      RowTitle(title: Text(title), note: note.map { Text($0) }, warns: warns)
      Spacer()
      control()
        .labelStyle(.iconOnly)
        .controlSize(.small)
        .fixedSize()
    }
    .frame(minHeight: 22)
  }

  // MARK: - Footer

  private var footer: some View {
    HStack(spacing: 8) {
      Text(verbatim: "v\(HostUpdater.currentVersion)")
      updateStatus
        .controlSize(.mini)
      Spacer()
      Button(String(localized: .Panel.quit), action: HostAppDelegate.quit)
        .buttonStyle(.borderless)
        .keyboardShortcut("q")
    }
    .font(.subheadline)
    .foregroundStyle(.secondary)
    .padding(.horizontal, 14)
    .padding(.vertical, 8)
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

/// A card of rows, each keeping its own distance from the sides so that the dividers reach them.
private struct PanelBox<Content: View>: View {
  @ViewBuilder let content: Content

  var body: some View {
    VStack(alignment: .leading, spacing: 0) { content }
      .frame(maxWidth: .infinity, alignment: .leading)
      .background(.quaternary.opacity(0.22), in: .rect(cornerRadius: 9))
      .clipShape(.rect(cornerRadius: 9))
      .overlay {
        RoundedRectangle(cornerRadius: 9)
          .strokeBorder(.separator, lineWidth: 0.5)
      }
  }
}

/// A row that opens to its details. The system's `DisclosureGroup` changes the popover's height in one step, so the
/// details unfold in a `CollapsibleSection`.
private struct DisclosureRow<Icon: View, Detail: View>: View {
  let title: Text
  var note: Text?
  var warns = false
  /// What the button beside the chevron copies.
  var copies: String?
  /// Under the title; otherwise across the whole card, for what is centered in it.
  var indentsDetail = true
  let isExpanded: Bool
  let onToggle: () -> Void
  @ViewBuilder let icon: Icon
  @ViewBuilder let detail: () -> Detail

  var body: some View {
    VStack(alignment: .leading, spacing: 0) {
      Button(action: onToggle) {
        HStack(spacing: 10) {
          icon
          RowTitle(title: title, note: note, warns: warns)
          Spacer(minLength: copies == nil ? 4 : 28)
          Image(systemName: "chevron.right")
            .font(.subheadline.weight(.semibold))
            .foregroundStyle(.secondary)
            .rotationEffect(.degrees(isExpanded ? 90 : 0))
            .animation(.snappy(duration: 0.2, extraBounce: 0), value: isExpanded)
        }
        .padding(.vertical, 8)
        .contentShape(.rect)
      }
      .buttonStyle(.plain)
      // Beside the row's button, since a button can't hold another.
      .overlay(alignment: .trailing) {
        if let copies {
          CopyButton(text: copies)
            .padding(.trailing, 20)
        }
      }

      CollapsibleSection(isExpanded: isExpanded) {
        detail()
          .font(.subheadline)
          .frame(maxWidth: .infinity, alignment: .leading)
          .padding(.leading, indentsDetail ? 28 : 0)
          .padding(.bottom, 10)
      }
    }
    .padding(.horizontal, 11)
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

/// A row's title, over what there is to say about it.
private struct RowTitle: View {
  let title: Text
  var note: Text?
  var warns = false

  var body: some View {
    VStack(alignment: .leading, spacing: 2) {
      title
        .font(.body)
      note?
        .font(.subheadline)
        .foregroundStyle(warns ? AnyShapeStyle(.orange) : AnyShapeStyle(.secondary))
    }
    .fixedSize(horizontal: false, vertical: true)
  }
}

/// The symbol a row starts with, as wide as a `LinkIcon`.
private struct RowSymbol: View {
  let name: String
  var color = Color.secondary

  var body: some View {
    Image(systemName: name)
      .foregroundStyle(color)
      .frame(width: 18, height: 18)
      // Beside its row's title, which says it; a switch would take its name from the symbol.
      .accessibilityHidden(true)
  }
}

/// A device of the Devices tab.
private struct DeviceItemRow: View {
  let device: ListedDevice
  let trust: DeviceTrust

  @State private var isEditing = false
  @State private var draft = ""
  @FocusState private var fieldFocused: Bool

  var body: some View {
    HStack(spacing: 10) {
      DeviceIcon(kind: device.kind)
        .foregroundStyle(.secondary)
        .frame(width: 18, height: 18)

      if isEditing {
        TextField(device.ownName, text: $draft)
          .textFieldStyle(.roundedBorder)
          .focused($fieldFocused)
          .onSubmit { commit() }
          .onExitCommand { isEditing = false }
          .onChange(of: fieldFocused) { _, focused in
            if !focused, isEditing { commit() }
          }
      } else {
        VStack(alignment: .leading, spacing: 3) {
          Text(device.name)
            .lineLimit(1)
          WayIcons(ways: device.ways)
        }

        Spacer(minLength: 4)

        if device.isApproved {
          Menu {
            Button(String(localized: .Devices.rename), systemImage: "pencil", action: beginEditing)
            Button(String(localized: .Common.remove), systemImage: "trash", role: .destructive) {
              trust.remove(device.id)
            }
          } label: {
            Image(systemName: "ellipsis")
              .frame(width: 24, height: 24)
              .contentShape(.rect)
          }
          .menuStyle(.button)
          .buttonStyle(.borderless)
          .menuIndicator(.hidden)
          .fixedSize()
        }
      }
    }
    .padding(.horizontal, 11)
    .frame(minHeight: 48)
  }

  private func beginEditing() {
    draft = device.name
    isEditing = true
    fieldFocused = true
  }

  private func commit() {
    guard isEditing else { return }
    isEditing = false
    trust.rename(device.id, to: draft)
  }
}
