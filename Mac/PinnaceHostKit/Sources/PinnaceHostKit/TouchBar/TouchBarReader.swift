import AppKit
import ApplicationServices
import PinnaceProtocol
import UniformTypeIdentifiers

/// Reads and operates the frontmost app's Touch Bar on Macs with or without Touch Bar hardware.
///
/// `DFRTouchBarSimulatorCreate` (DFRFoundation) keeps a virtual Touch Bar session alive so AppKit apps construct their
/// `NSTouchBar` hierarchy and expose it via `AXFunctionRowTopLevelElements`.
public final class TouchBarReader: @unchecked Sendable {
  private let simulator: AnyObject
  private let invalidateSimulator: @convention(c) (AnyObject) -> Void

  public init?() {
    guard
      let handle = dlopen("/System/Library/PrivateFrameworks/DFRFoundation.framework/DFRFoundation", RTLD_NOW),
      let createSymbol = dlsym(handle, "DFRTouchBarSimulatorCreate"),
      let invalidateSymbol = dlsym(handle, "DFRTouchBarSimulatorInvalidate")
    else { return nil }
    let create = unsafeBitCast(
      createSymbol, to: (@convention(c) (Int, AnyObject?, Int) -> Unmanaged<AnyObject>?).self
    )
    guard let simulator = create(3, nil, 3)?.takeUnretainedValue() else { return nil }
    self.simulator = simulator
    invalidateSimulator = unsafeBitCast(invalidateSymbol, to: (@convention(c) (AnyObject) -> Void).self)
  }

  /// Ends the virtual Touch Bar session, once, when the apps' Touch Bars are no longer followed.
  public func invalidate() {
    invalidateSimulator(simulator)
  }

  /// Reads the active Touch Bar of `processIdentifier` as semantic, left-to-right `TouchBarItem`s.
  @concurrent
  public func items(of processIdentifier: pid_t) async throws(TouchBarReadError) -> [TouchBarItem] {
    guard let root = AXUIElement.guestApplication(processIdentifier) else { return [] }
    var raw: CFTypeRef?
    let error = AXUIElementCopyAttributeValue(root, "AXFunctionRowTopLevelElements" as CFString, &raw)
    switch error {
    case .success:
      return extractBars(from: raw as? [AXUIElement] ?? [])
    case .noValue, .attributeUnsupported:
      return []
    case .apiDisabled:
      throw .notTrusted
    default:
      throw .accessibility(error)
    }
  }

  /// Presses the Touch Bar control at raw AX index `path`.
  @concurrent
  public func press(_ path: [Int], in processIdentifier: pid_t) async throws(TouchBarReadError) {
    let target = try element(at: path, in: processIdentifier)
    let result = AXUIElementPerformAction(target, kAXPressAction as CFString)
    guard result == .success else { throw result == .apiDisabled ? .notTrusted : .accessibility(result) }
  }

  /// Sets the normalized `0...1` value of the Touch Bar slider at raw AX index `path`.
  @concurrent
  public func setValue(_ value: Double, at path: [Int], in processIdentifier: pid_t) async throws(TouchBarReadError) {
    let target = try element(at: path, in: processIdentifier)
    let minVal = (target.value(kAXMinValueAttribute) as? NSNumber)?.doubleValue ?? 0
    let maxVal = (target.value(kAXMaxValueAttribute) as? NSNumber)?.doubleValue ?? 1
    let mapped = minVal + min(max(value, 0), 1) * (maxVal - minVal)
    let result = target.set(kAXValueAttribute, NSNumber(value: mapped))
    guard result == .success else { throw result == .apiDisabled ? .notTrusted : .accessibility(result) }
  }

