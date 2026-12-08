import CoreGraphics
import Foundation
import Synchronization

/// Something the window server tells about a window or the Spaces.
public enum WindowServerEvent: Sendable, Equatable {
  /// A watched window came on screen (815) or left it (816). Entering or leaving full screen takes a window off screen
  /// as its animation starts, and brings it back in its new Space once the animation is over.
  case orderedIn(CGWindowID)
  case orderedOut(CGWindowID)
  /// A watched window moved (806) or changed size (807).
  case moved(CGWindowID)
  case resized(CGWindowID)
  /// A watched window closed, also when its app quit (804).
  case closed(CGWindowID)
  /// Any window was put on a Space (1325), as an app's new window is when it first shows. Accessibility already lists
  /// the window by then.
  case addedToSpace(CGWindowID)
  /// A display's current Space changed (1401).
  case spaceChanged
}

/// The window server's own notifications, so changes to windows are waited for rather than polled.
///
/// SkyLight sends them to any client that registers: private, but what window managers such as yabai have built on for
/// years. Their numbers aren't public; they were matched to SkyLight's names for them, such as `kCGSWindowIsOrderedIn`,
/// by recording a full-screen round trip and app launches. The callbacks arrive on the main run loop.
public enum WindowServer {
  /// The window server's events from now on, ending after `seconds` when given. Events about one window come only for
  /// `windows`, because the window server sends those only for windows a client asked about.
  public static func events(
    watching windows: Set<CGWindowID> = [], for seconds: Double? = nil
  ) -> AsyncStream<WindowServerEvent> {
    let (stream, continuation) = AsyncStream.makeStream(of: WindowServerEvent.self)
    let id = subscribers.withLock {
      $0.next += 1
      $0.all[$0.next] = Subscriber(windows: windows, continuation: continuation)
      $0.requestWindows()
      return $0.next
    }
    let deadline = seconds.map { seconds in
      Task {
        try? await Task.sleep(for: .seconds(seconds))
        continuation.finish()
      }
    }
    continuation.onTermination = { _ in
      deadline?.cancel()
      subscribers.withLock {
        $0.all[id] = nil
        $0.requestWindows()
      }
    }
    return stream
  }

  /// Every window's ID, on every Space.
  public static func windowIDs() -> Set<CGWindowID> {
    Set(allWindows().compactMap { $0[kCGWindowNumber as String] as? CGWindowID })
  }

  /// Every window's frame, on every Space, like `frame(of:)`.
  public static func frames() -> [CGWindowID: CGRect] {
    Dictionary(
      allWindows().compactMap { info in
        guard let id = info[kCGWindowNumber as String] as? CGWindowID, let frame = frame(in: info) else { return nil }
        return (id, frame)
      },
      uniquingKeysWith: { first, _ in first }
    )
  }

  /// Window `id`'s frame in global coordinates, top-left origin, as `CGDisplayBounds` gives a display's.
  public static func frame(of id: CGWindowID) -> CGRect? {
    info(of: id).flatMap(frame(in:))
  }

  /// Whether window `id` is currently ordered on screen.
  public static func isOnScreen(_ id: CGWindowID) -> Bool {
    info(of: id)?[kCGWindowIsOnscreen as String] as? Bool == true
  }

  /// The process that owns window `id`; nil when the window server doesn't list it.
  public static func ownerPID(of id: CGWindowID) -> pid_t? {
    info(of: id)?[kCGWindowOwnerPID as String] as? pid_t
  }

  /// What the window server knows of window `id`, on any Space; nil when it doesn't list it.
  static func info(of id: CGWindowID) -> [String: Any]? {
    (CGWindowListCopyWindowInfo(.optionIncludingWindow, id) as? [[String: Any]])?.first
  }

  /// A window's frame from its window server info.
  static func frame(in info: [String: Any]) -> CGRect? {
    (info[kCGWindowBounds as String] as? NSDictionary).flatMap { CGRect(dictionaryRepresentation: $0 as CFDictionary) }
  }

  private static func allWindows() -> [[String: Any]] {
    CGWindowListCopyWindowInfo(.optionAll, kCGNullWindowID) as? [[String: Any]] ?? []
  }

