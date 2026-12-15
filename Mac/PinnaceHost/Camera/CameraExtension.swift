import AppKit
import Foundation
import OSLog
import PinnaceHostKit
import SystemExtensions

nonisolated private let log = Logger.host("Camera")

/// The camera extension, which puts “Pinnace Camera” among the Mac's cameras for its apps to take the phone's camera.
/// It is optional: installed only once someone asks in the setup window, and macOS then asks them to allow it in
/// System Settings. Once installed, every launch activates it again, for a build with a new version to replace the
/// running one. Activation needs the app in /Applications and the system extension install entitlement.
@Observable
final class CameraExtension: NSObject, OSSystemExtensionRequestDelegate {
  enum Status {
    /// Not known yet: macOS answers asking for the extension's state a moment later.
    case unknown
    case notInstalled
    case installing
    /// Waiting for someone to allow it in System Settings.
    case awaitingApproval
    case installed
    case failed
  }

  private(set) var status = Status.unknown
  private let identifier = (Bundle.main.bundleIdentifier ?? "") + ".camera"

  override init() {
    super.init()
    let request = OSSystemExtensionRequest.propertiesRequest(forExtensionWithIdentifier: identifier, queue: .main)
    request.delegate = self
    OSSystemExtensionManager.shared.submitRequest(request)
  }

  func install() {
    status = .installing
    activate()
  }

  /// Where macOS asks for the extension to be allowed: General › Login Items & Extensions.
  func openSettings() {
    NSWorkspace.shared.open(URL(string: "x-apple.systempreferences:com.apple.LoginItems-Settings.extension")!)
  }

  private func activate() {
    let request = OSSystemExtensionRequest.activationRequest(forExtensionWithIdentifier: identifier, queue: .main)
    request.delegate = self
    OSSystemExtensionManager.shared.submitRequest(request)
  }

  nonisolated func request(_ request: OSSystemExtensionRequest, foundProperties properties: [OSSystemExtensionProperties]) {
    let current = properties.filter { !$0.isUninstalling }
    let found: Status = current.contains(where: \.isEnabled) ? .installed
      : current.contains(where: \.isAwaitingUserApproval) ? .awaitingApproval : .notInstalled
    MainActor.assumeIsolated {
      status = found
      // Installed before: activated again, for this build's version to replace the one running.
      if status != .notInstalled { activate() }
    }
  }

  nonisolated func request(
    _ request: OSSystemExtensionRequest, actionForReplacingExtension existing: OSSystemExtensionProperties,
    withExtension ext: OSSystemExtensionProperties
  ) -> OSSystemExtensionRequest.ReplacementAction {
    log.info(
      "Replacing camera extension \(existing.bundleVersion, privacy: .public) with \(ext.bundleVersion, privacy: .public)"
    )
    return .replace
  }

  nonisolated func requestNeedsUserApproval(_ request: OSSystemExtensionRequest) {
    log.notice("The camera extension waits for the user's approval in System Settings")
    MainActor.assumeIsolated { status = .awaitingApproval }
  }

  nonisolated func request(
    _ request: OSSystemExtensionRequest, didFinishWithResult result: OSSystemExtensionRequest.Result
  ) {
    log.notice("Camera extension activated, result \(result.rawValue, privacy: .public)")
    MainActor.assumeIsolated { status = .installed }
  }

  nonisolated func request(_ request: OSSystemExtensionRequest, didFailWithError error: Error) {
    log.error("Couldn't activate the camera extension: \(error, privacy: .public)")
    // Activating again what is installed can fail and leave it running; asking for its state failing tells nothing.
    MainActor.assumeIsolated {
      if status == .installing { status = .failed }
      if status == .unknown { status = .notInstalled }
    }
  }
}
