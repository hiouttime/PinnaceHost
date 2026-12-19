import AppKit
import ApplicationServices
import CoreGraphics
import Foundation
import OSLog

private let log = Logger.host("FocusedText")

/// The text input keyboard focus is in, found through Accessibility, so the phone knows to bring up its keyboard and
/// where to keep clear of it. What is typed reaches the input as keys.
/// `element` is only read, through Accessibility calls, which work from any thread; the struct crosses back to the main actor.
public struct FocusedText: @unchecked Sendable {
  public struct Location {
    /// The input, in global points with a top-left origin.
    public var frame: CGRect
    /// The insertion point, likewise, when the input tells where it is.
    public var caret: CGRect?
  }

  public let element: AXUIElement

  /// The element keyboard focus is in now, in whichever app, or nil when no app shows any.
  @concurrent
  public static func focusedElement() async -> AXUIElement? {
    // The system-wide element can lose track of which app is focused and answer nothing, as it did for VS Code and
    // Claude with the Mac operated from a phone, while the frontmost app still tells its own focus.
    AXUIElementCreateSystemWide().element(kAXFocusedUIElementAttribute)
      ?? TargetApp.frontmost.flatMap {
        AXUIElementCreateApplication($0.processIdentifier).element(kAXFocusedUIElementAttribute)
      }
  }

  /// Where the pointer is, when it shows an I-beam where no app shows keyboard focus at all, as over WeChat, which draws
  /// its inputs itself: a tap there has just put the insertion point under the pointer, whose line stands for the input's
  /// frame. Where it goes as typing goes on is never told, so there is no caret.
  @MainActor
  public static func underPointer() -> Location? {
    let cursor = NSCursor.currentSystem
    let iBeam = cursor?.image.tiffRepresentation == iBeamPicture
    log.notice("No Accessibility focus; the pointer shows \(iBeam ? "an I-beam" : "no I-beam", privacy: .public)")
    guard iBeam, let cursor, let point = CGEvent(source: nil)?.location else { return nil }
    let height = cursor.image.size.height
    return Location(frame: CGRect(x: point.x, y: point.y - height / 2, width: 1, height: height), caret: nil)
  }

  /// The system's cursor comes back as a copy, so an I-beam is told from the others by its picture.
  @MainActor private static let iBeamPicture = NSCursor.iBeam.image.tiffRepresentation

  /// Nil when typing doesn't go into `element`, or when `element` belongs to this host process itself. Only text roles
  /// take typing: a container that reports a settable selection, as Electron's do, doesn't.
  public init?(_ element: AXUIElement) {
    let role = element.value(kAXRoleAttribute) as? String
    guard TargetApp.allows(pid: element.processIdentifier),
          [kAXTextAreaRole, kAXTextFieldRole, kAXComboBoxRole].contains(role)
    else { return nil }
    self.element = element
  }

  @concurrent
  public func locate() async -> Location? {
    guard let frame = element.frame else { return nil }
    let selection = element.range(kAXSelectedTextRangeAttribute) ?? CFRange(location: 0, length: 0)
    let count = element.value(kAXNumberOfCharactersAttribute) as? Int ?? 0
    let caret = element.caret(at: selection.location + selection.length, count: count) ?? element.caretAmongRuns()
    // Some fields, Safari's address field among them, report the insertion point somewhere outside themselves.
    return Location(frame: frame, caret: caret.flatMap { frame.contains(CGPoint(x: $0.midX, y: $0.midY)) ? $0 : nil })
  }

  /// Takes keyboard focus out of `element`. Few inputs let go when asked, Safari's address field among those that don't,
  /// so then focus goes to what fills the input's window instead, as a click there would: its page, or its main list.
  @concurrent
  public func leave() async {
    element.set(kAXFocusedAttribute, kCFBooleanFalse)
    guard element.value(kAXFocusedAttribute) as? Bool != false, let window = element.element(kAXWindowAttribute)
    else { return }
    // A page first: a web input lets go once its page has focus, and so does a browser's address field.
    let roles = ["AXWebArea", kAXTableRole, kAXOutlineRole, kAXListRole, kAXBrowserRole]
    let candidates = window.descendants(depth: 8).filter { $0.isSettable(kAXFocusedAttribute) == true }
    guard let target = roles.firstNonNil({ role in candidates.first { $0.value(kAXRoleAttribute) as? String == role } })
    else { return }
    target.set(kAXFocusedAttribute, kCFBooleanTrue)
  }
}

