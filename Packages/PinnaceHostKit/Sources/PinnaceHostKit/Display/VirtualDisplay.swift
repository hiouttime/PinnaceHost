import AppKit
import CGVirtualDisplay
// Its key constants are C globals Swift takes for mutable state; ColorSync never changes them.
@preconcurrency import ColorSync
import CoreGraphics
import Foundation
import OSLog
import PinnaceProtocol

private let log = Logger.host("VirtualDisplay")

/// A virtual stage display made with CoreGraphics' private virtual display API.
///
/// The underlying `CGVirtualDisplay` holds a square HiDPI canvas that only grows when needed, while `area` exposes the
/// active window sub-rectangle on it: turning the phone, toggling content density, or fitting larger windows updates
/// `area` immediately without reconfiguring `WindowServer`. A desktop (`DisplayRequest.mode` full screen or extended)
/// is instead the whole display, at the viewport's size exactly.
@MainActor
public final class VirtualDisplay {
  private static let vendorID: UInt32 = 0x5049
  private static let productID: UInt32 = 0x4E41
  private static let serialKey = "VirtualDisplaySerial"
  private static let maxPixels = 4096
  /// macOS `CoreDisplay` synthesizes `@2x` HiDPI modes only once a virtual display's pixel side reaches 1600 px (800 pt);
  /// `area` on top of the canvas has no lower bound.
  private static let minHiDPISide = 800
  /// The mode's transfer function that makes the display HDR, with five times SDR white's headroom; 0 is SDR.
  private static let perceptualQuantizer: UInt32 = 1

  private let display: CGVirtualDisplay
  private let serial: UInt32
  /// The usable stage viewport in points requested by the operating client.
  public private(set) var viewport: DisplaySize
  /// The client's screen pixels per point of `viewport`, as it shows it.
  private var clientScale: Double
  /// The active usable stage area in points (`viewport` scaled up by `pointScale` when a window needs more room, or
  /// fitted uniformly within the display's actual bounds if every serial carries a smaller saved `WindowServer` mode).
  public private(set) var areaSize: DisplaySize
  /// HDR only when the phone shows it: apps draw differently on an HDR display, and pay for it, even when the stream
  /// would show none of it.
  public let highDynamicRange: Bool
  /// Points at the bottom of the display that no window and no pointer uses and the stream leaves out, so the pointer
  /// never reaches the bottom edge to wake the Dock.
  public nonisolated static let dockStrip = 32
  /// The menu bar's height in points when macOS puts one on the display, 0 when it doesn't.
  private var menuBarHeight = 0
  public private(set) var mode: DisplayMode
  /// The whole display is the stage, at `viewport`'s size: the stream shows the menu bar too, the pointer reaches the
  /// Dock, and windows keep their own size.
  public var desktop: Bool { mode != .windowed }

  public var id: CGDirectDisplayID { display.displayID }

  /// Whether macOS gives the display its HiDPI mode: not on virtual machines that ignore `hiDPI = 1`.
  private var hiDPI = true
  /// Two with HiDPI, but one where the client shows the display at under 1.25 of its pixels a point, as an iPad set to
  /// More Space does showing more content: at 2x, `WindowServer` would draw several times the pixels the client shows,
  /// for the capture to scale them away.
  private var pixelsPerPoint: Int {
    hiDPI && clientScale >= 1.25 ? 2 : 1
  }
  /// Usable square side of the underlying `CGVirtualDisplay` canvas in points, or `.max` once `WindowServer` refuses
  /// mode changes on this display.
  private var canvasSide = 0
  /// Scale factor applied to `viewport` while making room for a window larger than `viewport`.
  public private(set) var pointScale = 1.0