  /// Captures a 16:10 JPEG preview of the focused window's web page for the selected tab scrubber item (such as Safari's).
  @concurrent
  public func selectedTabPreview(
    of processIdentifier: pid_t, in items: [TouchBarItem]
  ) async -> (title: String, jpeg: Data)? {
    guard CGPreflightScreenCaptureAccess(),
          let title = items.selectedTabScrubberTitle,
          let window = AXUIElement.guestApplication(processIdentifier)?.element(kAXFocusedWindowAttribute),
          var windowID = window.windowID,
          let windowFrame = window.frame,
          let page = window.pageViewport(depth: 8),
          let pageFrame = page.frame?.offsetBy(dx: -windowFrame.minX, dy: -windowFrame.minY),
          let source = (CGSHWCaptureWindowList(CGSMainConnectionID(), &windowID, 1, captureOptions)?.takeRetainedValue()
            as? [CGImage])?.first
    else { return nil }
    let scale = Double(source.width) / windowFrame.width
    let crop = CGRect(
      x: pageFrame.minX, y: pageFrame.minY,
      width: min(pageFrame.width, pageFrame.height * 1.6), height: min(pageFrame.height, pageFrame.width / 1.6)
    )
    let cropped = source.cropping(to: CGRect(
      x: crop.minX * scale, y: crop.minY * scale, width: crop.width * scale, height: crop.height * scale
    ))
    guard let jpeg = cropped?.resized(width: 288, height: 180)?.encoded(as: .jpeg, quality: 0.6) else { return nil }
    return (title, jpeg)
  }

  private func element(at path: [Int], in processIdentifier: pid_t) throws(TouchBarReadError) -> AXUIElement {
    guard !path.isEmpty, let root = AXUIElement.guestApplication(processIdentifier) else { throw .itemNotFound }
    var raw: CFTypeRef?
    let error = AXUIElementCopyAttributeValue(root, "AXFunctionRowTopLevelElements" as CFString, &raw)
    guard error == .success else { throw error == .apiDisabled ? .notTrusted : .accessibility(error) }
    var children = raw as? [AXUIElement] ?? []
    var current: AXUIElement?
    for index in path {
      guard children.indices.contains(index) else { throw .itemNotFound }
      let next = children[index]
      current = next
      children = next.value(kAXChildrenAttribute) as? [AXUIElement] ?? []
    }
    guard let current else { throw .itemNotFound }
    return current
  }
}

public enum TouchBarReadError: Error, CustomStringConvertible {
  case notTrusted
  case accessibility(AXError)
  case itemNotFound

  public var description: String {
    switch self {
    case .notTrusted: "Not trusted for Accessibility"
    case .accessibility(let error): "AXError \(error.rawValue)"
    case .itemNotFound: "The Touch Bar item isn't there any more"
    }
  }

  /// The case a client words for the person.
  public var failure: Failure {
    switch self {
    case .notTrusted: .accessibility
    case .itemNotFound: .changed
    case .accessibility: .notResponding
    }
  }
}

// MARK: - Bar & Item Extraction

private func extractBars(from rawBars: [AXUIElement]) -> [TouchBarItem] {
  let candidates = rawBars.enumerated().compactMap { index, bar -> (index: Int, bar: AXUIElement, children: [(Int, AXUIElement)])? in
    let children = bar.filteredChildren
    // Skip empty bars and IME-only candidate popovers (which hold only Dismiss Popover once candidates are stripped).
    guard !children.isEmpty, !children.allSatisfy({ $0.1.isDismissPopoverButton }) else { return nil }
    return (index, bar, children)
  }
  guard !candidates.isEmpty else { return [] }

  // When a Touch Bar popover (e.g. Color Picker) is open, show only the topmost popover bar so main-bar items don't
  // mix into it; pressing its `xmark` dismiss button returns to the underlying bar.
  let activeBars: [(index: Int, bar: AXUIElement, children: [(Int, AXUIElement)])]
  if let topmostPopover = candidates.last(where: { $0.bar.isPopoverBar(filteredChildren: $0.children) }) {
    activeBars = [topmostPopover]
  } else {
    activeBars = candidates.sorted { ($0.bar.frame?.minX ?? 0, $0.index) < ($1.bar.frame?.minX ?? 0, $1.index) }
  }

  return activeBars.flatMap { entry in
    extractItems(from: entry.children, path: [entry.index])
  }
}

