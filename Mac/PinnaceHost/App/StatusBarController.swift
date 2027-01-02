import AppKit
import Observation
import SwiftUI

/// Live visibility and LAN snapshot driven by `StatusBarController`'s `NSPopoverDelegate` callbacks, avoiding
/// SwiftUI `.task` / `.onDisappear` lifecycle retention inside a reused `NSPopover`.
@Observable
final class HostPanelState {
  var isShown = false
  var lanIPs = LocalMac.ips
  var localName = LocalMac.localName
  var hiddenIPs = LocalMac.hiddenIPs

  func refreshLAN() {
    let latestIPs = LocalMac.ips
    if latestIPs != lanIPs { lanIPs = latestIPs }
    let latestName = LocalMac.localName
    if latestName != localName { localName = latestName }
    let latestHidden = LocalMac.hiddenIPs
    if latestHidden != hiddenIPs { hiddenIPs = latestHidden }
  }
}

/// Standard macOS status item + `NSPopover` controller with top arrow beak and intrinsic auto-layout sizing.
final class StatusBarController: NSObject, NSPopoverDelegate {
  private let model: HostModel
  private let permissions: HostPermissions
  private let panelState = HostPanelState()
  private let statusItem: NSStatusItem
  private let popover = NSPopover()
  private var outsideClickMonitor: Any?
  private var pollTask: Task<Void, Never>?
  /// From the panel being asked for until it closes.
  private var wantsPanel = false
  /// Keeps the status item out of the menu bar, except while its panel is open.
  var hidesItem: Bool {
    didSet { statusItem.isVisible = !hidesItem || wantsPanel }
  }

  init(model: HostModel, permissions: HostPermissions, updater: HostUpdater, hidesItem: Bool) {
    self.model = model
    self.permissions = permissions
    self.hidesItem = hidesItem
    statusItem = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
    statusItem.isVisible = !hidesItem
    super.init()

    let hosting = NSHostingController(
      rootView: HostPanel(model: model, permissions: permissions, updater: updater, state: panelState)
    )
    hosting.sizingOptions = [.preferredContentSize]

    popover.contentViewController = hosting
    popover.behavior = .transient
    popover.animates = true
    popover.delegate = self

    if let button = statusItem.button {
      button.target = self
      button.action = #selector(togglePopover(_:))
    }
    NotificationCenter.default.addObserver(
      self, selector: #selector(windowMoved(_:)), name: NSWindow.didMoveNotification, object: nil
    )
    observeStatus()
  }

  @objc private func togglePopover(_ sender: AnyObject?) {
    if popover.isShown {
      popover.animates = true
      popover.performClose(sender)
    } else {
      showPanel()
    }
  }

  /// Opens the panel under the status item, as a click on it does. A hidden item shows for as long as its panel does.
  func showPanel() {
    guard !popover.isShown else { return }
    wantsPanel = true
    statusItem.isVisible = true
    popover.animates = true
    NSApp.activate()
    placePanel()
    installOutsideClickMonitor()
  }

  /// A status item just made or shown reaches its place in the menu bar in several moves. Until then a popover doesn't
  /// open, or stays where the item was, so the panel goes along with each.
  @objc private func windowMoved(_ notification: Notification) {
    guard wantsPanel, notification.object as? NSWindow === statusItem.button?.window else { return }
    placePanel()
  }

  private func placePanel() {
    guard let button = statusItem.button else { return }
    popover.show(relativeTo: button.bounds, of: button, preferredEdge: .minY)
  }

  func popoverWillShow(_ notification: Notification) {
    permissions.refresh()
    permissions.refreshLoginItem()
    panelState.refreshLAN()
    panelState.isShown = true

    pollTask?.cancel()
    pollTask = Task { @MainActor [permissions, panelState] in
      var tick = 0
      while !Task.isCancelled {
        try? await Task.sleep(for: .seconds(1))
        guard !Task.isCancelled else { break }
        permissions.refresh()
        tick &+= 1
        if tick.isMultiple(of: 2) {
          panelState.refreshLAN()
        }
      }
    }
  }

  func popoverDidShow(_ notification: Notification) {
    popover.contentViewController?.view.window?.makeKey()
    // Let SwiftUI drive in-place accordion/tab resizing directly without competing AppKit window animations.
    popover.animates = false
  }

  func popoverDidClose(_ notification: Notification) {
    pollTask?.cancel()
    pollTask = nil
    wantsPanel = false
    panelState.isShown = false
    popover.animates = true
    statusItem.isVisible = !hidesItem
    removeOutsideClickMonitor()
  }

  private func installOutsideClickMonitor() {
    removeOutsideClickMonitor()
    outsideClickMonitor = NSEvent.addGlobalMonitorForEvents(matching: [.leftMouseDown, .rightMouseDown]) {
      [weak self] _ in
      MainActor.assumeIsolated {
        guard let self, self.popover.isShown else { return }
        self.popover.animates = true
        self.popover.performClose(nil)
      }
    }
  }

  private func removeOutsideClickMonitor() {
    if let monitor = outsideClickMonitor {
      NSEvent.removeMonitor(monitor)
      outsideClickMonitor = nil
    }
  }

  private func observeStatus() {
    let allGranted = withObservationTracking {
      permissions.allGranted
    } onChange: { [weak self] in
      Task { @MainActor in self?.observeStatus() }
    }
    let hasRelayIssue = withObservationTracking {
      model.relayFailure != nil || model.trust == nil
    } onChange: { [weak self] in
      Task { @MainActor in self?.observeStatus() }
    }

    // `popoverWillShow` / `popoverDidClose` and the setup window poll permissions only while visible on screen;
    // nothing polls in the background once closed.
    updateIcon(hasWarning: !allGranted || hasRelayIssue)
  }

  private func updateIcon(hasWarning: Bool) {
    guard let button = statusItem.button else { return }
    guard let base = NSImage(named: "MenuBarIcon") else { return }
    if !hasWarning {
      base.isTemplate = true
      button.image = base
      return
    }
    let symbolConfig = NSImage.SymbolConfiguration(pointSize: 11, weight: .semibold)
    guard let warning = NSImage(systemSymbolName: "exclamationmark.triangle.fill", accessibilityDescription: nil)?
      .withSymbolConfiguration(symbolConfig)
    else {
      base.isTemplate = true
      button.image = base
      return
    }
    let spacing: CGFloat = 3
    let height = max(base.size.height, warning.size.height)
    let totalSize = NSSize(width: base.size.width + spacing + warning.size.width, height: height)
    let combined = NSImage(size: totalSize, flipped: false) { _ in
      base.draw(
        in: NSRect(
          x: 0,
          y: (height - base.size.height) / 2,
          width: base.size.width,
          height: base.size.height
        )
      )
      warning.draw(
        in: NSRect(
          x: base.size.width + spacing,
          y: (height - warning.size.height) / 2,
          width: warning.size.width,
          height: warning.size.height
        )
      )
      return true
    }
    combined.isTemplate = true
    button.image = combined
  }
}
