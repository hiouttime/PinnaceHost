import AppKit
import ApplicationServices
import OSLog
import PinnaceProtocol
import UniformTypeIdentifiers

private let log = Logger.host("AppLauncher")

/// What the phone's launcher lists: the open windows, the Dock, every app, and their icons and previews.
extension AppLauncher {
  /// The open windows front to back, the Dock's apps, then every app in the Applications folders.
  @concurrent
  public func contents() async -> LauncherContents {
    let notice: Failure? = if !AXIsProcessTrusted() {
      .accessibility
    } else if !CGPreflightScreenCaptureAccess() {
      .screenRecording
    } else {
      nil
    }
    let start = ContinuousClock.now
    let windows = await windows()
    let listedWindows = ContinuousClock.now
    let dock = dock()
    let listedDock = ContinuousClock.now
    let apps = applications()
    log.notice("""
      Launcher contents: windows \(listedWindows - start, privacy: .public), Dock \(listedDock - listedWindows, privacy: .public), \
      apps \(ContinuousClock.now - listedDock, privacy: .public)
      """)
    return LauncherContents(windows: windows, dock: dock, apps: apps, notice: notice)
  }

  /// Sends each app's icon as a 160 px PNG.
  @concurrent
  public func icons(_ paths: [String], send: @Sendable (String, Data) -> Void) async {
    let side = 160
    for path in paths {
      var rect = CGRect(x: 0, y: 0, width: side, height: side)
      // The proposed rect only picks a representation; drawing pins the size.
      guard let png = NSWorkspace.shared.icon(forFile: path).cgImage(forProposedRect: &rect, context: nil, hints: nil)?
              .resized(width: side, height: side)?.encoded(as: .png)
      else { continue }
      send(path, png)
    }
  }

  /// Sends a JPEG of each window that can be captured; nothing without the Screen Recording permission.
  ///
  /// ScreenCaptureKit fails on every window that isn't on screen: on another Space, in a full-screen Space such as the
  /// phone's, or hidden. The window server still keeps their contents, which its private capture call returns.
  @concurrent
  public func thumbnails(_ ids: [UInt32], send: @Sendable (UInt32, Data) -> Void) async {
    guard CGPreflightScreenCaptureAccess() else { return }
    let connection = CGSMainConnectionID()
    for id in ids {
      var windowID = id
      guard let source = (CGSHWCaptureWindowList(connection, &windowID, 1, captureOptions)?.takeRetainedValue() as? [CGImage])?
              .first,
            source.width > 0, source.height > 0
      else { continue }
      let scale = min(1, 600 / Double(max(source.width, source.height)))
      guard let jpeg = source.resized(width: Int(Double(source.width) * scale), height: Int(Double(source.height) * scale))?
              .encoded(as: .jpeg, quality: 0.6)
      else { continue }
      send(id, jpeg)
    }
  }