  public init?(_ request: DisplayRequest, highDynamicRange: Bool) async {
    let viewport = request.size
    let savedPhysical = Self.physicalModes()
    let descriptor = CGVirtualDisplayDescriptor()
    descriptor.queue = .main
    descriptor.name = "Pinnace"
    descriptor.maxPixelsWide = UInt32(Self.maxPixels)
    descriptor.maxPixelsHigh = UInt32(Self.maxPixels)
    descriptor.sizeInMillimeters = CGSize(width: 200, height: 200)
    descriptor.vendorID = Self.vendorID
    descriptor.productID = Self.productID
    descriptor.redPrimary = CGPoint(x: 0.680, y: 0.320)
    descriptor.greenPrimary = CGPoint(x: 0.265, y: 0.690)
    descriptor.bluePrimary = CGPoint(x: 0.150, y: 0.060)
    descriptor.whitePoint = CGPoint(x: 0.3127, y: 0.3290)
    descriptor.terminationHandler = { _, _ in }

    // A new `CGVirtualDisplay` starts on its 1x mode on first apply and switches to `@2x` on a subsequent mode change.
    let initialSide = min(Self.maxPixels / 2 - Self.dockStrip, max(Self.minHiDPISide, viewport.width, viewport.height))
    let probeWidth = max(1, initialSide - 1)
    let probeHeight = initialSide + Self.dockStrip
    // ColorSync registers a device permanently per serial and re-reads its whole registry after display changes, so at
    // most 4 serials are ever shared. `WindowServer` also persists external mode overrides per serial; rotating past a
    // serial whose probe fails to settle avoids a pinned resolution while keeping the pool bounded to 1...4.
    let order = Self.serialOrder(startingAt: UInt32(UserDefaults.standard.integer(forKey: Self.serialKey)))
    var picked: (display: CGVirtualDisplay, serial: UInt32, settled: Bool)?
    for candidateSerial in order {
      descriptor.serialNum = candidateSerial
      guard let candidate = CGVirtualDisplay(descriptor: descriptor) else { continue }
      if await Self.applyMode(
        on: candidate, width: probeWidth, height: probeHeight, pixelsPerPoint: 2, highDynamicRange: highDynamicRange
      ) {
        UserDefaults.standard.set(Int(candidateSerial), forKey: Self.serialKey)
        picked = (candidate, candidateSerial, true)
        break
      }
      log.notice("Display \(candidate.displayID) on serial \(candidateSerial) kept a saved WindowServer mode")
      // The latest display made stands in when none settles, even if a later serial can't make one.
      picked = (candidate, candidateSerial, false)
    }
    guard let picked else { return nil }
    if !picked.settled { UserDefaults.standard.set(Int(picked.serial % 4 + 1), forKey: Self.serialKey) }
    log.notice("Display \(picked.display.displayID) made with serial \(picked.serial)")
    self.display = picked.display
    self.serial = picked.serial
    self.viewport = viewport
    self.clientScale = request.scale
    self.mode = request.mode
    self.areaSize = DisplaySize(width: max(2, viewport.width), height: max(2, viewport.height))
    self.highDynamicRange = highDynamicRange
    if !picked.settled { self.canvasSide = .max }
    // The context only tells this instance's registration from another's, so `deinit` removes exactly this one.
    CGDisplayRegisterReconfigurationCallback(Self.arrangementChanged, Unmanaged.passUnretained(self).toOpaque())

    Self.unmirrorPinnaceDisplays()
    menuBarHeight = measureMenuBar()
    if let mode = CGDisplayCopyDisplayMode(id),
       !picked.settled || mode.width != probeWidth * 2, mode.pixelWidth == mode.width {
      log.notice("Display \(self.id) has no HiDPI mode; using 1x mode")
      hiDPI = false
    }
    await updateArea(scale: 1, restoringPhysical: savedPhysical)
    if picked.settled, pixelsPerPoint == 2, let mode = CGDisplayCopyDisplayMode(id), mode.pixelWidth == mode.width {
      log.notice("Display \(self.id) has no HiDPI mode; using 1x mode")
      hiDPI = false
      canvasSide = 0
      await updateArea(scale: 1, restoringPhysical: savedPhysical)
    }
  }

  deinit {
    CGDisplayRemoveReconfigurationCallback(Self.arrangementChanged, Unmanaged.passUnretained(self).toOpaque())
  }

  /// Serials `1...4` in ring order starting at `start` (or `1` when `start` is unset or out of range).
  nonisolated static func serialOrder(startingAt start: UInt32) -> [UInt32] {
    let base = (1...4).contains(start) ? start - 1 : 0
    return (0..<4).map { (base + UInt32($0)) % 4 + 1 }
  }

