import Dispatch
import IOSurface
import SimulatorBridge

/// Which screen of a simulator that folds is lit. No property tells, and the device may as well be folded in Xcode's own
/// window: the screen that is off is black to the last pixel. Confined to the queue it is made with.
final class LitScreen: @unchecked Sendable {
  private let screens: [SimulatorScreen]
  private let changed: () -> Void
  /// Whether a screen shows anything but black, by its number, once it has been looked at.
  private var hasPicture: [UInt32: Bool] = [:]
  /// The lit screen's, nil until each has been looked at. With both black, asleep or halfway from one to the other, it
  /// is still the last one, and with both lit too.
  private(set) var number: UInt32?

  /// Calls `changed` on `queue` when `number` has changed.
  init(of screens: [SimulatorScreen], on queue: DispatchQueue, changed: @escaping () -> Void) {
    self.screens = screens
    self.changed = changed
    for screen in screens {
      let number = screen.number
      screen.start(on: queue, frame: { [weak self] in self?.look(at: $0, of: number) }, turned: { _ in })
    }
  }

  deinit { screens.forEach { $0.stop() } }

  private func look(at surface: IOSurfaceRef, of screen: UInt32) {
    let isLit = Self.hasPicture(surface)
    guard hasPicture[screen] != isLit else { return }
    hasPicture[screen] = isLit
    guard hasPicture.count == screens.count else { return }
    let lit = hasPicture.filter(\.value).keys
    let now = number.flatMap { lit.contains($0) || lit.isEmpty ? $0 : nil } ?? lit.min() ?? 1
    guard now != number else { return }
    number = now
    changed()
  }

  /// Looks at one pixel in 49, up to the first that isn't black.
  private static func hasPicture(_ surface: IOSurfaceRef) -> Bool {
    IOSurfaceLock(surface, .readOnly, nil)
    defer { IOSurfaceUnlock(surface, .readOnly, nil) }
    let base = IOSurfaceGetBaseAddress(surface), row = IOSurfaceGetBytesPerRow(surface)
    return stride(from: 0, to: IOSurfaceGetHeight(surface), by: 7).contains { y in
      stride(from: 0, to: IOSurfaceGetWidth(surface), by: 7).contains { x in
        // Its colours, without the alpha in the top byte.
        base.loadUnaligned(fromByteOffset: y * row + x * 4, as: UInt32.self) & 0xFFFFFF != 0
      }
    }
  }
}
