import ApplicationServices

/// Keeps the Mac's Dock auto-hidden at the bottom edge while held, behind `VirtualDisplay.dockStrip` where the phone's
/// pointer never reaches, then puts back how the user had it.
@MainActor
public struct DockHold {
  private static let bottom: Int32 = 2

  private let previous: (autoHide: Bool, orientation: Int32, pinning: Int32)?

  public init() {
    var orientation: Int32 = Self.bottom
    var pinning: Int32 = 0
    CoreDockGetOrientationAndPinning(&orientation, &pinning)
    let autoHide = CoreDockGetAutoHideEnabled().boolValue
    guard !autoHide || orientation != Self.bottom else {
      previous = nil
      return
    }
    previous = (autoHide, orientation, pinning)
    if orientation != Self.bottom {
      CoreDockSetOrientationAndPinning(Self.bottom, pinning)
    }
    if !autoHide {
      CoreDockSetAutoHideEnabled(true)
    }
  }

  public func release() {
    guard let previous else { return }
    if previous.orientation != Self.bottom {
      CoreDockSetOrientationAndPinning(previous.orientation, previous.pinning)
    }
    if !previous.autoHide {
      CoreDockSetAutoHideEnabled(false)
    }
  }
}
