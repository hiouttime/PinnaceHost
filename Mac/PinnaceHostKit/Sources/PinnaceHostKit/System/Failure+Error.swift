import Foundation
import PinnaceProtocol
@preconcurrency import ScreenCaptureKit

extension Failure {
  /// The case a client words for `error`, as the `…Failed` responses carry it. An error the host knows nothing of is
  /// passed on in its own words.
  public init(_ error: any Error) {
    self = switch error {
    case let error as MenuBarError: error.failure
    case let error as LaunchError: error.failure
    case let error as TouchBarReadError: error.failure
    case let error as StreamerError: error.failure
    case let error as AgentError: error.failure
    case let error as SCStreamError where error.code == .userDeclined: .screenRecording
    case is CancellationError: .other(detail: "Cancelled")
    default: .other(detail: String(describing: error))
    }
  }
}
