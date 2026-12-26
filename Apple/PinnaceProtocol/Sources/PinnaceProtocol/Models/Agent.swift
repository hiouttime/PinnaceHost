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

  /// Whether the host declared `capability` for this thread.
  public func supports(_ capability: AgentCapability) -> Bool {
    capabilities.contains(capability)
  }
}

extension AgentSettings {
  /// Current value of declarative config option `key`.
  public func option(_ key: String) -> String? {
    options.first { $0.key == key }?.value
  }

  /// Updates or clears declarative config option `key`.
  public mutating func setOption(_ key: String, to value: String?) {
    options.removeAll { $0.key == key }
    if let value {
      options.append(AgentSettingValue(key: key, value: value))
    }
  }

  /// Returns a copy with declarative config option `key` updated or cleared.
  public func settingOption(_ key: String, to value: String?) -> AgentSettings {
    var next = self
    next.setOption(key, to: value)
    return next
  }
}

extension AgentConfigOption {
  /// Merges model-scoped options with thread/provider-scoped options, preserving declaration order and deduplicating by `id`.
  public static func merged(model: [AgentConfigOption], provider: [AgentConfigOption]) -> [AgentConfigOption] {
    var seen = Set<String>()
    return (model + provider).filter { seen.insert($0.id).inserted }
  }
}

extension AgentItem: @retroactive Identifiable {}
