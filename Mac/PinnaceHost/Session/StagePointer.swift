import CoreGraphics
import Foundation
import PinnaceHostKit
import PinnaceProtocol

/// The phone's pointer on the stage: where its touches land, and the glide after a flick. Places come as fractions of
/// the stage's area, from 0 at its top-left to 1 at its bottom-right.
final class StagePointer {
  private var injector = PointerInjector()
  /// The glide after the phone's last flick, while it runs.
  private var glide: Task<Void, Never>?
  /// How far the phone's scroll has moved the content since its `.began`, in points; nil between scrolls.
  private var scrolled: CGVector?

  /// Moves the pointer and holds `buttons`. Minimizing leaves the phone showing nothing, and full screen switches the
  /// Spaces of every display; hovering opens the green button's menu, which moves and tiles the window. So the pointer
  /// doesn't go onto `titleBarButtons`, given from the area's top-left, unless a drag that began elsewhere passes over
  /// them. Returns where this let go of the left button, as a tap or a drag ends, or nil.
  func move(x: Double, y: Double, buttons: UInt8, in area: CGRect, avoiding titleBarButtons: [CGRect]) -> CGPoint? {
    let at = location(x, y, in: area)
    let onButton = titleBarButtons.contains {
      $0.offsetBy(dx: area.minX, dy: area.minY).insetBy(dx: -2, dy: -2).contains(at)
    }
    guard injector.isPressing || !onButton else { return nil }
    let leftWasHeld = injector.held & 1 != 0
    injector.move(to: at, pressed: buttons)
    return leftWasHeld && buttons & 1 == 0 ? at : nil
  }

  /// Moves the pointer to a global point with nothing held, as back to where it was before the sessions.
  func move(to point: CGPoint) {
    injector.move(to: point, pressed: 0)
  }

  func scroll(x: Double, y: Double, dx: Double, dy: Double, phase: ScrollGesturePhase, on stage: VirtualDisplay) {
    let area = stage.area
    let at = location(x, y, in: area)
    let delta = CGVector(dx: dx * area.width, dy: dy * area.height)
    switch phase {
    case .momentumBegan:
      stopGlide(at: at)
      injector.scroll(at: at, by: .zero, phase: .momentumBegan)
      glide = Task { [weak stage] in await runGlide(x: x, y: y, in: area, on: stage, velocity: delta) }
    case .momentumEnded:
      stopGlide(at: at)
    case .momentum:
      injector.scroll(at: at, by: delta, phase: phase)
    case .began, .changed, .ended:
      // `.changed` and `.ended` carry the distance since `.began`, so a `.changed` lost as a datagram is made up by the
      // next, and one that arrives after its scroll's `.ended` goes nowhere.
      guard let applied = phase == .began ? .zero : scrolled else { return }
      let step = CGVector(dx: delta.dx - applied.dx, dy: delta.dy - applied.dy)
      // A trackpad's `.ended` doesn't move, so what the lost `.changed` didn't bring goes ahead of it.
      if phase == .ended, step != .zero { injector.scroll(at: at, by: step, phase: .changed) }
      injector.scroll(at: at, by: phase == .ended ? .zero : step, phase: phase)
      scrolled = phase == .ended ? nil : delta
    }
  }

  func magnify(x: Double, y: Double, amount: Double, phase: MagnifyPhase, in area: CGRect) {
    injector.magnify(at: location(x, y, in: area), by: amount, phase: phase)
  }

  /// Lets go of whatever is held: a phone gone mid-drag would leave it held, and the Mac's own clicks with it.
  func releaseButtons() {
    glide?.cancel()
    glide = nil
    injector.releaseButtons()
  }

  /// Glides a flick on from `velocity`, in points per second, as a trackpad's driver does: here rather than on the phone,
  /// so the network's jitter doesn't make it stutter.
  private func runGlide(x: Double, y: Double, in area: CGRect, on stage: VirtualDisplay?, velocity: CGVector) async {
    let at = location(x, y, in: area)
    var velocity = velocity
    var last = ContinuousClock.now
    while true {
      try? await Task.sleep(for: .milliseconds(8))
      // `stopGlide` ends a glide it cancels itself, so the next scroll's events never come before the end.
      guard !Task.isCancelled else { return }
      let now = ContinuousClock.now
      let elapsed = (now - last) / .seconds(1)
      last = now
      // UIScrollView's normal deceleration, which the phone also follows: 0.998 of the velocity is kept every millisecond.
      let decay = pow(0.998, elapsed * 1000)
      velocity = CGVector(dx: velocity.dx * decay, dy: velocity.dy * decay)
      guard stage?.area == area, hypot(velocity.dx, velocity.dy) > 20 else { break }
      injector.scroll(at: at, by: CGVector(dx: velocity.dx * elapsed, dy: velocity.dy * elapsed), phase: .momentum)
    }
    glide = nil
    if let current = stage?.area {
      injector.scroll(at: location(x, y, in: current), by: .zero, phase: .momentumEnded)
    }
  }

  private func stopGlide(at location: CGPoint) {
    guard let glide else { return }
    glide.cancel()
    self.glide = nil
    injector.scroll(at: location, by: .zero, phase: .momentumEnded)
  }

  /// The global point at fractions `x`, `y` of `bounds`, kept inside it.
  private func location(_ x: Double, _ y: Double, in bounds: CGRect) -> CGPoint {
    CGPoint(
      x: bounds.minX + min(max(x, 0), 1) * (bounds.width - 1),
      y: bounds.minY + min(max(y, 0), 1) * (bounds.height - 1)
    )
  }
}
