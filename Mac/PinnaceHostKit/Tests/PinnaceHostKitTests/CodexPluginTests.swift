@testable import PinnaceHostKit
import Testing

@Test func chatGPTAppTitlesMatchTheirThreads() {
  // The app collapses whitespace and cuts long previews short; a name the namer cut short ends in "…" either way.
  #expect(CodexDesktop.shows("Fix the  build", "Fix the\nbuild"))
  #expect(CodexDesktop.shows("Pinnace question test. Before anything else, call request_user_input w",
    "Pinnace question test. Before anything else, call request_user_input with one question"))
  #expect(CodexDesktop.shows("重构流程…", "重构流程…"))
  #expect(!CodexDesktop.shows("ChatGPT", "Fix the build"))
  #expect(!CodexDesktop.shows("", "Fix the build"))
}