  private func windows() async -> [LauncherWindow] {
    // Each window owner's app with a Dock icon: a helper app's windows, such as Steam Helper's, are listed as its app's.
    let apps = Dictionary(
      NSWorkspace.shared.runningApplications.compactMap { app in
        TargetApp.dockApp(of: app).map { (app.processIdentifier, $0) }
      },
      uniquingKeysWith: { first, _ in first }
    )
    let info = CGWindowListCopyWindowInfo([.optionAll, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] ?? []
    let candidates = info.filter { window in
      guard let processIdentifier = window[kCGWindowOwnerPID as String] as? Int32, apps[processIdentifier] != nil,
            window[kCGWindowLayer as String] as? Int == 0,
            let bounds = (window[kCGWindowBounds as String] as? NSDictionary)
              .flatMap({ CGRect(dictionaryRepresentation: $0 as CFDictionary) })
      else { return false }
      return bounds.width >= 100 && bounds.height >= 100
    }
    // Titles from AX need no Screen Recording permission, unlike kCGWindowName. AX also tells real windows on the
    // current Spaces, minimized ones included, from the helper windows apps keep. Every app is asked at once, so apps
    // that don't answer cost the launcher one timeout between them, not one each.
    let owners = Set(candidates.compactMap { $0[kCGWindowOwnerPID as String] as? Int32 })
      .map { ($0, apps[$0]?.localizedName ?? "pid \($0)") }
    let titles = await withTaskGroup(of: [(UInt32, String)].self) { group in
      owners.forEach { owner in
        group.addTask {
          let start = ContinuousClock.now
          let app = AXUIElementCreateApplication(owner.0)
          // A busy app's titles aren't worth a longer wait: after 1 s its windows are listed without them.
          AXUIElementSetMessagingTimeout(app, 1)
          // Finder's hidden tabs are listed too, but only as untitled AXUnknown windows.
          let titles = app.windows
            .filter { $0.value(kAXSubroleAttribute) as? String != kAXUnknownSubrole }
            .compactMap { window in window.windowID.map { ($0, window.value(kAXTitleAttribute) as? String ?? "") } }
          let took = ContinuousClock.now - start
          if took > .milliseconds(100) {
            log.notice("Launcher window titles of \(owner.1, privacy: .public): \(titles.count) in \(took, privacy: .public)")
          }
          return titles
        }
      }
      return await group.reduce(into: [UInt32: String]()) { titles, found in
        titles.merge(found, uniquingKeysWith: { first, _ in first })
      }
    }
    // Apps such as WeChat and QQ keep windows ordered out that carry the app's title, show nothing, and aren't listed to
    // AX.
    let restorable = WindowServer.restorable(candidates.compactMap { window in
      window[kCGWindowIsOnscreen as String] as? Bool == true ? nil : window[kCGWindowNumber as String] as? UInt32
    })
    return candidates.compactMap { window in
      guard let id = window[kCGWindowNumber as String] as? UInt32,
            let processIdentifier = window[kCGWindowOwnerPID as String] as? Int32,
            let app = apps[processIdentifier],
            let bounds = (window[kCGWindowBounds as String] as? NSDictionary)
              .flatMap({ CGRect(dictionaryRepresentation: $0 as CFDictionary) })
      else { return nil }
      let title = titles[id].flatMap { $0.isEmpty ? nil : $0 } ?? window[kCGWindowName as String] as? String ?? ""
      // Windows on other Spaces aren't in AX, so they're kept only when Screen Recording gives their title, and when a
      // person can bring them up. A hidden app's windows are all off screen, so it keeps every titled one.
      guard titles[id] != nil
        || !title.isEmpty && (window[kCGWindowIsOnscreen as String] as? Bool == true || restorable.contains(id) || app.isHidden)
      else { return nil }
      return LauncherWindow(
        id: id,
        pid: processIdentifier,
        title: title,
        appName: app.localizedName ?? window[kCGWindowOwnerName as String] as? String ?? "",
        appPath: app.bundleURL?.path,
        width: bounds.width,
        height: bounds.height
      )
    }
  }

  /// The Dock's apps in its order, from the Dock's own Accessibility list: one AXList of AXDockItems, kept apps first,
  /// then running ones, then folders and the Trash. That isn't a documented contract, but has held for many macOS
  /// releases; should it change, the launcher only goes without its Dock row. Works with the Dock hidden too.
  private func dock() -> [DockApp] {
    guard let process = NSRunningApplication.runningApplications(withBundleIdentifier: "com.apple.dock").first else { return [] }
    let dock = AXUIElementCreateApplication(process.processIdentifier)
    let list = (dock.value(kAXChildrenAttribute) as? [AXUIElement] ?? []).first { $0.value(kAXRoleAttribute) as? String == kAXListRole }
    // The Dock's own running flag is off on the kept tile of an app it also shows a second, running tile for.
    let running = Set(NSWorkspace.shared.runningApplications.compactMap(\.bundleIdentifier))
    var seen = Set<String>()
    return (list?.value(kAXChildrenAttribute) as? [AXUIElement] ?? []).compactMap { item in
      guard item.value(kAXSubroleAttribute) as? String == "AXApplicationDockItem", let url = item.value(kAXURLAttribute) as? URL,
            seen.insert(url.path).inserted
      else { return nil }
      let identifier = Bundle(url: url)?.bundleIdentifier
      guard TargetApp.allows(url: url, bundleIdentifier: identifier) else { return nil }
      let fileName = url.deletingPathExtension().lastPathComponent
      return DockApp(
        path: url.path,
        name: item.value(kAXTitleAttribute) as? String ?? fileName,
        isRunning: identifier.map(running.contains) ?? false,
        badge: (item.value("AXStatusLabel") as? String).flatMap { $0.isEmpty ? nil : $0 }
      )
    }
  }

  private func applications() -> [LauncherApp] {
    let folders = ["/Applications", "/System/Applications", FileManager.default.homeDirectoryForCurrentUser.appending(path: "Applications").path]
    // DeviceHub, which shows the simulators, is inside Xcode.
    let xcode = NSWorkspace.shared.urlForApplication(withBundleIdentifier: "com.apple.dt.Xcode")
    let bundles = folders.flatMap { appBundles(in: URL(filePath: $0), depth: 1) }
      + [URL(filePath: "/System/Library/CoreServices/Finder.app")]
      + [xcode?.appending(path: "Contents/Applications/DeviceHub.app")].compactMap(\.self)
    var seen = Set<String>()
    return bundles
      .compactMap { url -> LauncherApp? in
        guard let bundle = Bundle(url: url), let info = bundle.infoDictionary else { return nil }
        let flag = { (key: String) in (info[key] as? NSNumber)?.boolValue ?? (info[key] as? NSString)?.boolValue ?? false }
        // Menu bar extras and background agents have no window to show.
        guard !flag("LSUIElement"), !flag("LSBackgroundOnly") else { return nil }
        let identifier = info["CFBundleIdentifier"] as? String
        guard TargetApp.allows(url: url, bundleIdentifier: identifier), seen.insert(identifier ?? url.path).inserted
        else { return nil }
        let fileName = url.deletingPathExtension().lastPathComponent
        // FileManager.displayName follows this process's localization, not the user's, so the localized name is read
        // from the bundle's InfoPlist table in the user's language. A missing key comes back unchanged.
        let name = Self.localizedAppName(in: bundle)
        return LauncherApp(
          path: url.path,
          name: name ?? fileName,
          fileName: fileName
        )
      }
      .sorted { $0.name.localizedStandardCompare($1.name) == .orderedAscending }
  }

  private static func localizedAppName(in bundle: Bundle) -> String? {
    let keys = ["CFBundleDisplayName", "CFBundleName"]
    let preferred = Bundle.preferredLocalizations(
      from: bundle.localizations, forPreferences: Locale.preferredLanguages
    ).first
    if #available(macOS 15.4, *) {
      let languages = preferred.map { [Locale.Language(identifier: $0)] } ?? []
      return keys.lazy
        .map { ($0, bundle.localizedString(forKey: $0, value: nil, table: "InfoPlist", localizations: languages)) }
        .first { key, value in value != key && !value.isEmpty }?.1
    }
    if let preferred {
      let table: [String: String]? = if let url = bundle.url(
        forResource: "InfoPlist", withExtension: "strings", subdirectory: nil, localization: preferred
      ), let strings = NSDictionary(contentsOf: url) as? [String: String] {
        strings
      } else if let url = bundle.url(forResource: "InfoPlist", withExtension: "loctable"),
                let loctable = NSDictionary(contentsOf: url) as? [String: Any] {
        loctable[preferred] as? [String: String]
      } else {
        nil
      }
      if let table, let match = keys.lazy.compactMap({ table[$0] }).first(where: { !$0.isEmpty }) {
        return match
      }
    }
    return keys.lazy
      .map { ($0, bundle.localizedString(forKey: $0, value: nil, table: "InfoPlist")) }
      .first { key, value in value != key && !value.isEmpty }?.1
  }

  /// App bundles in `directory` and, `depth` levels down, in its subfolders, such as Utilities.
  private func appBundles(in directory: URL, depth: Int) -> [URL] {
    let entries = (try? FileManager.default.contentsOfDirectory(
      at: directory, includingPropertiesForKeys: [.isDirectoryKey], options: .skipsHiddenFiles
    )) ?? []
    return entries.flatMap { url -> [URL] in
      if url.pathExtension == "app" { return [url] }
      guard depth > 0, (try? url.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) == true else { return [] }
      return appBundles(in: url, depth: depth - 1)
    }
  }
}
