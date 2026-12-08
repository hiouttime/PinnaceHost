import AppKit
import CoreGraphics
import PinnaceProtocol

/// Drives the Mac's mouse for a remote pointer: moves, drags, presses with double-click counting, and scrolls.
public struct PointerInjector {
  private static let buttons: [(bit: UInt8, button: CGMouseButton, down: CGEventType, up: CGEventType, dragged: CGEventType)] = [
    (1 << 0, .left, .leftMouseDown, .leftMouseUp, .leftMouseDragged),
    (1 << 1, .right, .rightMouseDown, .rightMouseUp, .rightMouseDragged),
    (1 << 2, .center, .otherMouseDown, .otherMouseUp, .otherMouseDragged),
  ]

  /// The buttons held: bit 0 left, bit 1 right, bit 2 middle.
  public private(set) var held: UInt8 = 0
  private var clickCount: Int64 = 1
  private var lastDown: (location: CGPoint, time: ContinuousClock.Instant, button: CGMouseButton)?
  private var scrollResidual = CGVector.zero
  /// The scroll under way has moved since its fingers landed.
  private var scrollHasMoved = false

  public init() {}

  /// Whether any button is held, as in a drag.
  public var isPressing: Bool { held != 0 }

  /// Moves the pointer to `location`, in global display points, and presses or releases buttons until exactly
  /// `pressed` (bit 0 left, bit 1 right, bit 2 middle) are held.
  public mutating func move(to location: CGPoint, pressed: UInt8) {
    let changed = Self.buttons.filter { (held ^ pressed) & $0.bit != 0 }
    guard !changed.isEmpty else {
      let dragging = Self.buttons.first { held & $0.bit != 0 }
      return post(dragging?.dragged ?? .mouseMoved, at: location, button: dragging?.button ?? .left)
    }
    for entry in changed {
      if pressed & entry.bit != 0 {
        // Apps see a double click only when the second press says so.
        let now = ContinuousClock.now
        let repeated = lastDown.map {
          $0.button == entry.button
            && $0.time.duration(to: now) < .seconds(NSEvent.doubleClickInterval)
            && hypot($0.location.x - location.x, $0.location.y - location.y) < 8
        } ?? false
        clickCount = repeated ? clickCount + 1 : 1
        lastDown = (location, now, entry.button)
      }
      post(pressed & entry.bit != 0 ? entry.down : entry.up, at: location, button: entry.button)
    }
    held = pressed
  }

  /// Releases every button still held, where the pointer is now, as when the phone went mid-drag.
  public mutating func releaseButtons() {
    guard held != 0, let location = CGEvent(source: nil)?.location else { return }
    move(to: location, pressed: 0)
  }

