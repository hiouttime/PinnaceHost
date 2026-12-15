import Foundation
import PinnaceProtocol
import Testing

/// The words for the cases the host sends come from the package's catalog, with the Mac's own text inside them.
@Test func failureMessagesCarryTheMacsText() {
  #expect(String(localized: Failure.appNotInstalled(app: "ChatGPT").message).contains("ChatGPT"))
  #expect(String(localized: Failure.openFailed(detail: "-10814").message).contains("-10814"))
  #expect(String(localized: Failure.unknownProvider(provider: "warp").message).contains("warp"))
  #expect(String(localized: Failure.other(detail: "AXError -25204").message).contains("AXError -25204"))
  let refused = TailnetProblem.refused(message: "node not authorized")
  #expect(String(localized: refused.message).contains("node not authorized"))
}

@Test func failureMessagesAreWorded() {
  // A key that isn't in the catalog would come back as itself.
  let failures: [Failure] = [.accessibility, .screenRecording, .stillOpen, .windowUnreachable]
  for failure in failures {
    #expect(!String(localized: failure.message).isEmpty)
    #expect(String(localized: failure.message) != String(describing: failure))
  }
  #expect(String(localized: TailnetProblem.nodeRemoved.message).contains("Tailscale"))
}
