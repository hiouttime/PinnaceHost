import Foundation
import PinnaceCore

/// `Result` needs its failure to be an `Error`; a Mac's failure reaches the client as a value, never thrown.
extension Failure: @retroactive Error {}

// The words for what the host sends as cases, for the host and the app alike to show in their own language. The Mac's
// own text in a case (a reason, an app's name) goes into the sentence as it is.

extension Failure {
  /// What went wrong and, where the person can do something about it, what to do.
  public var message: LocalizedStringResource {
    switch self {
    case .accessibility: .Failures.accessibility
    case .screenRecording: .Failures.screenRecording
    case .audioRecording: .Failures.audioRecording
    case .virtualDisplay: .Failures.virtualDisplay
    case .unsupportedCodecs: .Failures.unsupportedCodecs
    case .screenLocked: .Failures.screenLocked
    case .noMenuBar: .Failures.noMenuBar
    case .changed: .Failures.changed
    case .notInDock: .Failures.notInDock
    case .notResponding: .Failures.notResponding
    case .noWindow: .Failures.noWindow
    case .windowGone: .Failures.windowGone
    case .windowUnreachable: .Failures.windowUnreachable
    case .cannotMove: .Failures.cannotMove
    case .noCloseButton: .Failures.noCloseButton
    case .stillOpen: .Failures.stillOpen
    case .openFailed(let detail): .Failures.openFailed(detail: detail)
    case .unknownProvider(let provider): .Failures.unknownProvider(provider: provider)
    case .threadNotFound: .Failures.threadNotFound
    case .appNotInstalled(let app): .Failures.appNotInstalled(app: app)
    case .other(let detail): .Failures.other(detail: detail)
    case .readOnly: .Failures.readOnly
    case .requestGone: .Failures.requestGone
    case .endedAtHost: .Failures.endedAtHost
    }
  }
}

extension TailnetProblem {
  /// Why the device isn't on the tailnet and, where it helps, what to do.
  public var message: LocalizedStringResource {
    switch self {
    case .nodeRemoved: .Failures.tailnetNodeRemoved
    case .keyExpired: .Failures.tailnetKeyExpired
    case .noLoginLink: .Failures.tailnetNoLoginLink
    case .loginTimedOut: .Failures.tailnetLoginTimedOut
    case .loginEnded: .Failures.tailnetLoginEnded
    case .badState(let detail): .Failures.tailnetBadState(detail: detail)
    case .refused(let message): .Failures.tailnetRefused(message: message)
    case .other(let detail): .Failures.tailnetOther(detail: detail)
    }
  }
}
