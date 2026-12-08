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
/// `area` immediately without reconfiguring `WindowServer`.
@MainActor
public final class VirtualDisplay {
  private static let vendorID: UInt32 = 0x5049
  private static let productID: UInt32 = 0x4E41
  private static let maxPixels = 4096
  /// macOS `CoreDisplay` synthesizes `@2x` HiDPI modes only once a virtual display's pixel side reaches 1600 px (800 pt);
  /// `area` on top of the canvas has no lower bound.
  private static let minHiDPISide = 800
  /// The mode's transfer function that makes the display HDR, with five times SDR white's headroom; 0 is SDR.
  private static let perceptualQuantizer: UInt32 = 1

  private let display: CGVirtualDisplay
  /// The usable stage viewport in points requested by the operating client.
  public private(set) var viewport: DisplaySize
  /// The active usable stage area in points (`viewport` scaled up by `pointScale` when a window needs more room).
  public private(set) var areaSize: DisplaySize
  /// HDR only when the phone shows it: apps draw differently on an HDR display, and pay for it, even when the stream
  /// would show none of it.
  public let highDynamicRange: Bool
  /// Points at the bottom of the display that no window and no pointer uses and the stream leaves out, so the pointer
  /// never reaches the bottom edge to wake the Dock.
  public nonisolated static let dockStrip = 32
  /// The menu bar's height in points when macOS puts one on the display, 0 when it doesn't.
  public private(set) var menuBarHeight = 0

  public var id: CGDirectDisplayID { display.displayID }

  /// Two when macOS gives the display its HiDPI mode, one on virtual machines that ignore `hiDPI = 1`.
  private var pixelsPerPoint = 2
  /// Usable square side of the underlying `CGVirtualDisplay` canvas in points.
  private var canvasSide = 0
  /// Scale factor applied to `viewport` while making room for a window larger than `viewport`.
  public private(set) var pointScale = 1.0

  public init?(_ viewport: DisplaySize, highDynamicRange: Bool) async {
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
    // ColorSync registers a device permanently per serial and re-reads its whole registry after display changes, so at
    // most 4 serials are ever shared across active, spare, and departing displays.
    guard let display = (1...4).firstNonNil({ (serial: UInt32) -> CGVirtualDisplay? in
      descriptor.serialNum = serial
      return CGVirtualDisplay(descriptor: descriptor)
    }) else { return nil }
    log.notice("Display \(display.displayID) made with serial \(descriptor.serialNum)")
    self.display = display
    self.viewport = viewport
    self.areaSize = DisplaySize(width: max(2, viewport.width), height: max(2, viewport.height))
    self.highDynamicRange = highDynamicRange
    // The context only tells this instance's registration from another's, so `deinit` removes exactly this one.
    CGDisplayRegisterReconfigurationCallback(Self.arrangementChanged, Unmanaged.passUnretained(self).toOpaque())

    // A new `CGVirtualDisplay` starts on its 1x mode on first apply and switches to `@2x` on a subsequent mode change.
    let initial = clampedArea(width: viewport.width, height: viewport.height, chrome: Self.dockStrip)
    let initialSide = max(Self.minHiDPISide, initial.width, initial.height)
    let probeWidth = max(1, initialSide - 1)
    await applyMode(width: probeWidth, height: initialSide + Self.dockStrip)
    Self.unmirrorPinnaceDisplays()
    menuBarHeight = measureMenuBar()
    if let mode = CGDisplayCopyDisplayMode(id), mode.width == probeWidth, mode.pixelWidth == mode.width {
      log.notice("Display \(self.id) has no HiDPI mode; using 1x mode")
      pixelsPerPoint = 1
    }
    await updateArea(scale: 1, restoringPhysical: savedPhysical)
    if pixelsPerPoint == 2, let mode = CGDisplayCopyDisplayMode(id), mode.pixelWidth == mode.width {
      log.notice("Display \(self.id) has no HiDPI mode; using 1x mode")
      pixelsPerPoint = 1
      canvasSide = 0
      await updateArea(scale: 1, restoringPhysical: savedPhysical)
    }
  }