private func extractItems(from indexedChildren: [(Int, AXUIElement)], path: [Int]) -> [TouchBarItem] {
  let ordered = indexedChildren.sorted {
    ($0.1.frame?.minX ?? .greatestFiniteMagnitude, $0.0) < ($1.1.frame?.minX ?? .greatestFiniteMagnitude, $1.0)
  }

  var result: [TouchBarItem] = []
  for (rawIndex, child) in ordered {
    let childPath = path + [rawIndex]
    let role = child.string(kAXRoleAttribute) ?? ""

    if role == "AXScrubber" {
      let title = child.string(kAXTitleAttribute) ?? ""
      let isColorList = child.identifier == "list-color-picker" || colorListTitles.contains(title)
      let scrubberChildren = child.filteredChildren.sorted {
        ($0.1.frame?.minX ?? .greatestFiniteMagnitude, $0.0) < ($1.1.frame?.minX ?? .greatestFiniteMagnitude, $1.0)
      }
      let buttons = scrubberChildren.compactMap { itemIndex, item in
        makeButton(from: item, path: childPath + [itemIndex], isColorSwatch: isColorList)
      }
      if !buttons.isEmpty {
        result.append(.scrubber(id: childPath, items: buttons))
      }
      continue
    }

    if role == kAXSliderRole {
      if let slider = makeSlider(from: child, path: childPath) {
        result.append(.slider(slider))
      }
      continue
    }

    if role != kAXGroupRole, role != "AXSegmentedControl", role != "AXRadioGroup", child.actions.contains(kAXPressAction) {
      if let button = makeButton(from: child, path: childPath, isColorSwatch: false) {
        result.append(.buttons([button]))
      }
      continue
    }

    let nested = child.filteredChildren
    let subItems = extractItems(from: nested, path: childPath)
    if let merged = mergedSegmentCluster(subItems, containerRole: role, nested: nested) {
      result.append(.buttons(merged))
    } else {
      result.append(contentsOf: subItems)
    }
  }
  return result
}

/// Merges `NSSegmentedControl` or tightly coupled adjacent buttons (`gap <= 4pt`) into a single `.buttons` cluster,
/// while keeping wide layout `AXGroup` containers as separate items.
private func mergedSegmentCluster(
  _ items: [TouchBarItem], containerRole: String, nested: [(Int, AXUIElement)]
) -> [TouchBarButton]? {
  guard items.count >= 2 else { return nil }
  var buttons: [TouchBarButton] = []
  buttons.reserveCapacity(items.count)
  for item in items {
    guard case .buttons(let group) = item, group.count == 1 else { return nil }
    buttons.append(group[0])
  }

  if containerRole == "AXSegmentedControl" || containerRole == "AXRadioGroup" {
    return buttons
  }
  let elements = nested.map(\.1)
  if elements.contains(where: {
    $0.string(kAXSubroleAttribute) == "AXSegment" || $0.string(kAXRoleAttribute) == kAXRadioButtonRole
  }) {
    return buttons
  }
  let frames = elements.compactMap(\.frame).sorted { $0.minX < $1.minX }
  guard frames.count == buttons.count else { return nil }
  return zip(frames, frames.dropFirst()).allSatisfy { $1.minX - $0.maxX <= 4 } ? buttons : nil
}

// MARK: - Control Builders

