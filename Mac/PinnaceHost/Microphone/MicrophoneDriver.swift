import CoreAudio
import Foundation
import OSLog
import PinnaceHostKit

nonisolated private let log = Logger.host("Microphone")

/// The microphone driver, which puts “Pinnace Microphone” among the Mac's microphones for its apps to take the
/// phone's. It is optional: installed only once someone asks in the setup window or the panel's settings. Core Audio
/// loads drivers only from /Library/Audio/Plug-Ins/HAL, so installing takes an administrator's password, and restarts
/// Core Audio to load it, which stops the Mac's sound for a moment. A new Host doesn't replace an installed driver;
/// installing again does.
@Observable
final class MicrophoneDriver {
  enum Status {
    case notInstalled
    case installing
    case installed
    case failed
  }

  private(set) var status = MicrophoneFeed.isInstalled ? Status.installed : .notInstalled
  /// Whether a connected phone that records takes the Mac's default input while it stays connected.
  var switchesInput = MicrophoneFeed.switchesInput {
    didSet {
      UserDefaults.standard.set(switchesInput, forKey: MicrophoneFeed.switchesInputKey)
      MicrophoneFeed.shared.settingChanged()
    }
  }
  private static let installed = "/Library/Audio/Plug-Ins/HAL/PinnaceMic.driver"

  init() {
    // Core Audio's devices change once it has restarted with the driver, and when someone removes it by hand.
    var address = AudioObjectPropertyAddress(
      mSelector: kAudioHardwarePropertyDevices, mScope: kAudioObjectPropertyScopeGlobal,
      mElement: kAudioObjectPropertyElementMain)
    AudioObjectAddPropertyListenerBlock(AudioObjectID(kAudioObjectSystemObject), &address, .main) { [weak self] _, _ in
      MainActor.assumeIsolated { self?.refresh() }
    }
  }

  /// Copies the driver the app carries into place, as root, and restarts Core Audio to load it.
  func install() {
    status = .installing
    let source = Bundle.main.bundleURL.appending(path: "Contents/Library/Audio/PinnaceMic.driver").path
      .replacing("'", with: "'\\''")
    let shell = "/bin/rm -rf \(Self.installed) && /usr/bin/ditto '\(source)' \(Self.installed)"
      + " && /usr/sbin/chown -R root:wheel \(Self.installed) && /usr/bin/killall coreaudiod"
    let script = shell.replacing("\\", with: "\\\\").replacing("\"", with: "\\\"")
    let process = Process()
    process.executableURL = URL(filePath: "/usr/bin/osascript")
    process.arguments = ["-e", "do shell script \"\(script)\" with administrator privileges"]
    process.terminationHandler = { process in
      let status = process.terminationStatus
      // Held strongly until then: the host model keeps the driver for the app's lifetime anyway.
      Task { @MainActor in
        guard status == 0 else {
          log.notice("Installing the microphone driver ended with \(status)")
          self.status = .failed
          return
        }
        // Core Audio is back with the driver's devices within a moment, which the device listener sees; one that
        // isn't by then didn't load it.
        try? await Task.sleep(for: .seconds(5))
        // The listener may not have heard the devices come, so the driver is looked for once more before this fails.
        self.refresh()
        guard self.status == .installing else { return }
        log.error("Core Audio didn't load the microphone driver")
        self.status = .failed
      }
    }
    guard (try? process.run()) != nil else {
      status = .failed
      return
    }
  }

  private func refresh() {
    if MicrophoneFeed.isInstalled {
      status = .installed
      return
    }
    if status == .installed { status = .notInstalled }
  }
}
