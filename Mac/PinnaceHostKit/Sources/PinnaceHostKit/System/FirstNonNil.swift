extension Sequence {
  /// The first non-nil result of `transform`, which is called once per element up to it. `lazy.compactMap(_:).first`
  /// calls it twice for the element it returns, and traps if the second call gives nil: so it can't be used over live
  /// state, such as an app's Accessibility tree, nor to make something, such as a virtual display.
  public func firstNonNil<T>(_ transform: (Element) throws -> T?) rethrows -> T? {
    for element in self {
      if let value = try transform(element) { return value }
    }
    return nil
  }
}