private func makeButton(from element: AXUIElement, path: [Int], isColorSwatch: Bool) -> TouchBarButton? {
  guard element.actions.contains(kAXPressAction) else { return nil }

  let role = element.string(kAXRoleAttribute) ?? ""
  let subrole = element.string(kAXSubroleAttribute) ?? ""
  let isEnabled = element.value(kAXEnabledAttribute) as? Bool ?? true
  let axSelected = element.value(kAXSelectedAttribute) as? Bool ?? false
  let intValue = (element.value(kAXValueAttribute) as? NSNumber)?.intValue
  let isToggleRole = role == kAXRadioButtonRole || role == kAXCheckBoxRole
    || subrole == "AXSegment" || subrole == "AXToggle" || subrole == "AXSwitch"
  let isSelected = axSelected || (isToggleRole && intValue == 1)

  if element.isDismissPopoverButton {
    return TouchBarButton(path: path, symbol: "xmark", isEnabled: isEnabled)
  }

  if element.isColorModeSwitcher {
    return TouchBarButton(path: path, symbol: "slider.horizontal.3", isEnabled: isEnabled, isSelected: isSelected)
  }

  let rawTitle = element.nonEmptyString(kAXTitleAttribute)
  if isColorSwatch || rawTitle == "_NSTouchBarColorListPickerEmptyColor" {
    if rawTitle == "_NSTouchBarColorListPickerEmptyColor" {
      return TouchBarButton(path: path, symbol: "circle.slash", isEnabled: isEnabled, isSelected: isSelected)
    }
    let rgb = rawTitle.flatMap { swatchColorMap[$0.lowercased()] }
    return TouchBarButton(
      path: path, symbol: rgb == nil ? "circle.fill" : nil,
      color: rgb, isEnabled: isEnabled, isSelected: isSelected
    )
  }

  let children = element.value(kAXChildrenAttribute) as? [AXUIElement] ?? []

  // Standalone `AXColorWell` or `_NSTouchBarColorPickerDoubleTapButton` wrapping an `AXColorWell`.
  if let well = (role == "AXColorWell" ? element : children.first { $0.string(kAXRoleAttribute) == "AXColorWell" }),
     let rawColor = well.nonEmptyString(kAXValueAttribute),
     let parsed = parseAXColorWell(rawColor) {
    return TouchBarButton(
      path: path, title: rawTitle, symbol: parsed.isTransparent ? "circle.slash" : nil,
      color: parsed.rgb, isEnabled: isEnabled, isSelected: isSelected
    )
  }

  let rawLabel = element.nonEmptyString(kAXDescriptionAttribute)
  let scrubberText = role == "AXScrubberItem" && rawTitle == nil
    ? children.lazy.compactMap { $0.nonEmptyString(kAXValueAttribute) ?? $0.nonEmptyString(kAXTitleAttribute) }.first
    : nil
  let childImageLabel = children.lazy
    .filter { $0.string(kAXRoleAttribute) == kAXImageRole }
    .compactMap { $0.nonEmptyString(kAXDescriptionAttribute) }
    .first

  let symbol = rawLabel.flatMap(TouchBarSymbols.symbol(describedAs:))
    ?? childImageLabel.flatMap(TouchBarSymbols.symbol(describedAs:))

  var title = rawTitle ?? scrubberText
  // Strip hidden accessibility titles on icon-only buttons (such as AppKit's "Color Picker" or duplicated symbol names).
  if symbol != nil, let t = title,
     t == rawLabel || colorPickerTitles.contains(t) || TouchBarSymbols.symbol(describedAs: t) != nil {
    title = nil
  }
  if title == nil, symbol == nil {
    title = rawLabel
  }
  guard title != nil || symbol != nil else { return nil }

  return TouchBarButton(path: path, title: title, symbol: symbol, isEnabled: isEnabled, isSelected: isSelected)
}