  /// Scrolls the content under `location` by `delta` points, positive right and down, as one event of a trackpad
  /// gesture in `phase`.
  public mutating func scroll(at location: CGPoint, by delta: CGVector, phase: ScrollGesturePhase) {
    // The scroll goes to the window under the pointer, so the pointer goes there first.
    if held == 0, phase == .began { post(.mouseMoved, at: location, button: .left) }
    // Events carry whole points; the rest waits for the next one so slow scrolls still move.
    let total = CGVector(dx: scrollResidual.dx + delta.dx, dy: scrollResidual.dy + delta.dy)
    let whole = CGVector(dx: total.dx.rounded(.towardZero), dy: total.dy.rounded(.towardZero))
    scrollResidual = CGVector(dx: total.dx - whole.dx, dy: total.dy - whole.dy)
    // As a trackpad's: fingers landing may begin a scroll, which begins with the first that moves, and is cancelled if
    // none did.
    let (scrollPhase, momentumPhase): (CGScrollPhase?, UInt32) = switch phase {
    case .began: (.mayBegin, 0)
    case .changed: (scrollHasMoved ? .changed : .began, 0)
    case .ended: (scrollHasMoved ? .ended : .cancelled, 0)
    case .momentumBegan: (nil, CGMomentumScrollPhase.begin.rawValue)
    case .momentum: (nil, CGMomentumScrollPhase.continuous.rawValue)
    case .momentumEnded: (nil, CGMomentumScrollPhase.end.rawValue)
    }
    scrollHasMoved = phase == .changed
    // Wheel deltas are positive when the content moves down or right, as on a trackpad with natural scrolling.
    let event = CGEvent(
      scrollWheelEvent2Source: nil, units: .pixel, wheelCount: 2, wheel1: Int32(whole.dy), wheel2: Int32(whole.dx),
      wheel3: 0
    )
    event?.setIntegerValueField(.scrollWheelEventIsContinuous, value: 1)
    event?.setIntegerValueField(.scrollWheelEventScrollPhase, value: Int64(scrollPhase?.rawValue ?? 0))
    event?.setIntegerValueField(.scrollWheelEventMomentumPhase, value: Int64(momentumPhase))
    // A new event is placed where the pointer was when it was made, before the move above has gone through, and the
    // whole gesture stays with the view its first event lands on: the last click's, not the finger's.
    event?.location = location
    event?.post(tap: .cghidEventTap)
    // A trackpad follows each scroll event of its gesture with a gesture event of the same phase; without it AppKit
    // takes the scroll for a wheel's, so swiping between pages or photos, which tracks the gesture, never starts.
    guard let scrollPhase else { return }
    postGesture(Self.hidScroll, phase: scrollPhase.rawValue, at: location) {
      $0.setDoubleValueField(Self.gestureScrollX, value: whole.dx)
      $0.setDoubleValueField(Self.gestureScrollY, value: whole.dy)
    }
  }

  /// Zooms the content under `location` by `amount`, 0.1 for a tenth bigger, as one event of a trackpad pinch in
  /// `phase`.
  public func magnify(at location: CGPoint, by amount: Double, phase: MagnifyPhase) {
    if held == 0, phase == .began { post(.mouseMoved, at: location, button: .left) }
    let gesturePhase: CGScrollPhase = switch phase {
    case .began: .began
    case .changed: .changed
    case .ended: .ended
    }
    postGesture(Self.hidZoom, phase: gesturePhase.rawValue, at: location) {
      $0.setDoubleValueField(Self.gestureZoomValue, value: amount)
    }
  }

  /// Posts a trackpad gesture event of IOKit's HID event type `hidType`, which `fill` gives its values. The type and
  /// its fields are private; their numbers are those Mac Mouse Fix and Hammerspoon post.
  private func postGesture(_ hidType: Int64, phase: UInt32, at location: CGPoint, fill: (CGEvent) -> Void) {
    guard let event = CGEvent(source: nil) else { return }
    event.setIntegerValueField(Self.eventType, value: Self.gestureEventType)
    event.setIntegerValueField(Self.gestureHIDType, value: hidType)
    // IOHIDEventPhaseBits, which share their values with CGScrollPhase.
    event.setIntegerValueField(Self.gesturePhase, value: Int64(phase))
    fill(event)
    event.location = location
    event.post(tap: .cghidEventTap)
  }

  private static let eventType = CGEventField(rawValue: 55)!
  /// NSEventTypeGesture.
  private static let gestureEventType: Int64 = 29
  private static let gestureHIDType = CGEventField(rawValue: 110)!
  private static let gestureZoomValue = CGEventField(rawValue: 113)!
  private static let gestureScrollX = CGEventField(rawValue: 116)!
  private static let gestureScrollY = CGEventField(rawValue: 119)!
  private static let gesturePhase = CGEventField(rawValue: 132)!
  /// kIOHIDEventTypeScroll and kIOHIDEventTypeZoom.
  private static let hidScroll: Int64 = 6
  private static let hidZoom: Int64 = 8

  private func post(_ type: CGEventType, at location: CGPoint, button: CGMouseButton) {
    let event = CGEvent(mouseEventSource: nil, mouseType: type, mouseCursorPosition: location, mouseButton: button)
    event?.setIntegerValueField(.mouseEventClickState, value: clickCount)
    event?.post(tap: .cghidEventTap)
  }
}