  /// `size` scaled down uniformly, never up, to fit inside `bounds`, preserving aspect ratio.
  nonisolated static func fit(_ size: DisplaySize, within bounds: DisplaySize) -> DisplaySize {
    let w = max(2, size.width), h = max(2, size.height)
    let bw = max(2, bounds.width), bh = max(2, bounds.height)
    guard w > bw || h > bh else { return DisplaySize(width: w, height: h) }
    if bw * h <= bh * w {
      return DisplaySize(width: bw, height: max(2, min(bh, (h * bw + w / 2) / w)))
    } else {
      return DisplaySize(width: max(2, min(bw, (w * bh + h / 2) / h)), height: bh)
    }
  }

  /// How many displays ColorSync keeps registered that aren't connected.
  public nonisolated static func disconnectedColorSyncDisplays() -> Int {
    final class Found { var ids: Set<String> = [] }
    let found = Found()
    ColorSyncIterateDeviceProfiles({ info, context in
      let entry = info! as NSDictionary
      guard (entry[kColorSyncDeviceClass.takeUnretainedValue()] as? String)
        == (kColorSyncDisplayDeviceClass.takeUnretainedValue() as String),
        let id = entry[kColorSyncDeviceID.takeUnretainedValue()]
      else { return true }
      Unmanaged<Found>.fromOpaque(context!).takeUnretainedValue().ids.insert(CFUUIDCreateString(nil, (id as! CFUUID)) as String)
      return true
    }, Unmanaged.passUnretained(found).toOpaque())
    var online = [CGDirectDisplayID](repeating: 0, count: 32)
    var count: UInt32 = 0
    CGGetOnlineDisplayList(32, &online, &count)
    let connected = online.prefix(Int(count)).compactMap { CGDisplayCreateUUIDFromDisplayID($0)?.takeRetainedValue() }
      .map { CFUUIDCreateString(nil, $0) as String }
    return found.ids.subtracting(connected).count
  }

  /// Runs once a display change is reported, not inside its callback, where CoreGraphics is still reporting it.
  private nonisolated static let arrangementChanged: CGDisplayReconfigurationCallBack = { _, flags, _ in
    guard !flags.contains(.beginConfigurationFlag) else { return }
    Task { @MainActor in VirtualDisplay.unmirrorPinnaceDisplays() }
  }

  /// Takes Pinnace's displays out of any mirror set, in either direction, writing that into the `DisplaySet` so it holds
  /// next time. Returns whether any mirrored display was found.
  ///
  /// `WindowServer` remembers an arrangement per set of displays. A MacBook with its lid closed can bring the stage up
  /// mirrored onto its external one: that display then shows the stage, and AppKit lists only one screen for the set, the
  /// stage, so the privacy screen has nothing to cover.
  @discardableResult
  private static func unmirrorPinnaceDisplays() -> Bool {
    var online = [CGDirectDisplayID](repeating: 0, count: 16)
    var count: UInt32 = 0
    CGGetOnlineDisplayList(16, &online, &count)
    let mirrored = online.prefix(Int(count)).filter { display in
      let target = CGDisplayMirrorsDisplay(display)
      guard target != kCGNullDirectDisplay else { return false }
      return CGDisplayVendorNumber(display) == vendorID || CGDisplayVendorNumber(target) == vendorID
    }
    guard !mirrored.isEmpty else { return false }
    var config: CGDisplayConfigRef?
    guard CGBeginDisplayConfiguration(&config) == .success, let config else { return false }
    mirrored.forEach { display in
      log.notice("Display \(display) was mirrored with a Pinnace display; unmirroring")
      CGConfigureDisplayMirrorOfDisplay(config, display, kCGNullDirectDisplay)
    }
    CGCompleteDisplayConfiguration(config, .permanently)
    return true
  }

  /// The part of the display the stream shows and the pointer moves in, from the display's top-left corner: below the
  /// menu bar, or all of it on a desktop.
  public var shownArea: CGRect {
    CGRect(x: 0, y: desktop ? 0 : menuBarHeight, width: areaSize.width, height: areaSize.height)
  }