  /// The smallest size, in points and title bar included, that the window's app lets it take, as AppKit's `minSize`
  /// sets it; nil when the window is gone or its app set none. Any app's window can be asked, without Accessibility
  /// and without waiting on the app, which may be busy: the window server keeps the constraints itself.
  public static func minimumSize(of window: CGWindowID) -> CGSize? {
    guard let query = windowQuery,
      let result = query.windows(CGSMainConnectionID(), [NSNumber(value: window)] as CFArray, 0)?.takeRetainedValue(),
      let iterator = query.copyWindows(result)?.takeRetainedValue(),
      query.advance(iterator)
    else { return nil }
    var minimum = CGSize.zero
    var maximum = CGSize.zero
    var current = CGSize.zero
    query.constraints(iterator, &minimum, &maximum, &current)
    return minimum.width > 0 || minimum.height > 0 ? minimum : nil
  }

  /// Of windows that aren't on screen, those a person can bring back: minimized, or on a Space no display shows now.
  /// The rest their app ordered out itself, and nothing but the app shows again: a closed window kept for reuse, which
  /// is on no Space, or WeChat's sign-in window, left on the current Space once signed in. Such windows keep their
  /// app's title, and come up blank. All of `windows` without SkyLight's calls.
  public static func restorable(_ windows: [CGWindowID]) -> Set<CGWindowID> {
    guard let spaces = spaceQuery, let query = windowQuery,
      let result = query.windows(CGSMainConnectionID(), windows.map { NSNumber(value: $0) } as CFArray, 0)?
        .takeRetainedValue(),
      let iterator = query.copyWindows(result)?.takeRetainedValue()
    else { return Set(windows) }
    var minimized = Set<CGWindowID>()
    // A tag of SkyLight's, seen on minimized windows only, as on those of apps that tell Accessibility nothing.
    while query.advance(iterator) {
      if query.tags(iterator) & 1 << 60 != 0 { minimized.insert(query.windowID(iterator)) }
    }
    let showing = Set(
      (spaces.displays(CGSMainConnectionID())?.takeRetainedValue() as? [[String: Any]] ?? [])
        .compactMap { ($0["Current Space"] as? [String: Any])?["id64"] as? UInt64 }
    )
    return Set(windows.filter { id in
      minimized.contains(id)
        || (spaces.of(CGSMainConnectionID(), 7, [NSNumber(value: id)] as CFArray)?.takeRetainedValue() as? [UInt64] ?? [])
          .contains { !showing.contains($0) }
    })
  }
}

/// SkyLight's Spaces: which ones each display shows, and which ones a window is on.
private struct SpaceQuery: Sendable {
  let displays: @convention(c) (UInt32) -> Unmanaged<CFArray>?
  let of: @convention(c) (UInt32, Int32, CFArray) -> Unmanaged<CFArray>?
}

private let spaceQuery: SpaceQuery? = {
  let skyLight = dlopen("/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight", RTLD_NOW)
  guard let displays = dlsym(skyLight, "SLSCopyManagedDisplaySpaces"), let of = dlsym(skyLight, "SLSCopySpacesForWindows")
  else { return nil }
  return SpaceQuery(
    displays: unsafeBitCast(displays, to: (@convention(c) (UInt32) -> Unmanaged<CFArray>?).self),
    of: unsafeBitCast(of, to: (@convention(c) (UInt32, Int32, CFArray) -> Unmanaged<CFArray>?).self)
  )
}()

/// SkyLight's window query, through which the window server reports what it knows of other apps' windows. The getter
/// for a window's constraints on its own, `SLSPackagesGetWindowConstraints`, answers only for the caller's windows.
private struct WindowQuery: Sendable {
  let windows: @convention(c) (UInt32, CFArray, UInt32) -> Unmanaged<CFTypeRef>?
  let copyWindows: @convention(c) (CFTypeRef) -> Unmanaged<CFTypeRef>?
  let advance: @convention(c) (CFTypeRef) -> Bool
  let constraints: @convention(c) (
    CFTypeRef, UnsafeMutablePointer<CGSize>, UnsafeMutablePointer<CGSize>, UnsafeMutablePointer<CGSize>
  ) -> Void
  let windowID: @convention(c) (CFTypeRef) -> UInt32
  let tags: @convention(c) (CFTypeRef) -> UInt64
}

