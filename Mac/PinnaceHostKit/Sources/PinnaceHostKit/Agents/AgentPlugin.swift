import Foundation
import IOKit.pwr_mgt
import PinnaceProtocol

/// What changed in a watched thread: its state now, and the items that changed (all of them when `reset`).
public struct ThreadUpdate: Sendable, Equatable {
  public var thread: AgentThread
  public var reset: Bool
  public var items: [AgentItem]

  public init(thread: AgentThread, reset: Bool, items: [AgentItem]) {
    self.thread = thread
    self.reset = reset
    self.items = items
  }
}

public enum AgentError: Error, CustomStringConvertible, Sendable {
  case pluginNotFound(String)
  case threadNotFound(String)
  case accessibilityRequired
  case appNotInstalled(String)
  /// The provider can't change this thread from Pinnace: a terminal or TUI session, or one another app owns.
  case readOnly
  /// The request was answered already, or its turn ended before the answer came.
  case requestGone
  /// A plugin couldn't do an action, said in English for the log and passed on as it is.
  case actionFailed(String)

  public var description: String {
    switch self {
    case .pluginNotFound(let provider): "No plugin for \(provider)"
    case .threadNotFound(let id): "No thread \(id)"
    case .accessibilityRequired: "Not trusted for Accessibility"
    case .appNotInstalled(let name): "\(name) isn't installed"
    case .readOnly: "The thread is read-only"
    case .requestGone: "The request is no longer waiting"
    case .actionFailed(let message): message
    }
  }

  /// The case a client words for the person.
  public var failure: Failure {
    switch self {
    case .pluginNotFound(let provider): .unknownProvider(provider: provider)
    case .threadNotFound: .threadNotFound
    case .accessibilityRequired: .accessibility
    case .appNotInstalled(let name): .appNotInstalled(app: name)
    case .readOnly: .readOnly
    case .requestGone: .requestGone
    case .actionFailed(let message): .other(detail: message)
    }
  }
}

/// An adapter for an AI coding agent (Codex, Claude Code). Operations a provider can't do throw `AgentError.readOnly`.
public protocol AgentPlugin: Sendable {
  /// Stable wire identifier, such as `"codex"` or `"claude"`.
  var provider: String { get }

  /// Whether the corresponding desktop app or CLI tool is installed on this host.
  var isInstalled: Bool { get }

  /// Fires when the thread list changes in ways no watch sees: a thread started, archived, or closed.
  var listChanges: AsyncStream<Void> { get }

  /// Lists recent threads ordered newest first.
  func threads() async throws -> [AgentThread]

  func models() async throws -> [AgentModel]

  /// Streams thread `id`: all of it first (`reset`), then the items that change along with its state.
  func watch(_ id: String) -> AsyncThrowingStream<ThreadUpdate, Error>

  /// The bytes of an image the thread's items name by `path`.
  func image(_ id: String, path: String) async throws -> Data

  func start(cwd: String?) async throws -> AgentThread
  func send(_ id: String, text: String, images: [Data], settings: AgentSettings) async throws
  func answer(_ id: String, request: String, decision: Decision, text: String?, answers: [[String]]) async throws
  func interrupt(_ id: String) async throws
  func rename(_ id: String, title: String) async throws
  func fork(_ id: String) async throws -> AgentThread
  func revert(_ id: String, beforeItem: String) async throws
  func compact(_ id: String) async throws
  func review(_ id: String, target: AgentReviewTarget) async throws -> AgentThread
  func input(_ id: String, item: String, text: String) async throws

  /// Called when the last client watching thread `id` stops, by `unwatch` or by disconnecting.
  func didFinishWatching(_ id: String) async
}

extension AgentPlugin {
  public var listChanges: AsyncStream<Void> { AsyncStream { $0.finish() } }
  public func models() async throws -> [AgentModel] { [] }
  public func start(cwd: String?) async throws -> AgentThread { throw AgentError.readOnly }
  public func send(_ id: String, text: String, images: [Data], settings: AgentSettings) async throws {
    throw AgentError.readOnly
  }
  public func answer(_ id: String, request: String, decision: Decision, text: String?, answers: [[String]]) async throws {
    throw AgentError.readOnly
  }
  public func interrupt(_ id: String) async throws { throw AgentError.readOnly }
  public func rename(_ id: String, title: String) async throws { throw AgentError.readOnly }
  public func fork(_ id: String) async throws -> AgentThread { throw AgentError.readOnly }
  public func revert(_ id: String, beforeItem: String) async throws { throw AgentError.readOnly }
  public func compact(_ id: String) async throws { throw AgentError.readOnly }
  public func review(_ id: String, target: AgentReviewTarget) async throws -> AgentThread { throw AgentError.readOnly }
  public func input(_ id: String, item: String, text: String) async throws { throw AgentError.readOnly }
  public func didFinishWatching(_ id: String) async {}
}