  /// `shownArea` in global coordinates, top-left origin, as `CGDisplayBounds` gives them.
  public var area: CGRect {
    let bounds = CGDisplayBounds(id)
    return shownArea.offsetBy(dx: bounds.minX, dy: bounds.minY)
  }

  /// Where windows go, in global coordinates: `area`, below the menu bar on a desktop.
  public var windowArea: CGRect {
    let area = area
    let top = desktop ? CGFloat(menuBarHeight) : 0
    return CGRect(x: area.minX, y: area.minY + top, width: area.width, height: area.height - top)
  }

  /// Updates the stage's usable viewport in points, growing the underlying canvas only when `viewport` exceeds it, or
  /// making the display exactly `viewport` as a desktop.
  public func resize(to request: DisplayRequest) async {
    let scale = pixelsPerPoint
    viewport = request.size
    clientScale = request.scale
    mode = request.mode
    // A canvas at the other scale is made again, though it is large enough.
    if pixelsPerPoint != scale, canvasSide != .max { canvasSide = 0 }
    pointScale = 1
    await updateArea(scale: 1)
  }

  /// Scales `area` proportionally to fit `size` in points (or back to `viewport` when `size` fits), growing the
  /// underlying canvas only if needed. Returns whether `area` changed.
  @discardableResult
  public func fit(_ size: CGSize) async -> Bool {
    // A desktop's windows keep their size within it, as on the Mac's own displays.
    guard !desktop else { return false }
    let width = Double(max(viewport.width, 2))
    let height = Double(max(viewport.height, 2))
    let maxSide = Double(Self.maxPixels / pixelsPerPoint - chrome)
    let limit = max(1, min(maxSide / width, maxSide / height))
    let scale = min(max(size.width / width, size.height / height, 1), limit)
    let previous = areaSize
    pointScale = scale
    await updateArea(scale: scale)
    return areaSize != previous
  }

  private func clampedArea(width: Int, height: Int, chrome: Int) -> DisplaySize {
    let maxSide = Double(max(2, Self.maxPixels / pixelsPerPoint - chrome))
    let rawW = Double(max(width, 2))
    let rawH = Double(max(height, 2))
    let scale = min(1, maxSide / max(rawW, rawH))
    let align = { [pixelsPerPoint] (value: Double) -> Int in
      let rounded = max(2, Int(value.rounded()))
      return pixelsPerPoint == 1 ? ((rounded + 1) & ~1) : rounded
    }
    return DisplaySize(width: align(rawW * scale), height: align(rawH * scale))
  }

  /// Points of the display's height the area leaves out: the menu bar and `dockStrip`, none on a desktop.
  private var chrome: Int { desktop ? 0 : menuBarHeight + Self.dockStrip }

  private var usableBounds: DisplaySize {
    let size = CGDisplayBounds(id).size
    return DisplaySize(
      width: max(2, Int(size.width.rounded(.down))),
      height: max(2, Int((size.height - CGFloat(chrome)).rounded(.down)))
    )
  }

  private func updateArea(scale: Double, restoringPhysical saved: [CGDirectDisplayID: CGDisplayMode]? = nil) async {
    let chrome = chrome
    let next = clampedArea(
      width: Int((Double(max(viewport.width, 2)) * scale).rounded(.up)),
      height: Int((Double(max(viewport.height, 2)) * scale).rounded(.up)),
      chrome: chrome
    )
    let maxSide = max(2, Self.maxPixels / pixelsPerPoint - chrome)
    let neededSide = min(maxSide, max(Self.minHiDPISide, next.width, next.height))
    // A desktop's mode is its size exactly. It lets go of the canvas, so the next stage of windows applies one again.
    let mode = desktop ? next : DisplaySize(width: neededSide, height: neededSide + chrome)
    if desktop ? canvasSide != .max : neededSide > canvasSide {
      let baseline = saved ?? Self.physicalModes(excluding: id)
      canvasSide = desktop ? 0 : neededSide
      let settled = await Self.applyMode(
        on: display, width: mode.width, height: mode.height,
        pixelsPerPoint: pixelsPerPoint, highDynamicRange: highDynamicRange
      )
      if !settled {
        canvasSide = .max
        UserDefaults.standard.set(Int(serial % 4 + 1), forKey: Self.serialKey)
      }
      Self.restorePhysicalModes(baseline)
    } else if let saved {
      Self.restorePhysicalModes(saved)
    }
    let usable = usableBounds
    var fitted = Self.fit(next, within: usable)
    if fitted != next, pixelsPerPoint == 1 {
      fitted = DisplaySize(width: max(2, fitted.width & ~1), height: max(2, fitted.height & ~1))
    }
    areaSize = fitted
    if fitted != next {
      log.error("Display \(self.id) offers \(usable.width)x\(usable.height) pt; fitted \(next.width)x\(next.height) to \(fitted.width)x\(fitted.height)")
    }
    keepPointerInsideArea()
  }

