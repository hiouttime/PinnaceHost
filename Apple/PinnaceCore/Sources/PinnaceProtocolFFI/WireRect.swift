import CoreGraphics

// The binding hands a rectangle to Swift as `CGRect` (Core/ffi/uniffi.toml), going through `WireRect`, the record it
// crosses the FFI as; the generated code calls these two.
extension WireRect {
  public init(_ rect: CGRect) {
    self.init(x: rect.minX, y: rect.minY, width: rect.width, height: rect.height)
  }

  public var rect: CGRect { CGRect(x: x, y: y, width: width, height: height) }
}
