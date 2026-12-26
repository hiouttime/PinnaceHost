import Foundation

/// The user's Downloads folder, where the host keeps what a client sends it or asks it to save.
public enum Downloads {
  /// Whether the host is let into the folder. The first look may wait for the person at the Mac to allow it.
  public static func isOpen() -> Bool {
    (try? FileManager.default.contentsOfDirectory(atPath: URL.downloadsDirectory.path)) != nil
  }

  /// Moves `file` into the folder under the first of `name`, "name 2.ext", "name 3.ext"… that is free, and answers the
  /// name it got.
  public static func keep(_ file: URL, as name: String) -> String? {
    let stem = (name as NSString).deletingPathExtension
    let suffix = (name as NSString).pathExtension
    let target = (1...).lazy
      .map { number in
        let name = number == 1 ? name : suffix.isEmpty ? "\(stem) \(number)" : "\(stem) \(number).\(suffix)"
        return URL.downloadsDirectory.appending(path: name, directoryHint: .notDirectory)
      }
      .first { !FileManager.default.fileExists(atPath: $0.path) }
    guard let target, (try? FileManager.default.moveItem(at: file, to: target)) != nil else { return nil }
    // Bounces the Downloads stack in the Dock, as a browser's finished download does.
    DistributedNotificationCenter.default().post(name: .init("com.apple.DownloadFileFinished"), object: target.path)
    return target.lastPathComponent
  }
}