  private static func applyMode(
    on display: CGVirtualDisplay, width: Int, height: Int, pixelsPerPoint: Int, highDynamicRange: Bool
  ) async -> Bool {
    let id = display.displayID
    if isSettled(id, width: width, height: height, pixelsPerPoint: pixelsPerPoint, allowFallback1x: false) {
      return true
    }
    let settings = CGVirtualDisplaySettings()
    settings.hiDPI = pixelsPerPoint == 2 ? 1 : 0
    settings.modes = [
      CGVirtualDisplayMode(
        width: UInt(width), height: UInt(height), refreshRate: 60,
        transferFunction: highDynamicRange ? perceptualQuantizer : 0
      )
    ]
    display.apply(settings)
    var unmirrored = false
    var rejected = false
    for attempt in 0..<80 where !isSettled(id, width: width, height: height, pixelsPerPoint: pixelsPerPoint, allowFallback1x: true) {
      if attempt == 4, unmirrorPinnaceDisplays() {
        unmirrored = true
        display.apply(settings)
      }
      let activateAt = unmirrored ? 16 : 8
      if attempt == activateAt, !activateRegisteredMode(on: id, width: width, height: height, pixelsPerPoint: pixelsPerPoint) {
        rejected = true
      }
      // Once `CGConfigureDisplayWithDisplayMode` explicitly refuses the mode (error 1014 when `WindowServer`'s
      // persistent store pins another resolution), waiting the remaining 1.75 s cannot succeed.
      if rejected, attempt >= activateAt + 2 { break }
      try? await Task.sleep(for: .milliseconds(25))
    }
    return isSettled(id, width: width, height: height, pixelsPerPoint: pixelsPerPoint, allowFallback1x: true)
  }

  /// Switches to the mode `apply` registered when WindowServer on Intel Macs leaves the virtual display at `1x1`.
  /// Returns `false` when CoreGraphics explicitly refuses the mode change.
  private static func activateRegisteredMode(
    on id: CGDirectDisplayID, width: Int, height: Int, pixelsPerPoint: Int
  ) -> Bool {
    let options = [kCGDisplayShowDuplicateLowResolutionModes: kCFBooleanTrue] as CFDictionary
    guard let modes = CGDisplayCopyAllDisplayModes(id, options) as? [CGDisplayMode] else { return true }
    let candidate = modes.first {
      $0.width == width && $0.height == height
        && $0.pixelWidth == width * pixelsPerPoint && $0.pixelHeight == height * pixelsPerPoint
    } ?? modes.first { $0.width == width && $0.height == height }
    guard let candidate, CGDisplayCopyDisplayMode(id)?.ioDisplayModeID != candidate.ioDisplayModeID else { return true }
    var config: CGDisplayConfigRef?
    guard CGBeginDisplayConfiguration(&config) == .success, let config else { return true }
    CGConfigureDisplayWithDisplayMode(config, id, candidate, nil)
    let result = CGCompleteDisplayConfiguration(config, .forSession)
    log.notice("Activated virtual display mode \(candidate.width)x\(candidate.height)pt (\(candidate.pixelWidth)x\(candidate.pixelHeight)px): \(result.rawValue)")
    return result == .success
  }

