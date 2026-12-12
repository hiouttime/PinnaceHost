import AppKit
import SwiftUI

/// Covers the Mac's own displays while a phone uses it, so no one at the Mac sees the session: a window above
/// everything, the menu bar and the Dock included, on every display but the phone's, saying what is going on: that a
/// phone uses the Mac, or, once its connection dropped, that the Mac waits for it and a key gives the Mac back.
///
/// The windows belong to this app, so they go when it quits or crashes.
///
/// The pointer is clear over them: the phone moves it and draws its own, and the stream leaves it out, so it is only
/// ever seen here. It turns back into an arrow whenever another app comes forward, which WindowServer tells no client
/// about, and clears again when it next moves.
@MainActor
public final class PrivacyScreen {
  private var windows: [CGDirectDisplayID: NSWindow] = [:]
  /// What every cover says, shared by their views.
  private let state = CoverState()

  public init() {
    let connection = CGSDefaultConnection()
    // Without this, WindowServer takes the pointer's look only from the frontmost app, never this one.
    _ = CGSSetConnectionProperty(connection, connection, "SetsCursorInBackground" as CFString, kCFBooleanTrue)
  }

  /// Covers every display but `kept`, and follows displays that came, went or changed size since the last call.
  /// `waiting`: no phone is connected, and the Mac holds the stage for one that dropped.
  public func cover(keeping kept: Set<CGDirectDisplayID>, waiting: Bool) {
    state.waiting = waiting
    let screens = Dictionary(
      NSScreen.screens.compactMap { screen in
        screen.displayID.map { ($0, screen) }
      }.filter { !kept.contains($0.0) },
      uniquingKeysWith: { first, _ in first }
    )
    windows.filter { screens[$0.key] == nil }.forEach {
      $0.value.orderOut(nil)
      windows[$0.key] = nil
    }
    screens.forEach { id, screen in
      let window = windows[id] ?? Self.window(state)
      // Display changes come with every resize of the phone's display, and redrawing a cover that is already right flickers.
      if window.frame != screen.frame { window.setFrame(screen.frame, display: true) }
      if !window.isVisible { window.orderFrontRegardless() }
      windows[id] = window
    }
  }

  public func uncover() {
    guard !windows.isEmpty else { return }
    windows.values.forEach { $0.orderOut(nil) }
    windows.removeAll()
    // Where no app sets the pointer, as over the desktop, it would stay clear until something did.
    NSCursor.arrow.set()
  }

  private static func window(_ state: CoverState) -> NSWindow {
    let window = NSWindow(contentRect: .zero, styleMask: .borderless, backing: .buffered, defer: false)
    window.level = NSWindow.Level(rawValue: Int(CGShieldingWindowLevel()))
    window.collectionBehavior = [.canJoinAllSpaces, .stationary, .ignoresCycle, .fullScreenAuxiliary]
    window.backgroundColor = .black
    window.isOpaque = true
    window.isReleasedWhenClosed = false
    window.animationBehavior = .none
    window.contentView = ClearPointerView(content: NSHostingView(rootView: Cover(state: state)))
    return window
  }
}

/// Shows `content` with the pointer clear over it, though this app is in the background.
private final class ClearPointerView: NSView {
  private static let clear = NSCursor(image: NSImage(size: NSSize(width: 1, height: 1)), hotSpot: .zero)

  init(content: NSView) {
    super.init(frame: .zero)
    content.frame = bounds
    content.autoresizingMask = [.width, .height]
    addSubview(content)
    addTrackingArea(NSTrackingArea(
      rect: .zero, options: [.activeAlways, .inVisibleRect, .cursorUpdate, .mouseEnteredAndExited, .mouseMoved],
      owner: self
    ))
  }

  required init?(coder: NSCoder) { nil }

  // The pointer's updates come to the view under it, which is this one rather than the content's.
  override func hitTest(_ point: NSPoint) -> NSView? { frame.contains(point) ? self : nil }
  override func cursorUpdate(with event: NSEvent) { Self.clear.set() }
  override func mouseEntered(with event: NSEvent) { Self.clear.set() }
  // Another app coming forward turns the pointer back into an arrow.
  override func mouseMoved(with event: NSEvent) { Self.clear.set() }
}

@MainActor @Observable
private final class CoverState {
  var waiting = false
}

private struct Cover: View {
  let state: CoverState

  var body: some View {
    VStack(spacing: 18) {
      Image(systemName: state.waiting ? "dot.radiowaves.left.and.right" : "iphone.gen3.radiowaves.left.and.right")
        .font(.system(size: 64, weight: .light))
        .foregroundStyle(.white.opacity(0.85))
        .symbolEffect(.variableColor.iterative, isActive: state.waiting)
      // A phone whose app was closed while suspended, or that lost its network, drops the connection rather than
      // leaving, which keeps the Mac covered for a minute: the cover says how to have it back sooner.
      Text(state.waiting ? LocalizedStringResource.HostKit.privacyCoverWaitingTitle : .HostKit.privacyCoverTitle)
        .font(.title.weight(.semibold))
        .foregroundStyle(.white)
      Text(state.waiting ? LocalizedStringResource.HostKit.privacyCoverWaitingDetail : .HostKit.privacyCoverDetail)
        .font(.body)
        .foregroundStyle(.white.opacity(0.6))
    }
    .multilineTextAlignment(.center)
    .padding(40)
    .frame(maxWidth: .infinity, maxHeight: .infinity)
    .background(.black)
  }
}
