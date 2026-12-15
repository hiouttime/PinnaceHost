import PinnaceCore

// An app's Touch Bar is the Rust core's (`TouchBarItem`); an item is known by the path the host presses it by.

extension TouchBarItem: @retroactive Identifiable {
  public var id: [Int] {
    switch self {
    case .buttons(let items): items[0].path
    case .scrubber(let id, _): id
    case .slider(let item): item.path
    }
  }
}

extension TouchBarButton: @retroactive Identifiable {
  public var id: [Int] { path }
}

extension TouchBarSlider: @retroactive Identifiable {
  public var id: [Int] { path }
}
