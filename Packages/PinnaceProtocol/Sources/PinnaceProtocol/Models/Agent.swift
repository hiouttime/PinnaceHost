import PinnaceCore

// Threads and items are the Rust core's types; these add what the Swift side needs on top.

extension ThreadState {
  /// The thread is working, or waiting on the person.
  public var isActive: Bool {
    switch self {
    case .running, .waiting: true
    case .idle, .done, .failed: false
    }
  }
}

extension AgentThread: @retroactive Identifiable {
  /// The thread across providers: its id is only its provider's.
  public var key: String { "\(provider):\(id)" }
}

extension AgentItem: @retroactive Identifiable {}
