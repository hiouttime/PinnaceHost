import AppKit

/// The Mac's pointer as the operating client draws it, the stream leaving it out: its shape as PNG at two pixels per
/// point, the hot spot in the middle, as `Blob.cursor` carries it.
///
/// WindowServer announces no change, but counts every time an app sets the pointer. The stream looks at the count with
/// each picture (`ScreenStreamer.pointerSet`), and so does each input here, which may come sooner. An app sets the pointer
/// once it has handled the input that moved it over something else, so one look follows the last input.
@MainActor
public final class PointerShape {
  /// The shape handed over last.
  public private(set) var png: Data?
  private var seed: Int32?
  private var trailing: Task<Void, Never>?
  private let changed: @MainActor (Data) -> Void

  public init(changed: @escaping @MainActor (Data) -> Void) {
    self.changed = changed
  }

  /// Looks at the shape now and once more a moment after the last call, handing over a new one.
  public func check() {
    trailing?.cancel()
    trailing = Task { [weak self] in
      guard (try? await Task.sleep(for: .milliseconds(50))) != nil else { return }
      self?.look()
    }
    look()
  }

  /// Hands the shape over even if it is the last one, to a client that has not seen it.
  public func handOver() {
    seed = nil
    png = nil
    check()
  }

  private func look() {
    let now = CGSCurrentCursorSeed()
    guard now != seed else { return }
    seed = now
    // The count also moves when an app sets the shape it already has.
    guard let picture = Self.picture(), picture != png else { return }
    png = picture
    changed(picture)
  }

  /// The pointer drawn with its hot spot in the middle, so the client puts the picture's center where the Mac's pointer is.
  /// It comes without a shadow, which WindowServer adds.
  private static func picture() -> Data? {
    guard let cursor = NSCursor.currentSystem else { return nil }
    let size = cursor.image.size
    // From the image's top-left.
    let hot = cursor.hotSpot
    let width = 2 * max(hot.x, size.width - hot.x)
    let height = 2 * max(hot.y, size.height - hot.y)
    guard let rep = NSBitmapImageRep(
      bitmapDataPlanes: nil, pixelsWide: Int((width * 2).rounded(.up)), pixelsHigh: Int((height * 2).rounded(.up)),
      bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB,
      bytesPerRow: 0, bitsPerPixel: 0
    ) else { return nil }
    rep.size = NSSize(width: width, height: height)
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
    cursor.image.draw(in: NSRect(x: width / 2 - hot.x, y: height / 2 - size.height + hot.y, width: size.width, height: size.height))
    NSGraphicsContext.restoreGraphicsState()
    return rep.representation(using: .png, properties: [:])
  }
}