extension FocusedText: Equatable {
  /// The same element, as Accessibility identifies elements: an input that only gets focus again is still the same one.
  public static func == (lhs: FocusedText, rhs: FocusedText) -> Bool { CFEqual(lhs.element, rhs.element) }
}

extension AXUIElement {
  /// What is inside, `depth` levels down; a page's insides are left out, being large and never what is looked for.
  func descendants(depth: Int) -> [AXUIElement] {
    guard depth > 0, value(kAXRoleAttribute) as? String != "AXWebArea",
      let children = value(kAXChildrenAttribute) as? [AXUIElement]
    else { return [] }
    return children + children.flatMap { $0.descendants(depth: depth - 1) }
  }

  fileprivate func range(_ name: String) -> CFRange? {
    guard let raw = value(name), CFGetTypeID(raw) == AXValueGetTypeID() else { return nil }
    var range = CFRange()
    return AXValueGetValue(raw as! AXValue, .cfRange, &range) ? range : nil
  }

  /// The insertion point at `offset`, told by the characters beside it, the one after starting where it is, even a line's
  /// end, and the one before ending there: AppKit's text views, Notes' and Telegram's among them, put an empty range a
  /// line above.
  fileprivate func caret(at offset: Int, count: Int) -> CGRect? {
    if offset < count, let next = bounds(of: CFRange(location: offset, length: 1)) {
      return CGRect(x: next.minX, y: next.minY, width: 0, height: next.height)
    }
    if offset > 0, let previous = bounds(of: CFRange(location: offset - 1, length: 1)) {
      return CGRect(x: previous.maxX, y: previous.minY, width: 0, height: previous.height)
    }
    return bounds(of: CFRange(location: offset, length: 0))
  }

  /// The insertion point in the text runs inside, for inputs that measure none of their own characters, as Chromium's rich
  /// ones. The runs and the insertion point are placed by text-marker lengths, which count alike for both, where the
  /// selected range leaves out the paragraph breaks the value spells out. Between two paragraphs, it is the first's end.
  fileprivate func caretAmongRuns() -> CGRect? {
    guard let start = value("AXStartTextMarker"), let selection = markerRange(value("AXSelectedTextMarkerRange")),
      let offset = markerLength(from: start, to: AXTextMarkerRangeCopyEndMarker(selection))
    else { return nil }
    return textRuns.firstNonNil { run -> CGRect? in
      guard let range = self.markerRange(run.parameterized("AXTextMarkerRangeForUIElement", run)),
        let runStart = self.markerLength(from: start, to: AXTextMarkerRangeCopyStartMarker(range)),
        let count = self.parameterized("AXLengthForTextMarkerRange", range) as? Int,
        runStart <= offset, offset <= runStart + count
      else { return nil }
      return run.caret(at: offset - runStart, count: count)
    }
  }

  /// The static texts inside, in reading order.
  private var textRuns: [AXUIElement] {
    (value(kAXChildrenAttribute) as? [AXUIElement] ?? []).flatMap {
      $0.value(kAXRoleAttribute) as? String == kAXStaticTextRole ? [$0] : $0.textRuns
    }
  }

  private func markerLength(from start: CFTypeRef, to end: CFTypeRef) -> Int? {
    parameterized("AXTextMarkerRangeForUnorderedTextMarkers", [start, end] as CFArray)
      .flatMap { parameterized("AXLengthForTextMarkerRange", $0) as? Int }
  }

  private func markerRange(_ raw: CFTypeRef?) -> AXTextMarkerRange? {
    guard let raw, CFGetTypeID(raw) == AXTextMarkerRangeGetTypeID() else { return nil }
    return (raw as! AXTextMarkerRange)
  }

  fileprivate func bounds(of range: CFRange) -> CGRect? {
    var range = range
    guard let parameter = AXValueCreate(.cfRange, &range),
      let raw = parameterized(kAXBoundsForRangeParameterizedAttribute, parameter), CFGetTypeID(raw) == AXValueGetTypeID()
    else { return nil }
    var rect = CGRect.zero
    guard AXValueGetValue(raw as! AXValue, .cgRect, &rect), rect.height > 0 else { return nil }
    return rect
  }

  private func parameterized(_ name: String, _ parameter: CFTypeRef) -> CFTypeRef? {
    var raw: CFTypeRef?
    guard AXUIElementCopyParameterizedAttributeValue(self, name as CFString, parameter, &raw) == .success else { return nil }
    return raw
  }
}
