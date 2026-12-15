import AppKit

/// Finds the SF Symbol that draws like a Touch Bar item's image.
///
/// Accessibility exposes no pixels, only the image's description, which AppKit localizes like this process (the
/// user's language, as the app was). Both the Touch Bar template images and SF Symbols carry such a description, so
/// the description leads back to the image's name.
///
/// Building the index loads every symbol once, about four seconds, and CoreUI keeps each glyph it loaded for the life
/// of the process, about 680 MB. So this app's executable builds it in a process of its own, run with `indexArgument`,
/// which hands the index back and exits, and the index is kept in Caches until the system or the languages change.
public enum TouchBarSymbols {
  /// The argument that runs this app's executable as the process building the index; see `writeIndex()`.
  public static let indexArgument = "--touch-bar-symbol-index"

  public static func symbol(describedAs description: String) -> String? {
    index[description]
  }

  /// Loads or builds the index ahead of the first Touch Bar read.
  public static func prepare() {
    _ = index
  }

  /// Builds the index and writes it to standard output as JSON, in the process `indexArgument` runs.
  public static func writeIndex() {
    FileHandle.standardOutput.write((try? JSONEncoder().encode(built())) ?? Data())
  }

  private static let index: [String: String] = {
    let cache = URL.cachesDirectory.appending(path: Bundle.main.bundleIdentifier ?? "PinnaceHost")
      .appending(path: "TouchBarSymbols.json")
    // The descriptions are localized, and symbols come with the system.
    let system = ProcessInfo.processInfo.operatingSystemVersionString + " "
      + Locale.preferredLanguages.joined(separator: ",")
    if let cached = try? JSONDecoder().decode(Cache.self, from: Data(contentsOf: cache)), cached.system == system {
      return cached.index
    }
    guard let index = builtInChild() else { return [:] }
    try? FileManager.default.createDirectory(at: cache.deletingLastPathComponent(), withIntermediateDirectories: true)
    try? JSONEncoder().encode(Cache(system: system, index: index)).write(to: cache)
    return index
  }()

  private struct Cache: Codable {
    let system: String
    let index: [String: String]
  }

  /// The index as this app's executable, run with `indexArgument`, builds it; nil if that run failed.
  private static func builtInChild() -> [String: String]? {
    let child = Process()
    child.executableURL = Bundle.main.executableURL
    child.arguments = [indexArgument]
    let output = Pipe()
    child.standardOutput = output
    guard (try? child.run()) != nil else { return nil }
    let data = output.fileHandleForReading.readDataToEndOfFile()
    child.waitUntilExit()
    guard child.terminationStatus == 0 else { return nil }
    return try? JSONDecoder().decode([String: String].self, from: data)
  }

  private static func built() -> [String: String] {
    let availability = NSDictionary(
      contentsOfFile: "/System/Library/CoreServices/CoreGlyphs.bundle/Contents/Resources/name_availability.plist"
    )
    let names = (availability?["symbols"] as? [String: Any])?.keys.sorted { ($0.count, $0) < ($1.count, $1) } ?? []
    // Of the symbols sharing a description, the shortest name is the plain one: `chevron.left` before its variants.
    let symbols = names.reduce(into: [String: String]()) { index, name in
      guard let description = NSImage(systemSymbolName: name, accessibilityDescription: nil)?.accessibilityDescription
      else { return }
      if index[description] == nil { index[description] = name }
    }
    let templates = templateSymbols.reduce(into: [String: String]()) { index, entry in
      guard let description = NSImage(named: entry.key)?.accessibilityDescription else { return }
      index[description] = entry.value
    }
    return symbols.merging(templates) { $1 }
  }

