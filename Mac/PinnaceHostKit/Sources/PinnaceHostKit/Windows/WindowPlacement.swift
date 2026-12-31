import ApplicationServices
import CoreGraphics
import PinnaceProtocol

/// A window on the phone's display and how it was before it came, so `AppLauncher.restore(_:to:)` can put it back.
public struct WindowPlacement: Sendable {
  public let processIdentifier: pid_t
  public let windowID: CGWindowID
  /// Its frame outside full screen before it came; nil when it was there already.
  public let frame: CGRect?
  var wasFullScreen = false
  var wasMinimized = false
  /// Its app goes on, and shows a window of its own, only once this one is answered, as one asking to sign in.
  public internal(set) var isModal = false
}

public enum LaunchError: Error, CustomStringConvertible {
  case notTrusted
  case displayNotFound(String)
  case openFailed(String)
  case noWindow
  case windowNotFound
  /// The window is there, but not among those Accessibility lists, as on a Space the Mac didn't switch to.
  case windowUnreachable
  /// The app didn't answer Accessibility, with this AXError.
  case notResponding(Int32)
  case cannotMove
  case cannotClose

  public var description: String {
    switch self {
    case .notTrusted: "Not trusted for Accessibility"
    case .displayNotFound(let name): "No display named \(name)"
    case .openFailed(let reason): "Can't open the app: \(reason)"
    case .noWindow: "The app has no window to show"
    case .windowNotFound: "The window is gone"
    case .windowUnreachable: "The window isn't among those Accessibility lists"
    case .notResponding(let code): "The app didn't answer Accessibility: AXError \(code)"
    case .cannotMove: "The window can't be moved to the display"
    case .cannotClose: "The window has no close button"
    }
  }

  /// The case a client words for the person.
  public var failure: Failure {
    switch self {
    case .notTrusted: .accessibility
    case .displayNotFound: .virtualDisplay
    case .openFailed(let reason): .openFailed(detail: reason)
    case .noWindow: .noWindow
    case .windowNotFound: .windowGone
    case .windowUnreachable: .windowUnreachable
    case .notResponding: .notResponding
    case .cannotMove: .cannotMove
    case .cannotClose: .noCloseButton
    }
  }
}