private let windowQuery: WindowQuery? = {
  let skyLight = dlopen("/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight", RTLD_NOW)
  guard let windows = dlsym(skyLight, "SLSWindowQueryWindows"),
    let copyWindows = dlsym(skyLight, "SLSWindowQueryResultCopyWindows"),
    let advance = dlsym(skyLight, "SLSWindowIteratorAdvance"),
    let constraints = dlsym(skyLight, "SLSWindowIteratorGetConstraints"),
    let windowID = dlsym(skyLight, "SLSWindowIteratorGetWindowID"),
    let tags = dlsym(skyLight, "SLSWindowIteratorGetTags")
  else { return nil }
  return WindowQuery(
    windows: unsafeBitCast(windows, to: (@convention(c) (UInt32, CFArray, UInt32) -> Unmanaged<CFTypeRef>?).self),
    copyWindows: unsafeBitCast(copyWindows, to: (@convention(c) (CFTypeRef) -> Unmanaged<CFTypeRef>?).self),
    advance: unsafeBitCast(advance, to: (@convention(c) (CFTypeRef) -> Bool).self),
    constraints: unsafeBitCast(
      constraints,
      to: (@convention(c) (
        CFTypeRef, UnsafeMutablePointer<CGSize>, UnsafeMutablePointer<CGSize>, UnsafeMutablePointer<CGSize>
      ) -> Void).self
    ),
    windowID: unsafeBitCast(windowID, to: (@convention(c) (CFTypeRef) -> UInt32).self),
    tags: unsafeBitCast(tags, to: (@convention(c) (CFTypeRef) -> UInt64).self)
  )
}()

private struct Subscriber {
  let windows: Set<CGWindowID>
  let continuation: AsyncStream<WindowServerEvent>.Continuation
}

private struct Subscribers {
  var next = 0
  var all: [Int: Subscriber] = [:]
  private var requested: Set<CGWindowID> = []
  private let connection = CGSMainConnectionID()
  private let request: (@convention(c) (UInt32, UnsafePointer<CGWindowID>?, Int32) -> Int32)?

  /// Registers for the events once, on first use. Without SkyLight's calls no event comes, and every wait runs to its
  /// end. The process-wide registration is the one that reports a window returning to the screen after full screen; the
  /// connection-scoped one, tried first, missed it. Registering both would deliver each event twice.
  init() {
    let skyLight = dlopen("/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight", RTLD_NOW)
    request = dlsym(skyLight, "SLSRequestNotificationsForWindows").map {
      unsafeBitCast($0, to: (@convention(c) (UInt32, UnsafePointer<CGWindowID>?, Int32) -> Int32).self)
    }
    guard let register = dlsym(skyLight, "SLSRegisterNotifyProc").map({
      unsafeBitCast(
        $0,
        to: (@convention(c) (
          @convention(c) (UInt32, UnsafeMutableRawPointer?, Int, UnsafeMutableRawPointer?) -> Void,
          UInt32, UnsafeMutableRawPointer?
        ) -> Int32).self
      )
    })
    else { return }
    for type in [804, 806, 807, 815, 816, 1325, 1401] as [UInt32] {
      _ = register({ type, data, length, _ in
        // Window events carry the window's ID; adding to a Space carries the Space's 64-bit ID before it.
        let window = { (offset: Int) in
          length >= offset + 4 ? data?.loadUnaligned(fromByteOffset: offset, as: CGWindowID.self) : nil
        }
        let event: WindowServerEvent? = switch type {
        case 804: window(0).map(WindowServerEvent.closed)
        case 806: window(0).map(WindowServerEvent.moved)
        case 807: window(0).map(WindowServerEvent.resized)
        case 815: window(0).map(WindowServerEvent.orderedIn)
        case 816: window(0).map(WindowServerEvent.orderedOut)
        case 1325: window(8).map(WindowServerEvent.addedToSpace)
        case 1401: .spaceChanged
        default: nil
        }
        guard let event else { return }
        let about: CGWindowID? = switch event {
        case .orderedIn(let id), .orderedOut(let id), .moved(let id), .resized(let id), .closed(let id): id
        case .addedToSpace, .spaceChanged: nil
        }
        subscribers.withLock { $0.all.values.filter { about.map($0.windows.contains) ?? true }.map(\.continuation) }
          .forEach { $0.yield(event) }
      }, type, nil)
    }
  }

  /// Asks for the events of every window a subscriber watches. Each request replaces the one before.
  mutating func requestWindows() {
    let windows = all.values.reduce(into: Set<CGWindowID>()) { $0.formUnion($1.windows) }
    guard windows != requested, let request else { return }
    requested = windows
    let ids = Array(windows)
    _ = request(connection, ids, Int32(ids.count))
  }
}

private let subscribers = Mutex(Subscribers())
