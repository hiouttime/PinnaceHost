import PinnaceCore

extension ControlRequest {
  /// The phases this request may be sent in. A request outside them is a protocol violation.
  public var phases: Set<RelayPhase> {
    switch self {
    case .requestCode, .passkeyCommit, .passkeyReveal, .authenticate: [.admission]
    case .requestPairing: [.admission, .admitted]
    case .beginSession: [.admitted]
    // Sent before `sessionReady` too, as a client may leave while its session starts.
    case .leave: [.admitted, .starting, .session]
    case .fetchPreview, .fetchThreads, .watchThread, .unwatchThread, .startThread, .sendPrompt, .answerRequest,
      .interruptThread, .renameThread, .fetchModels, .forkThread, .revertThread, .compactThread, .startReview,
      .fetchItemImage, .sendTerminalInput, .bridgeDevice:
      [.admitted, .session]
    case .takeControl, .resizeDisplay, .requestKeyframe, .setMaxBitrate, .setFitsContent, .text, .leaveTextInput,
      .fetchMenuBar, .fetchMenu, .pressMenuItem, .fetchTouchBar, .pressTouchBarItem, .setTouchBarValue, .fetchLauncher,
      .openApp, .showWindow, .closeWindow, .unlock, .setAudio, .captureFailed,
      .fetchDockMenu, .pressDockMenuItem, .setPasteboard: [.session]
    }
  }
}

/// The phases of a relay connection, in order (`Host/Protocol/v1.md`, section 6).
public enum RelayPhase: Sendable, Hashable {
  /// From the preambles until `hello`.
  case admission
  /// After `hello`, until `beginSession`.
  case admitted
  /// After `beginSession`, until `sessionReady`.
  case starting
  /// After `sessionReady`.
  case session
}