  /// The Touch Bar's own template images, which predate SF Symbols, and the symbols that draw them.
  private static let templateSymbols: [NSImage.Name: String] = [
    NSImage.touchBarAddDetailTemplateName: "plus.circle",
    NSImage.touchBarAddTemplateName: "plus",
    NSImage.touchBarAlarmTemplateName: "alarm",
    NSImage.touchBarAudioInputMuteTemplateName: "mic.slash",
    NSImage.touchBarAudioInputTemplateName: "mic",
    NSImage.touchBarAudioOutputMuteTemplateName: "speaker.slash.fill",
    NSImage.touchBarAudioOutputVolumeHighTemplateName: "speaker.wave.3.fill",
    NSImage.touchBarAudioOutputVolumeLowTemplateName: "speaker.wave.1.fill",
    NSImage.touchBarAudioOutputVolumeMediumTemplateName: "speaker.wave.2.fill",
    NSImage.touchBarAudioOutputVolumeOffTemplateName: "speaker.fill",
    NSImage.touchBarBookmarksTemplateName: "book",
    NSImage.touchBarColorPickerFillName: "paintpalette",
    NSImage.touchBarComposeTemplateName: "square.and.pencil",
    NSImage.touchBarDeleteTemplateName: "trash",
    NSImage.touchBarDownloadTemplateName: "arrow.down.circle",
    NSImage.touchBarEnterFullScreenTemplateName: "arrow.up.left.and.arrow.down.right",
    NSImage.touchBarExitFullScreenTemplateName: "arrow.down.right.and.arrow.up.left",
    NSImage.touchBarFastForwardTemplateName: "forward.fill",
    NSImage.touchBarFolderTemplateName: "folder",
    NSImage.touchBarGetInfoTemplateName: "info.circle",
    NSImage.touchBarGoBackTemplateName: "chevron.left",
    NSImage.touchBarGoDownTemplateName: "chevron.down",
    NSImage.touchBarGoForwardTemplateName: "chevron.right",
    NSImage.touchBarGoUpTemplateName: "chevron.up",
    NSImage.touchBarHistoryTemplateName: "clock",
    NSImage.touchBarIconViewTemplateName: "square.grid.2x2",
    NSImage.touchBarListViewTemplateName: "list.bullet",
    NSImage.touchBarMailTemplateName: "envelope",
    NSImage.touchBarNewFolderTemplateName: "folder.badge.plus",
    NSImage.touchBarNewMessageTemplateName: "square.and.pencil",
    NSImage.touchBarOpenInBrowserTemplateName: "safari",
    NSImage.touchBarPauseTemplateName: "pause.fill",
    NSImage.touchBarPlayPauseTemplateName: "playpause.fill",
    NSImage.touchBarPlayTemplateName: "play.fill",
    NSImage.touchBarQuickLookTemplateName: "eye",
    NSImage.touchBarRecordStartTemplateName: "record.circle",
    NSImage.touchBarRecordStopTemplateName: "stop.fill",
    NSImage.touchBarRefreshTemplateName: "arrow.clockwise",
    NSImage.touchBarRewindTemplateName: "backward.fill",
    NSImage.touchBarRotateLeftTemplateName: "rotate.left",
    NSImage.touchBarRotateRightTemplateName: "rotate.right",
    NSImage.touchBarSearchTemplateName: "magnifyingglass",
    NSImage.touchBarShareTemplateName: "square.and.arrow.up",
    NSImage.touchBarSidebarTemplateName: "sidebar.left",
    NSImage.touchBarSkipAhead15SecondsTemplateName: "goforward.15",
    NSImage.touchBarSkipAhead30SecondsTemplateName: "goforward.30",
    NSImage.touchBarSkipAheadTemplateName: "goforward",
    NSImage.touchBarSkipBack15SecondsTemplateName: "gobackward.15",
    NSImage.touchBarSkipBack30SecondsTemplateName: "gobackward.30",
    NSImage.touchBarSkipBackTemplateName: "gobackward",
    NSImage.touchBarSkipToEndTemplateName: "forward.end.fill",
    NSImage.touchBarSkipToStartTemplateName: "backward.end.fill",
    NSImage.touchBarSlideshowTemplateName: "play.rectangle",
    NSImage.touchBarTagIconTemplateName: "tag",
    NSImage.touchBarTextBoldTemplateName: "bold",
    NSImage.touchBarTextBoxTemplateName: "character.textbox",
    NSImage.touchBarTextCenterAlignTemplateName: "text.aligncenter",
    NSImage.touchBarTextItalicTemplateName: "italic",
    NSImage.touchBarTextJustifiedAlignTemplateName: "text.justify",
    NSImage.touchBarTextLeftAlignTemplateName: "text.alignleft",
    NSImage.touchBarTextListTemplateName: "list.bullet",
    NSImage.touchBarTextRightAlignTemplateName: "text.alignright",
    NSImage.touchBarTextStrikethroughTemplateName: "strikethrough",
    NSImage.touchBarTextUnderlineTemplateName: "underline",
    NSImage.touchBarUserAddTemplateName: "person.badge.plus",
    NSImage.touchBarUserGroupTemplateName: "person.2",
    NSImage.touchBarUserTemplateName: "person",
    NSImage.touchBarVolumeDownTemplateName: "speaker.wave.1.fill",
    NSImage.touchBarVolumeUpTemplateName: "speaker.wave.3.fill",
  ]
}
