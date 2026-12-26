import CoreGraphics
import PinnaceProtocol
import SimulatorBridge

/// A client's touches on a simulator's screen, passed to the simulator as they come. Two fingers at most: a third is
/// left out.
final class SimulatorTouches {
  private struct Finger {
    let id: UInt8
    var point: CGPoint
    /// The edge it began at, if that is the picture's bottom, where the system takes a touch to go home.
    let edge: SimulatorEdge
  }

  private let simulator: Simulator
  private let screen: SimulatorScreen
  private var fingers: [Finger] = []
  /// How the picture was turned when the first finger went down. The fingers keep to it: going home from an app on its
  /// side turns the picture upright under them.
  private var orientation = SimulatorOrientation.upright

  init(simulator: Simulator, screen: SimulatorScreen) {
    self.simulator = simulator
    self.screen = screen
  }

  /// `x` and `y` are fractions of the picture as it is shown, from its top-left corner.
  func touch(finger id: UInt8, phase: TouchPhase, x: Double, y: Double) {
    switch phase {
    case .began:
      guard fingers.count < 2, !fingers.contains(where: { $0.id == id }) else { return }
      if fingers.isEmpty { orientation = screen.orientation }
      fingers.append(Finger(id: id, point: point(x, y), edge: y > 0.98 ? bottomEdge : .none))
      deliver(fingers.count == 1 ? .began : .moved, fingers)
    case .moved:
      guard let index = fingers.firstIndex(where: { $0.id == id }) else { return }
      fingers[index].point = point(x, y)
      deliver(.moved, fingers)
    case .ended, .cancelled:
      // The simulator has no cancel: a cancelled touch ends.
      guard let index = fingers.firstIndex(where: { $0.id == id }) else { return }
      let lifted = fingers.remove(at: index)
      if fingers.isEmpty {
        deliver(.ended, [lifted])
        return
      }
      deliver(.moved, fingers)
    }
  }

  /// Lifts the fingers still down, when the screen they are on is no longer shown.
  func end() {
    guard !fingers.isEmpty else { return }
    deliver(.ended, fingers)
    fingers = []
  }

  /// Where a place on the shown picture is on the surface, which the hardware holds upright.
  private func point(_ x: Double, _ y: Double) -> CGPoint {
    switch orientation {
    case .upright: CGPoint(x: x, y: y)
    case .upsideDown: CGPoint(x: 1 - x, y: 1 - y)
    case .topAtLeft: CGPoint(x: y, y: 1 - x)
    case .topAtRight: CGPoint(x: 1 - y, y: x)
    }
  }

  /// The surface's edge the shown picture's bottom is at.
  private var bottomEdge: SimulatorEdge {
    switch orientation {
    case .upright: .bottom
    case .upsideDown: .top
    case .topAtLeft: .right
    case .topAtRight: .left
    }
  }

  /// The simulator takes one phase for the whole event, so a second finger going down is a move with both points.
  private func deliver(_ phase: SimulatorTouch, _ touches: [Finger]) {
    guard let first = touches.first else { return }
    guard touches.count == 2 else {
      simulator.touch(phase, at: first.point, second: nil, from: first.edge, onScreen: screen.number)
      return
    }
    var second = touches[1].point
    simulator.touch(phase, at: first.point, second: &second, from: first.edge, onScreen: screen.number)
  }
}
