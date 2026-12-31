import Foundation
import PinnaceHostKit
import PinnaceProtocol

/// Tells the operating phone when the Mac's authentication prompt comes or goes, so the phone can answer it in place of the Mac.
@MainActor
final class AuthPromptFeed {
  /// Sends to the session operating the Mac.
  private let tellController: (ControlResponse) -> Void
  /// The text of the prompt the operating phone was last told of; nil when it was told none is up.
  private var shown: String?
  /// Coalesces the focus and window events one prompt sets off into one look.
  private var look: Task<Void, Never>?

  init(tellController: @escaping (ControlResponse) -> Void) {
    self.tellController = tellController
  }

  /// Stops looking, with the session.
  func stop() {
    look?.cancel()
  }

  /// Looks for the prompt once focus or a window settles, and tells the operating phone when it has changed.
  func scheduleLook() {
    look?.cancel()
    look = Task {
      try? await Task.sleep(for: .milliseconds(60))
      guard !Task.isCancelled else { return }
      let text = await AuthPromptDialog.text()
      guard !Task.isCancelled, text != shown else { return }
      tell(text)
    }
  }

  /// A phone taking control may have been told of a prompt that is gone since, so it is told of the prompt now, or of none.
  func handOver() {
    look?.cancel()
    look = Task { tell(await AuthPromptDialog.text()) }
  }

  private func tell(_ text: String?) {
    shown = text
    tellController(.authPrompt(prompt: text.map { AuthPrompt(text: $0, method: .password) }))
  }
}
