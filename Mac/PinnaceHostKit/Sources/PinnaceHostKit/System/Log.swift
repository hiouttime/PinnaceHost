import Foundation
import OSLog

extension Logger {
  /// The host's log for `category`, under the app's bundle identifier:
  /// `log show --last 10m --predicate 'category == "AppLauncher"'`.
  public static func host(_ category: String) -> Logger {
    Logger(subsystem: Bundle.main.bundleIdentifier ?? "PinnaceHost", category: category)
  }
}