  deinit {
    CGDisplayRemoveReconfigurationCallback(Self.arrangementChanged, Unmanaged.passUnretained(self).toOpaque())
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
  /// next time.
  ///
  /// `WindowServer` remembers an arrangement per set of displays. A MacBook with its lid closed can bring the stage up
  /// mirrored onto its external one: that display then shows the stage, and AppKit lists only one screen for the set, the
  /// stage, so the privacy screen has nothing to cover.
  private static func unmirrorPinnaceDisplays() {
    var online = [CGDirectDisplayID](repeating: 0, count: 16)
    var count: UInt32 = 0
    CGGetOnlineDisplayList(16, &online, &count)
    let mirrored = online.prefix(Int(count)).filter { display in
      let target = CGDisplayMirrorsDisplay(display)
      guard target != kCGNullDirectDisplay else { return false }
      return CGDisplayVendorNumber(display) == vendorID || CGDisplayVendorNumber(target) == vendorID
    }
    guard !mirrored.isEmpty else { return }
    var config: CGDisplayConfigRef?
    guard CGBeginDisplayConfiguration(&config) == .success, let config else { return }
    mirrored.forEach { display in
      log.notice("Display \(display) was mirrored with a Pinnace display; unmirroring")
      CGConfigureDisplayMirrorOfDisplay(config, display, kCGNullDirectDisplay)
    }
    CGCompleteDisplayConfiguration(config, .permanently)
  }

  /// The part of the display where windows go, in global coordinates, top-left origin, as `CGDisplayBounds` gives them.
  public var area: CGRect {
    let bounds = CGDisplayBounds(id)
    return CGRect(
      x: bounds.minX,
      y: bounds.minY + CGFloat(menuBarHeight),
      width: CGFloat(areaSize.width),
      height: CGFloat(areaSize.height)
    )
  }

  /// Updates the stage's usable viewport in points, growing the underlying canvas only when `viewport` exceeds it.
  public func resize(to viewport: DisplaySize) async {
    self.viewport = viewport
    pointScale = 1
    await updateArea(scale: 1)
  }

  /// Scales `area` proportionally to fit `size` in points (or back to `viewport` when `size` fits), growing the
  /// underlying canvas only if needed. Returns whether `area` changed.
  @discardableResult
  public func fit(_ size: CGSize) async -> Bool {
    let width = Double(max(viewport.width, 2))
    let height = Double(max(viewport.height, 2))
    let maxSide = Double(Self.maxPixels / pixelsPerPoint - menuBarHeight - Self.dockStrip)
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

  private func updateArea(scale: Double, restoringPhysical saved: [CGDirectDisplayID: CGDisplayMode]? = nil) async {
    let chrome = menuBarHeight + Self.dockStrip
    let next = clampedArea(
      width: Int((Double(max(viewport.width, 2)) * scale).rounded(.up)),
      height: Int((Double(max(viewport.height, 2)) * scale).rounded(.up)),
      chrome: chrome
    )
    areaSize = next
    let maxSide = max(2, Self.maxPixels / pixelsPerPoint - chrome)
    let neededSide = min(maxSide, max(Self.minHiDPISide, next.width, next.height))
    if neededSide > canvasSide {
      let baseline = saved ?? Self.physicalModes(excluding: id)
      canvasSide = neededSide
      await applyMode(width: neededSide, height: neededSide + chrome)
      Self.restorePhysicalModes(baseline)
    } else if let saved {
      Self.restorePhysicalModes(saved)
    }
    keepPointerInsideArea()
  }

  private func applyMode(width: Int, height: Int) async {
    guard !isSettled(width: width, height: height, allowFallback1x: false) else { return }
    let settings = CGVirtualDisplaySettings()
    settings.hiDPI = pixelsPerPoint == 2 ? 1 : 0
    settings.modes = [
      CGVirtualDisplayMode(
        width: UInt(width), height: UInt(height), refreshRate: 60,
        transferFunction: highDynamicRange ? Self.perceptualQuantizer : 0
      )
    ]
    display.apply(settings)
    for attempt in 0..<80 {
      if isSettled(width: width, height: height, allowFallback1x: true) { break }
      if attempt == 8 { _ = activateRegisteredMode(width: width, height: height) }
      try? await Task.sleep(for: .milliseconds(25))
    }
  }

  /// Switches to the mode `apply` registered when WindowServer on Intel Macs leaves the virtual display at `1x1`.
  private func activateRegisteredMode(width: Int, height: Int) -> Bool {
    let options = [kCGDisplayShowDuplicateLowResolutionModes: kCFBooleanTrue] as CFDictionary
    guard let modes = CGDisplayCopyAllDisplayModes(id, options) as? [CGDisplayMode] else { return false }
    let targetPixelWidth = width * pixelsPerPoint
    let targetPixelHeight = height * pixelsPerPoint
    let candidate = modes.first {
      $0.width == width && $0.height == height
        && $0.pixelWidth == targetPixelWidth && $0.pixelHeight == targetPixelHeight
    } ?? modes.first { $0.width == width && $0.height == height }
    guard let candidate, CGDisplayCopyDisplayMode(id)?.ioDisplayModeID != candidate.ioDisplayModeID else {
      return false
    }
    var config: CGDisplayConfigRef?
    guard CGBeginDisplayConfiguration(&config) == .success, let config else { return false }
    guard CGConfigureDisplayWithDisplayMode(config, id, candidate, nil) == .success else {
      CGCancelDisplayConfiguration(config)
      return false
    }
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

  private func isSettled(width: Int, height: Int, allowFallback1x: Bool) -> Bool {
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