private func makeSlider(from element: AXUIElement, path: [Int]) -> TouchBarSlider? {
  let isEnabled = element.value(kAXEnabledAttribute) as? Bool ?? true
  let minVal = (element.value(kAXMinValueAttribute) as? NSNumber)?.doubleValue ?? 0
  let maxVal = (element.value(kAXMaxValueAttribute) as? NSNumber)?.doubleValue ?? 1
  guard maxVal > minVal else { return nil }

  var channelToken: String?
  let numericValue: Double
  if let number = element.value(kAXValueAttribute) as? NSNumber {
    numericValue = number.doubleValue
  } else if let text = element.nonEmptyString(kAXValueAttribute) {
    // `NSTouchBarColorPickerSlider` exposes `AXValue` as `"<channel> <float>"` (e.g. `"red 0.65"`, `"hue 0"`).
    let parts = text.split(whereSeparator: \.isWhitespace)
    if parts.count >= 2 { channelToken = String(parts[0]).lowercased() }
    guard let last = parts.last, let parsed = Double(last) else { return nil }
    numericValue = parsed
  } else {
    return nil
  }

  let normalized = min(max((numericValue - minVal) / (maxVal - minVal), 0), 1)
  let channelKey = (element.identifier ?? channelToken ?? "").lowercased()
  if let channel = colorSliderChannel(for: channelKey) {
    return TouchBarSlider(
      path: path, title: channel.title, value: normalized, color: channel.color, isEnabled: isEnabled
    )
  }

  let rawLabel = element.nonEmptyString(kAXDescriptionAttribute) ?? element.nonEmptyString(kAXTitleAttribute)
  let symbol = rawLabel.flatMap(TouchBarSymbols.symbol(describedAs:))
  return TouchBarSlider(
    path: path, title: symbol == nil ? rawLabel : nil, symbol: symbol, value: normalized, isEnabled: isEnabled
  )
}

// MARK: - Color Parsing

private func parseAXColorWell(_ raw: String) -> (rgb: UInt32?, isTransparent: Bool)? {
  let parts = raw.split(whereSeparator: \.isWhitespace)
  guard parts.count >= 4, parts[0] == "rgb",
        let r = Double(parts[1]), let g = Double(parts[2]), let b = Double(parts[3])
  else { return nil }
  if parts.count >= 5, let a = Double(parts[4]), a <= 0.01 {
    return (nil, true)
  }
  let byte = { (v: Double) -> UInt32 in UInt32((min(max(v, 0), 1) * 255).rounded()) }
  return ((byte(r) << 16) | (byte(g) << 8) | byte(b), false)
}

/// The channel a color picker slider sets, titled as the Mac's own color picker would be, in the Mac's language.
private func colorSliderChannel(for key: String) -> (title: String, color: UInt32)? {
  switch key {
  case "red": ("R", 0xFF3B30)
  case "green": ("G", 0x34C759)
  case "blue": ("B", 0x007AFF)
  case "hue": (String(localized: .HostKit.colorHue), 0xAF52DE)
  case "saturation": (String(localized: .HostKit.colorSaturation), 0xFF9500)
  case "brightness": (String(localized: .HostKit.colorBrightness), 0xFFD60A)
  case "cyan": ("C", 0x32ADE6)
  case "magenta": ("M", 0xFF2D55)
  case "yellow": ("Y", 0xFFCC00)
  case "black": ("K", 0x8E8E93)
  case "grayscale": (String(localized: .HostKit.colorGrayscale), 0xAEAEB2)
  case "alpha": (String(localized: .HostKit.colorOpacity), 0x8E8E93)
  default: nil
  }
}

/// The 12 sRGB swatches of `NSColorPickerTouchBarItem`'s default `colorList`.
private let swatchColorMap: [String: UInt32] = [
  "red": 0xFF2600, "orange": 0xFF9300, "yellow": 0xFFFB00, "green": 0x00F900,
  "cyan": 0x00FDFF, "blue": 0x0433FF, "magenta": 0xFF40FF, "purple": 0x942192,
  "brown": 0xAA7942, "white": 0xFFFFFF, "grey": 0x919191, "black": 0x000000,
]

// MARK: - AX Helpers & AppKit Localization

extension [TouchBarItem] {
  fileprivate var selectedTabScrubberTitle: String? {
    for case .scrubber(_, let buttons) in self where buttons.allSatisfy({ $0.color == nil }) {
      if let title = buttons.first(where: \.isSelected)?.title { return title }
    }
    return nil
  }
}

