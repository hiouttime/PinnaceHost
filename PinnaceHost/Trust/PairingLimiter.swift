import Foundation

/// Keeps phones that aren't let in from wearing down this Mac's login password. Only a password from a phone that
/// typed the code the Mac shows, or that is on its iCloud account, reaches the system's check, and after
/// `maxWrongPasswords` wrong ones in a row, from all phones together, none does until the Host is relaunched. Kept only
/// in memory, so relaunching is how the person at the Mac lifts it. Typed codes are limited apart from this, by
/// `Pairing.CodeSchedule`.
struct PairingLimiter {
  /// A password is being checked; others are turned away until it is.
  var isChecking = false
  /// Wrong passwords since the last right one, from all phones together.
  private var wrongPasswords = 0
  /// Wrong unlock passwords since the last right one, by phone key, with when the last one was.
  private var unlockStrikes: [String: (count: Int, last: ContinuousClock.Instant)] = [:]

  static let maxWrongPasswords = 3

  /// No password goes to the system's check until the Host is relaunched.
  var isLocked: Bool { wrongPasswords >= Self.maxWrongPasswords }

  mutating func failed() {
    wrongPasswords += 1
  }

  mutating func succeeded() {
    wrongPasswords = 0
  }

  /// How long an approved phone with `key` still has to wait before it may try to unlock the screen. A phone the Mac
  /// let in gave the password once, so a slip or two costs it nothing: the wait starts with the third wrong one in a
  /// row, 10 seconds, doubling with each further one up to an hour. Without it, whoever holds such a phone could try
  /// passwords as fast as the Mac checks them.
  func unlockWaitLeft(key: String, now: ContinuousClock.Instant = .now) -> Duration {
    guard let strike = unlockStrikes[key], strike.count >= Self.freeUnlockSlips else { return .zero }
    let wait = Duration.seconds(min(10 << min(strike.count - Self.freeUnlockSlips, 9), 3600))
    return max(wait - (now - strike.last), .zero)
  }

  mutating func unlockFailed(key: String, now: ContinuousClock.Instant = .now) {
    unlockStrikes[key] = ((unlockStrikes[key]?.count ?? 0) + 1, now)
  }

  mutating func unlockSucceeded(key: String) {
    unlockStrikes[key] = nil
  }

  static let freeUnlockSlips = 3
}