/// Multiplexes the `AgentPlugin`s across connected client sessions. It keeps the threads being watched live, so the list
/// shows what they are doing, and holds an idle-sleep assertion while any of them is running or waiting on the person.
public actor AgentHub {
  private let plugins: [String: any AgentPlugin]
  private let orderedProviders: [String]
  private var watches: [UUID: [String: (provider: String, id: String, task: Task<Void, Never>)]] = [:]
  /// The latest state of each watched thread, by `AgentThread.key`.
  private var live: [String: AgentThread] = [:]
  private var broadcasting: Task<Void, Never>?
  private var sender: (@Sendable (ControlResponse) -> Void)?
  private var sleepAssertion: IOPMAssertionID = 0

  public init() {
    self.init(plugins: [CodexPlugin(), ClaudePlugin()])
  }

  init(plugins: [any AgentPlugin]) {
    var map: [String: any AgentPlugin] = [:]
    for plugin in plugins {
      map[plugin.provider] = plugin
    }
    self.plugins = map
    self.orderedProviders = plugins.map(\.provider)
    for plugin in plugins {
      Task { [weak self] in
        for await _ in plugin.listChanges {
          await self?.scheduleBroadcast()
        }
      }
    }
  }

  /// Where the thread list goes when it changes outside a request for it.
  public func setSender(_ sender: @escaping @Sendable (ControlResponse) -> Void) {
    self.sender = sender
  }

  public func installedProviders() -> [String] {
    orderedProviders.filter { plugins[$0]?.isInstalled == true }
  }

  /// The threads of `provider`, or of every installed provider; a provider whose listing fails is reported in `failures`.
  public func threads(provider: String? = nil) async -> (threads: [AgentThread], failures: [String: Failure]) {
    let targets = if let provider {
      plugins[provider].map { [$0] } ?? []
    } else {
      orderedProviders.compactMap { plugins[$0] }
    }
    var listed: [AgentThread] = []
    var failures: [String: Failure] = [:]
    for plugin in targets where plugin.isInstalled {
      do {
        listed += try await plugin.threads()
      } catch {
        failures[plugin.provider] = Failure(error)
      }
    }
    let listedKeys = Set(listed.map(\.key))
    let unlisted = live.values.filter { !listedKeys.contains($0.key) }
    let threads = (listed.map { live[$0.key] ?? $0 } + unlisted)
      .filter { provider == nil || $0.provider == provider }
      .sorted { $0.updatedAt > $1.updatedAt }
    return (threads, failures)
  }

  public func plugin(_ provider: String) throws -> any AgentPlugin {
    guard let plugin = plugins[provider] else { throw AgentError.pluginNotFound(provider) }
    return plugin
  }

  /// The sessions watching at least one thread.
  public var watchingSessions: Set<UUID> { Set(watches.filter { !$0.value.isEmpty }.keys) }

  public func watch(
    sessionID: UUID, provider: String, id: String, send: @escaping @Sendable (ControlResponse) -> Void
  ) {
    let key = "\(provider):\(id)"
    watches[sessionID]?[key]?.task.cancel()
    guard let plugin = plugins[provider] else {
      send(.threadError(provider: provider, id: id, failure: .unknownProvider(provider: provider)))
      return
    }
    let stream = plugin.watch(id)
    let task = Task { [weak self] in
      do {
        for try await update in stream {
          guard !Task.isCancelled else { break }
          send(.threadUpdate(thread: update.thread, reset: update.reset, items: update.items))
          if let self {
            await self.noteThread(update.thread, key: key)
          }
        }
      } catch {
        if !Task.isCancelled {
          send(.threadError(provider: provider, id: id, failure: Failure(error)))
        }
      }
    }
    watches[sessionID, default: [:]][key] = (provider, id, task)
  }

  public func unwatch(sessionID: UUID, provider: String, id: String) async {
    let key = "\(provider):\(id)"
    watches[sessionID]?.removeValue(forKey: key)?.task.cancel()
    await finishIfUnwatched(key, provider: provider, id: id)
  }

  public func endSession(_ sessionID: UUID) async {
    for (key, watch) in watches.removeValue(forKey: sessionID) ?? [:] {
      watch.task.cancel()
      await finishIfUnwatched(key, provider: watch.provider, id: watch.id)
    }
  }

  private func noteThread(_ thread: AgentThread, key: String) {
    let previous = live[key]
    live[key] = thread
    updateSleepAssertion()
    // A running thread's items change all the time, and the thread list doesn't show them.
    guard !Self.listsAlike(previous, thread) else { return }
    scheduleBroadcast()
  }

  private func scheduleBroadcast() {
    guard broadcasting == nil else { return }
    broadcasting = Task { [weak self] in
      try? await Task.sleep(for: .milliseconds(80))
      await self?.broadcastList()
    }
  }

  private func broadcastList() async {
    broadcasting = nil
    sender?(.threads(threads: await threads().threads))
  }

  private static func listsAlike(_ previous: AgentThread?, _ thread: AgentThread) -> Bool {
    guard let previous else { return false }
    return previous.title == thread.title
      && previous.status.state == thread.status.state
      && previous.status.text == thread.status.text
      && previous.status.requests.map(\.id) == thread.status.requests.map(\.id)
  }

  private func finishIfUnwatched(_ key: String, provider: String, id: String) async {
    guard !watches.values.contains(where: { $0[key] != nil }) else { return }
    live.removeValue(forKey: key)
    updateSleepAssertion()
    await plugins[provider]?.didFinishWatching(id)
  }

  private func updateSleepAssertion() {
    let needsAwake = live.values.contains { $0.status.state.isActive }
    if needsAwake, sleepAssertion == 0 {
      IOPMAssertionCreateWithName(
        kIOPMAssertionTypePreventUserIdleSystemSleep as CFString,
        IOPMAssertionLevel(kIOPMAssertionLevelOn),
        "Pinnace Structured Task" as CFString,
        &sleepAssertion
      )
    } else if !needsAwake, sleepAssertion != 0 {
      IOPMAssertionRelease(sleepAssertion)
      sleepAssertion = 0
    }
  }
}