extension AXUIElement {
  fileprivate func string(_ attribute: String) -> String? {
    value(attribute) as? String
  }

  fileprivate func nonEmptyString(_ attribute: String) -> String? {
    guard let s = value(attribute) as? String, !s.isEmpty else { return nil }
    return s
  }

  fileprivate var identifier: String? {
    nonEmptyString(kAXIdentifierAttribute)
  }

  /// Raw-indexed children without AppKit's text-input candidate bar or emoji picker items.
  fileprivate var filteredChildren: [(Int, AXUIElement)] {
    let children = value(kAXChildrenAttribute) as? [AXUIElement] ?? []
    let candidateBar = children.filter(\.isCandidateBarTriangle).flatMap { triangle in
      triangle.element(kAXParentAttribute)?.value(kAXChildrenAttribute) as? [AXUIElement] ?? []
    }
    return children.enumerated().filter { _, element in
      !candidateBar.contains(element) && !element.isTextInputItem
    }
  }

  fileprivate func isPopoverBar(filteredChildren: [(Int, AXUIElement)]) -> Bool {
    if string(kAXRoleAttribute) == "AXPopover" { return true }
    return filteredChildren.contains { _, child in
      if child.isDismissPopoverButton || child.isColorModeSwitcher { return true }
      guard child.string(kAXRoleAttribute) == kAXGroupRole else { return false }
      let nested = child.value(kAXChildrenAttribute) as? [AXUIElement] ?? []
      return nested.contains { $0.isDismissPopoverButton || $0.isColorModeSwitcher }
    }
  }

  private var isTextInputItem: Bool {
    switch string(kAXRoleAttribute) {
    case nil: true
    case kAXPopUpButtonRole: nonEmptyString(kAXHelpAttribute).map(emojiPickerHelps.contains) ?? false
    default: false
    }
  }

  private var isCandidateBarTriangle: Bool {
    string(kAXRoleAttribute) == kAXDisclosureTriangleRole
      && nonEmptyString(kAXTitleAttribute).map(candidateBarTitles.contains) ?? false
  }

  fileprivate var isDismissPopoverButton: Bool {
    string(kAXRoleAttribute) == kAXButtonRole
      && nonEmptyString(kAXDescriptionAttribute).map(dismissPopoverLabels.contains) ?? false
  }

  fileprivate var isColorModeSwitcher: Bool {
    identifier == "color-mode-switcher"
      || nonEmptyString(kAXTitleAttribute).map(switchColorModeTitles.contains) ?? false
  }

  fileprivate func pageViewport(depth: Int) -> AXUIElement? {
    let children = value(kAXChildrenAttribute) as? [AXUIElement] ?? []
    if children.contains(where: { $0.string(kAXRoleAttribute) == "AXWebArea" }) { return self }
    guard depth > 0 else { return nil }
    return children.firstNonNil { $0.pageViewport(depth: depth - 1) }
  }
}

private let emojiPickerHelps = appKitStrings("Tap to choose special characters and emojis", in: "TextTouchBar")
private let candidateBarTitles = appKitStrings("Candidate Bar", in: "TouchBar")
private let dismissPopoverLabels = appKitStrings("Dismiss Popover", in: "TouchBar")
private let colorPickerTitles = appKitStrings("Color Picker", in: "TouchBar")
private let colorListTitles = appKitStrings("List Color Picker", in: "TouchBar")
private let switchColorModeTitles = appKitStrings("Switch color picker mode", in: "TouchBar")

private func appKitStrings(_ key: String, in table: String) -> Set<String> {
  guard let url = Bundle(identifier: "com.apple.AppKit")?.url(forResource: table, withExtension: "loctable"),
        let tables = NSDictionary(contentsOf: url) as? [String: [String: Any]]
  else { return [] }
  return Set(tables.values.compactMap { $0[key] as? String })
}