  /// Pulls a pointer located anywhere on this display into `area` so shrinking `area` never leaves the pointer outside
  /// it or on the bottom edge where it would wake the Dock.
  private func keepPointerInsideArea() {
    let bounds = CGDisplayBounds(id)
    let safe = area
    guard let cursor = CGEvent(source: nil)?.location,
          bounds.contains(cursor), safe.width > 0, safe.height > 0, !safe.contains(cursor)
    else { return }
    CGWarpMouseCursorPosition(CGPoint(
      x: min(max(cursor.x, safe.minX), safe.maxX - 1),
      y: min(max(cursor.y, safe.minY), safe.maxY - 1)
    ))
  }

  private static func isSettled(
    _ id: CGDirectDisplayID, width: Int, height: Int, pixelsPerPoint: Int, allowFallback1x: Bool
  ) -> Bool {
    let pixelWidth = width * pixelsPerPoint
    let pixelHeight = height * pixelsPerPoint
    guard let mode = CGDisplayCopyDisplayMode(id) else { return false }
    let matchesTarget = mode.width == width && mode.height == height
      && mode.pixelWidth == pixelWidth && mode.pixelHeight == pixelHeight
    let matchesFallback1x = allowFallback1x && pixelsPerPoint == 2
      && mode.pixelWidth == mode.width && mode.pixelHeight == mode.height
      && (mode.width == width && mode.height == height || mode.width == pixelWidth && mode.height == pixelHeight)
    guard matchesTarget || matchesFallback1x else { return false }
    let bounds = CGDisplayBounds(id)
    guard Int(bounds.width.rounded()) == mode.width,
          Int(bounds.height.rounded()) == mode.height,
          let screen = NSScreen.screens.first(where: { $0.displayID == id })
    else { return false }
    return Int(screen.frame.width.rounded()) == mode.width
      && Int(screen.frame.height.rounded()) == mode.height
  }

  private func measureMenuBar() -> Int {
    guard let screen = NSScreen.screens.first(where: { $0.displayID == id }) else {
      log.error("Display \(self.id) not in AppKit's screens; taken to have no menu bar")
      return 0
    }
    let height = Int((screen.frame.maxY - screen.visibleFrame.maxY).rounded())
    log.notice("Menu bar on display \(self.id): \(height) points")
    return height
  }

  /// Active display modes of all online non-Pinnace displays, saved before `WindowServer` activates a multi-display
  /// `DisplaySet` that may hold a stale resolution for a physical monitor.
  private static func physicalModes(excluding virtualID: CGDirectDisplayID = 0) -> [CGDirectDisplayID: CGDisplayMode] {
    var online = [CGDirectDisplayID](repeating: 0, count: 16)
    var count: UInt32 = 0
    CGGetOnlineDisplayList(16, &online, &count)
    return Dictionary(
      uniqueKeysWithValues: online.prefix(Int(count)).compactMap { id in
        guard id != virtualID, CGDisplayVendorNumber(id) != vendorID, let mode = CGDisplayCopyDisplayMode(id) else {
          return nil
        }
        return (id, mode)
      }
    )
  }

  /// Restores any physical display whose mode `WindowServer` switched when activating the virtual display's `DisplaySet`,
  /// writing the current mode permanently into that `DisplaySet` so future connections don't switch it again.
  private static func restorePhysicalModes(_ saved: [CGDirectDisplayID: CGDisplayMode]) {
    let changed = saved.filter { id, mode in
      CGDisplayCopyDisplayMode(id)?.ioDisplayModeID != mode.ioDisplayModeID
    }
    guard !changed.isEmpty else { return }
    var config: CGDisplayConfigRef?
    guard CGBeginDisplayConfiguration(&config) == .success, let config else { return }
    for (id, mode) in changed {
      log.notice("Restoring physical display \(id) to \(mode.width)x\(mode.height)pt (\(mode.pixelWidth)x\(mode.pixelHeight)px)")
      CGConfigureDisplayWithDisplayMode(config, id, mode, nil)
    }
    CGCompleteDisplayConfiguration(config, .permanently)
  }
}
