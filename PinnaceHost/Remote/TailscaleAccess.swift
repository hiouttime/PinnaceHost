import AppKit
import Foundation
import Observation
import OSLog
import PinnaceCloudflare
import PinnaceCore
import PinnaceHostKit
import PinnaceProtocol

private let log = Logger.host("Tailscale")

/// Embedded userspace Tailscale / Headscale node on the Mac: signs in without installing a system extension or
/// occupying macOS VPN, attaches to `RelayServer`'s listener, and keeps the node's keys and assigned VIP in Keychain.
@Observable
final class TailscaleAccess {
  enum Phase: Equatable {
    case off
    case configuring
    case signingIn
    case on(TailnetStatus)
  }

  /// Why the node isn't on the tailnet, as the panel and the setup window show it.
  enum Issue: Equatable {
    /// Tailscale's own reason, worded by `TailnetProblem.message`.
    case problem(TailnetProblem)
    /// Anything else, with its English detail.
    case other(detail: String)

    init(_ error: any Error) {
      self = switch error as? PinnaceError {
      case .Tailnet(let problem): .problem(problem)
      case .Protocol(let detail), .Dead(let detail), .Network(let detail), .Identity(let detail): .other(detail: detail)
      case .Closed: .other(detail: "closed")
      case .VersionMismatch, nil: .other(detail: error.localizedDescription)
      }
    }

    var message: LocalizedStringResource {
      switch self {
      case .problem(let problem): problem.message
      case .other(let detail): .Remote.tailscaleFailed(detail: detail)
      }
    }
  }

  private(set) var phase = Phase.off
  private(set) var failure: Issue?
  var customControlURL = ""
  var authKey = ""

  @ObservationIgnored private(set) var node: Tailnet?
  @ObservationIgnored private var activeLogin: TailnetLogin?
  @ObservationIgnored private var authURL: URL?
  @ObservationIgnored private var work: Task<Void, Never>?
  @ObservationIgnored private var watching: Task<Void, Never>?
  private let machineItem: KeychainItem<String>
  private let stateItem: KeychainItem<String>
  private let onNodeChanged: (Tailnet?) -> Void

  init(onNodeChanged: @escaping (Tailnet?) -> Void) {
    self.onNodeChanged = onNodeChanged
    let prefix = (Bundle.main.bundleIdentifier ?? "PinnaceHost") + ".tailscale"
    machineItem = KeychainItem(service: prefix + ".machine")
    stateItem = KeychainItem(service: prefix + ".state")
    guard let saved = stateItem.load() else { return }
    work = Task { await resume(saved) }
  }

  var hasAuthURL: Bool { authURL != nil }

  func configure() {
    failure = nil
    phase = .configuring
  }

  func cancel() {
    clearPendingLogin()
    work?.cancel()
    work = nil
    phase = .off
  }

  func reopenAuthURL() {
    if let authURL { NSWorkspace.shared.open(authURL) }
  }

  func signIn(custom: Bool = true) {
    let control = custom ? customControlURL.trimmingCharacters(in: .whitespacesAndNewlines) : ""
    let controlURL = control.isEmpty ? nil : control
    let key = custom ? authKey.trimmingCharacters(in: .whitespacesAndNewlines) : ""
    let hostname = LocalMac.localName ?? LocalMac.name
    let machineKey = loadOrCreateMachineKey()

    phase = .signingIn
    failure = nil
    authURL = nil
    work = Task {
      do {
        let stateJson: String
        if !key.isEmpty {
          stateJson = try await tailnetLoginWithAuthKey(
            controlUrl: controlURL, hostname: hostname, authKey: key, machineKey: machineKey
          )
          authKey = ""
        } else {
          let login = try await TailnetLogin.start(
            controlUrl: controlURL, hostname: hostname, machineKey: machineKey
          )
          activeLogin = login
          if let url = URL(string: login.authUrl()), !login.authUrl().isEmpty {
            authURL = url
            NSWorkspace.shared.open(url)
          }
          stateJson = try await login.waitAuthorized()
          clearPendingLogin()
          NSApp.activate()
        }
        stateItem.save(stateJson)
        try await startNode(stateJson)
      } catch is CancellationError, PinnaceError.Closed {
        clearPendingLogin()
        phase = .off
      } catch {
        log.error("Tailscale sign-in failed: \(String(describing: error), privacy: .public)")
        clearPendingLogin()
        failure = Issue(error)
        phase = .off
      }
    }
  }

  func signOut() {
    clearPendingLogin()
    watching?.cancel()
    watching = nil
    work?.cancel()
    work = nil
    stateItem.delete()
    onNodeChanged(nil)
    let previous = node
    node = nil
    failure = nil
    phase = .off
    previous?.close()
    Task { [previous] in await previous?.logout() }
  }

  private func clearPendingLogin() {
    activeLogin?.cancel()
    activeLogin = nil
    authURL = nil
  }

  private func loadOrCreateMachineKey() -> String {
    if let existing = machineItem.load(), !existing.isEmpty { return existing }
    let generated = tailnetGenerateMachineKey()
    machineItem.save(generated)
    return generated
  }

  private func resume(_ stateJson: String) async {
    do {
      try await startNode(stateJson)
    } catch is CancellationError {
      return
    } catch {
      log.error("Resuming Tailscale node failed: \(String(describing: error), privacy: .public)")
      // Tailscale won't have the saved node, or it can't be read: it is signed out, and unreadable state says nothing
      // the person can act on.
      if case .Tailnet(let problem)? = error as? PinnaceError {
        stateItem.delete()
        if case .badState = problem {
          phase = .off
          return
        }
      }
      failure = Issue(error)
      phase = .off
    }
  }

  private func startNode(_ stateJson: String) async throws {
    watching?.cancel()
    node?.close()
    let started = try await Tailnet.resume(stateJson: stateJson)
    node = started
    phase = .on(started.status())
    onNodeChanged(started)
    watching = Task { await watch(started, initialState: stateJson) }
  }

  private func watch(_ watched: Tailnet, initialState: String) async {
    var savedState = initialState
    while let current = await watched.nextStatus(), node === watched {
      phase = .on(current)
      if current.connected {
        failure = nil
      } else if let problem = current.problem {
        failure = .problem(problem)
      }
      let snapshot = watched.stateJson()
      if snapshot != savedState, !snapshot.isEmpty {
        savedState = snapshot
        stateItem.save(snapshot)
      }
    }
  }
}
