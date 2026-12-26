import Dispatch
import PinnaceProtocol
import SimulatorBridge

/// A booted simulator's screen, shown to one session in place of the display, and the touches that go to it.
public final class DeviceScreen: @unchecked Sendable {
  let simulator: Simulator
  /// The simulator's picture, which `ScreenStreamer` shows.
  let picture: SimulatorScreen
  /// Touches wait here for the simulator, never the session's queue or the main one.
  private let queue = DispatchQueue(label: "PinnaceHost.touches", qos: .userInteractive)
  /// Confined to `queue`.
  private let touches: SimulatorTouches

  init(simulator: Simulator, picture: SimulatorScreen) {
    self.simulator = simulator
    self.picture = picture
    touches = SimulatorTouches(simulator: simulator, screen: picture)
  }

  /// Delivers a finger's touch at fractions `x` and `y` of the picture as it is shown, upright.
  public func touch(finger: UInt8, phase: TouchPhase, x: Double, y: Double) {
    queue.async { [self] in touches.touch(finger: finger, phase: phase, x: x, y: y) }
  }

  /// Lifts the fingers still down.
  public func end() {
    queue.async { [self] in touches.end() }
  }
}
