import ApplicationServices
import PinnaceHostKit
import PinnaceProtocol
import Testing

/// The host's errors reach the phone as the cases it words, with only the Mac's own text in them.
@Test func hostErrorsBecomeFailures() {
  #expect(Failure(MenuBarError.notTrusted) == .accessibility)
  #expect(Failure(MenuBarError.itemNotFound) == .changed)
  #expect(Failure(MenuBarError.accessibility(.cannotComplete)) == .notResponding)
  #expect(Failure(MenuBarError.accessibility(.failure)) == .other(detail: "AXError -25200"))
  #expect(Failure(LaunchError.displayNotFound("Pinnace")) == .virtualDisplay)
  #expect(Failure(LaunchError.openFailed("The file doesn't exist.")) == .openFailed(detail: "The file doesn't exist."))
  #expect(Failure(LaunchError.cannotClose) == .noCloseButton)
  #expect(Failure(TouchBarReadError.itemNotFound) == .changed)
  #expect(Failure(TouchBarReadError.accessibility(.cannotComplete)) == .notResponding)
  #expect(Failure(StreamerError.displayNotShareable) == .virtualDisplay)
  #expect(Failure(StreamerError.audioTapUnavailable) == .audioRecording)
  #expect(Failure(AgentError.pluginNotFound("warp")) == .unknownProvider(provider: "warp"))
  #expect(Failure(AgentError.appNotInstalled("ChatGPT")) == .appNotInstalled(app: "ChatGPT"))
  #expect(Failure(AgentError.actionFailed("Not a link: x")) == .other(detail: "Not a link: x"))
}
