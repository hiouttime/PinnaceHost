import ApplicationServices
import Foundation

/// Checks `body` now, then after each of `events` that `wakes` accepts, until it gives a value. When the events end, it
/// is checked once more, in case an event never came.
func check<Value, Event>(
  _ body: () -> Value?,
  on events: AsyncStream<Event>,
  when wakes: (Event) -> Bool = { _ in true }
) async -> Value? {
  if let value = body() { return value }
  for await event in events where wakes(event) {
    if let value = body() { return value }
  }
  return body()
}

extension AsyncStream<WindowServerEvent> {
  /// These events, and the app's own word that a window may have come forward: one opening or taking focus, or the
  /// app being shown or activated. Reopening a hidden app brings its windows back with no window-server event about
  /// windows nobody watches, and a wait on those events alone ran its full 30 s.
  func merged(withWindowNotificationsOf processIdentifier: pid_t) -> AsyncStream<Void> {
    let (stream, continuation) = AsyncStream<Void>.makeStream()
    let forwarding = Task {
      for await _ in self { continuation.yield() }
      continuation.finish()
    }
    var created: AXObserver?
    AXObserverCreate(processIdentifier, { _, _, _, context in
      guard let context else { return }
      Unmanaged<Observing>.fromOpaque(context).takeUnretainedValue().continuation.yield()
    }, &created)
    // An app still launching can't be observed yet; its first window still comes with a window-server event.
    guard let observer = created else {
      continuation.onTermination = { _ in forwarding.cancel() }
      return stream
    }
    // Held by the observer's callbacks until they stop.
    let observing = Unmanaged.passRetained(Observing(observer: observer, continuation: continuation))
    let app = AXUIElementCreateApplication(processIdentifier)
    [
      kAXWindowCreatedNotification, kAXFocusedWindowChangedNotification, kAXMainWindowChangedNotification,
      kAXApplicationShownNotification, kAXApplicationActivatedNotification,
    ].forEach { AXObserverAddNotification(observer, app, $0 as CFString, observing.toOpaque()) }
    CFRunLoopAddSource(CFRunLoopGetMain(), AXObserverGetRunLoopSource(observer), .defaultMode)
    continuation.onTermination = { _ in
      forwarding.cancel()
      // The callbacks run on the main run loop, so they are stopped and let go there, after the last of them.
      DispatchQueue.main.async {
        CFRunLoopRemoveSource(CFRunLoopGetMain(), AXObserverGetRunLoopSource(observing.takeUnretainedValue().observer), .defaultMode)
        observing.release()
      }
    }
    return stream
  }
}

/// An app's observer and the wait it wakes. Its observer is only touched on the main run loop once it is running.
private final class Observing: @unchecked Sendable {
  let observer: AXObserver
  let continuation: AsyncStream<Void>.Continuation
  init(observer: AXObserver, continuation: AsyncStream<Void>.Continuation) {
    self.observer = observer
    self.continuation = continuation
  }
}
