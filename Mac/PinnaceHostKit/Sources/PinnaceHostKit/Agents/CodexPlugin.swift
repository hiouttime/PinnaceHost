import AppKit
import Foundation
import OSLog
import PinnaceProtocol

private let log = Logger.host("CodexPlugin")

/// Codex threads, through the Codex app-server that the `codex` CLI, the ChatGPT app and Pinnace share. Watching a thread
/// resumes it, so its turns stream in as they run. A thread the ChatGPT app holds is followed from its rollout file,
/// read-only, until Pinnace sends to it; then Pinnace takes it, and gives it back once nothing watches it.
public actor CodexPlugin: AgentPlugin {
  public nonisolated let provider = "codex"
  public nonisolated let listChanges: AsyncStream<Void>

  private static let appPath = NSWorkspace.shared.urlForApplication(withBundleIdentifier: CodexDesktop.bundleID)?.path
  /// Unloads a thread as soon as nothing subscribes to it, so the ChatGPT app can take it back.
  private static let unloadAtOnce: JSON = ["thread_unload_delay_secs": 0]
  private static let historyTurns = 40
  private static let listEvents: Set<String> = [
    "thread/started", "thread/archived", "thread/unarchived", "thread/deleted", "thread/closed", "thread/name/updated",
  ]

  private let listContinuation: AsyncStream<Void>.Continuation
  private let server: CodexAppServer
  private var watches: [String: ThreadWatch] = [:]
  /// Threads Pinnace has sent to, which the ChatGPT app gets back when they are unwatched.
  private var written: Set<String> = []
  /// Threads Pinnace took from the ChatGPT app.
  private var taken: Set<String> = []

  public nonisolated var isInstalled: Bool { CodexAppServer.cli != nil }

  public init() {
    self.init(server: CodexAppServer())
  }

  init(server: CodexAppServer) {
    self.server = server
    (listChanges, listContinuation) = AsyncStream.makeStream()
    Task { [weak self] in
      for await incoming in server.incoming {
        await self?.handle(incoming)
      }
    }
  }

  public func threads() async throws -> [AgentThread] {
    try await allThreads().map { thread in
      agentThread(thread, settings: AgentSettings(model: thread.model, effort: thread.reasoningEffort))
    }
  }

  public func models() async throws -> [AgentModel] {
    let page = try await server.call("model/list", ["limit": 100], as: Page<CodexModel>.self)
    return page.data.filter { !$0.hidden }.map { model in
      AgentModel(
        id: model.model, name: model.displayName, detail: model.description, isDefault: model.isDefault,
        efforts: model.supportedReasoningEfforts.map(\.reasoningEffort), defaultEffort: model.defaultReasoningEffort,
        tiers: (model.serviceTiers ?? []).map { AgentTier(id: $0.id, name: $0.name, detail: $0.description) },
        defaultTier: model.defaultServiceTier
      )
    }
  }

  public nonisolated func watch(_ id: String) -> AsyncThrowingStream<ThreadUpdate, Error> {
    let (stream, continuation) = AsyncThrowingStream.makeStream(of: ThreadUpdate.self, throwing: Error.self)
    let token = UUID()
    continuation.onTermination = { _ in
      Task { await self.detach(id, token) }
    }
    Task { await self.attach(id, token, continuation) }
    return stream
  }

  public func image(_ id: String, path: String) async throws -> Data {
    guard watches[id]?.items.contains(where: { $0.images.contains(path) }) == true else {
      throw AgentError.actionFailed("That image isn't in the thread")
    }
    return try Data(contentsOf: URL(filePath: path))
  }

  public func start(cwd: String?) async throws -> AgentThread {
    let session = try await server.call(
      "thread/start", ["cwd": cwd.map { JSON.string($0) } ?? .null, "config": Self.unloadAtOnce],
      as: ThreadSession.self
    )
    return agentThread(session.thread, settings: session.settings)
  }

  public func send(_ id: String, text: String, images: [Data], settings: AgentSettings) async throws {
    try await claim(id)
    written.insert(id)
    let content = Self.input(text, images: images)
    guard let turnID = watches[id]?.turnID else {
      let params = Self.overrides(settings).merging(["threadId": .string(id), "input": content]) { $1 }
      try await server.call("turn/start", .object(params))
      return
    }
    try await steer(id, turn: turnID, content)
  }

  public func answer(_ id: String, request: String, decision: Decision, text: String?, answers: [[String]]) async throws {
    guard let watch = watches[id], let held = watch.requests.first(where: { $0.request.id == request }) else {
      throw AgentError.requestGone
    }
    let result = try response(held.ask, decision, answers: answers)
    try await server.respond(to: held.daemonID, result)
    watch.drop(request)
    scheduleFlush(id)
    guard let text, !text.isEmpty else { return }
    guard let turnID = watch.turnID else {
      throw AgentError.actionFailed("The turn ended before the reply could reach it")
    }
    try await steer(id, turn: turnID, Self.input(text, images: []))
  }

  public func interrupt(_ id: String) async throws {
    guard let turnID = watches[id]?.turnID else { return }
    try await server.call("turn/interrupt", ["threadId": .string(id), "turnId": .string(turnID)])
  }

  public func rename(_ id: String, title: String) async throws {
    try await server.call("thread/name/set", ["threadId": .string(id), "name": .string(title)])
  }

  public func fork(_ id: String) async throws -> AgentThread {
    let session = try await server.call("thread/fork", ["threadId": .string(id)], as: ThreadSession.self)
    return agentThread(session.thread, settings: session.settings)
  }

  public func revert(_ id: String, beforeItem: String) async throws {
    guard let turnID = watches[id]?.turnOf[beforeItem] else {
      throw AgentError.actionFailed("That item isn't in the thread")
    }
    try await server.call("thread/revert", ["threadId": .string(id), "beforeTurnId": .string(turnID)])
  }

  public func compact(_ id: String) async throws {
    try await server.call("thread/compact/start", ["threadId": .string(id)])
  }

  public func review(_ id: String, target: AgentReviewTarget) async throws -> AgentThread {
    let text = JSON.string(target.text ?? "")
    let spec: JSON = switch target.kind {
    case .uncommitted: ["type": "uncommittedChanges"]
    case .branch: ["type": "baseBranch", "branch": text]
    case .commit: ["type": "commit", "sha": text]
    case .custom: ["type": "custom", "instructions": text]
    }
    let started = try await server.call(
      "review/start", ["threadId": .string(id), "target": spec], as: ReviewStarted.self
    )
    let session = try await server.call(
      "thread/read", ["threadId": .string(started.reviewThreadId)], as: ThreadSession.self
    )
    return agentThread(session.thread, settings: session.settings)
  }

  public func input(_ id: String, item: String, text: String) async throws {
    guard let process = watches[id]?.processes[item] else {
      throw AgentError.actionFailed("That command isn't running")
    }
    try await server.call(
      "command/exec/write",
      ["processId": .string(process), "deltaBase64": .string(Data(text.utf8).base64EncodedString())]
    )
  }

  public func didFinishWatching(_ id: String) async {
    guard let watch = watches.removeValue(forKey: id) else { return }
    let followed = watch.follower != nil
    watch.stop()
    guard !followed else { return }
    _ = try? await server.call("thread/unsubscribe", ["threadId": .string(id)])
    let wasTaken = taken.remove(id) != nil
    guard written.remove(id) != nil || wasTaken, CodexDesktop.isRunning else { return }
    Task { await handBack(id, wasTaken: wasTaken) }
  }

  private func detach(_ id: String, _ token: UUID) {
    watches[id]?.continuations.removeValue(forKey: token)
  }

  private func attach(
    _ id: String, _ token: UUID, _ continuation: AsyncThrowingStream<ThreadUpdate, Error>.Continuation
  ) {
    if let watch = watches[id] {
      watch.continuations[token] = continuation
      if watch.isLoaded { continuation.yield(watch.snapshot()) }
      return
    }
    let placeholder = AgentThread(
      provider: provider, id: id, title: "", cwd: nil, updatedAt: 0, appPath: Self.appPath, readOnly: false,
      settings: AgentSettings(), status: AgentStatus(state: .idle, requests: [])
    )
    let watch = ThreadWatch(thread: placeholder)
    watch.continuations[token] = continuation
    watches[id] = watch
    Task { await load(id) }
  }

  /// Shows a thread's history, then follows its changes. A thread that won't resume is followed from its rollout file.
  private func load(_ id: String) async {
    do {
      let (session, follower) = try await subscribe(id)
      let history = try await turns(of: id)
      guard let watch = watches[id] else {
        follower?.cancel()
        return
      }
      watch.thread = agentThread(session.thread, settings: session.settings)
      watch.daemon = session.thread.status
      watch.follower = follower
      watch.load(history)
      let update = watch.snapshot()
      for continuation in watch.continuations.values { continuation.yield(update) }
    } catch {
      fail(id, error: error)
    }
  }

  private func subscribe(_ id: String) async throws -> (session: ThreadSession, follower: DispatchSourceFileSystemObject?) {
    guard let resumed = try? await resume(id) else {
      let read = try await server.call("thread/read", ["threadId": .string(id)], as: ThreadSession.self)
      return (read, follow(read.thread))
    }
    return (resumed, nil)
  }

  private func resume(_ id: String) async throws -> ThreadSession {
    try await server.call(
      "thread/resume", ["threadId": .string(id), "excludeTurns": true, "config": Self.unloadAtOnce],
      as: ThreadSession.self
    )
  }

  /// Makes the thread Pinnace's to send to: resumed here, or taken from the ChatGPT app when the app holds it.
  private func claim(_ id: String) async throws {
    if let watch = watches[id], watch.isLoaded, watch.follower == nil { return }
    do {
      _ = try await resume(id)
    } catch where CodexDesktop.isRunning {
      try await take(id)
    }
    watches[id]?.follower?.cancel()
    watches[id]?.follower = nil
  }

  private func take(_ id: String) async throws {
    guard watches[id]?.turnID == nil else {
      throw AgentError.actionFailed("The ChatGPT app is still working in this thread")
    }
    let title = try await title(of: id)
    try await CodexDesktop.release(id, title: title)
    taken.insert(id)
    for _ in 0..<25 {
      try await Task.sleep(for: .milliseconds(200))
      _ = try? await server.call("thread/unarchive", ["threadId": .string(id)])
      if (try? await resume(id)) != nil { return }
    }
    throw AgentError.actionFailed("The ChatGPT app didn't let go of the thread")
  }

  private func title(of id: String) async throws -> String {
    try await server.call("thread/read", ["threadId": .string(id)], as: ThreadSession.self).thread.title
  }

  private func steer(_ id: String, turn: String, _ input: JSON) async throws {
    try await server.call("turn/steer", ["threadId": .string(id), "expectedTurnId": .string(turn), "input": input])
  }

  /// The threads of every page, newest first; a thread that changed between pages is listed once, as its latest.
  private func allThreads() async throws -> [CodexThread] {
    var listed: [CodexThread] = []
    var cursor: String?
    var pages = 0
    repeat {
      let page = try await server.call(
        "thread/list", ["limit": 60, "sortKey": "updated_at", "cursor": cursor.map { JSON.string($0) } ?? .null],
        as: Page<CodexThread>.self
      )
      listed += page.data
      cursor = page.nextCursor
      pages += 1
    } while cursor != nil && pages < 10
    let latest = Dictionary(listed.map { ($0.id, $0) }, uniquingKeysWith: { $0.updatedAt >= $1.updatedAt ? $0 : $1 })
    return latest.values.sorted { $0.updatedAt > $1.updatedAt }
  }

  private func turns(of id: String) async throws -> [Turn] {
    let page = try await server.call(
      "thread/turns/list",
      ["threadId": .string(id), "itemsView": "full", "limit": .int(Self.historyTurns), "sortDirection": "desc"],
      as: Page<Turn>.self
    )
    return page.data
  }

  /// Follows a thread's rollout file, which the ChatGPT app writes while it runs the thread.
  private func follow(_ thread: CodexThread) -> DispatchSourceFileSystemObject? {
    guard let path = thread.path else { return nil }
    let descriptor = open(path, O_EVTONLY)
    guard descriptor >= 0 else { return nil }
    let source = DispatchSource.makeFileSystemObjectSource(fileDescriptor: descriptor, eventMask: [.write, .extend])
    let id = thread.id
    source.setEventHandler { [weak self] in
      Task { await self?.scheduleRefresh(id) }
    }
    source.setCancelHandler { close(descriptor) }
    source.resume()
    return source
  }

  private func scheduleRefresh(_ id: String) {
    guard let watch = watches[id], watch.refreshing == nil else { return }
    watch.refreshing = Task {
      try? await Task.sleep(for: .milliseconds(150))
      guard !Task.isCancelled else { return }
      await refresh(id)
    }
  }

  private func refresh(_ id: String) async {
    guard let watch = watches[id] else { return }
    watch.refreshing = nil
    guard watch.isLoaded, let history = try? await turns(of: id) else { return }
    watch.absorb(history)
    scheduleFlush(id)
  }

  /// Sends the changes to the thread's watchers, once they stop arriving for a moment.
  private func scheduleFlush(_ id: String) {
    guard let watch = watches[id], watch.isLoaded, watch.flushing == nil else { return }
    watch.flushing = Task {
      try? await Task.sleep(for: .milliseconds(300))
      guard !Task.isCancelled else { return }
      flush(id)
    }
  }

  private func flush(_ id: String) {
    guard let watch = watches[id] else { return }
    watch.flushing = nil
    guard let update = watch.takeUpdate() else { return }
    for continuation in watch.continuations.values { continuation.yield(update) }
  }

  /// Loads the thread again from the app-server, after its connection dropped or its history changed under it.
  private func reload(_ id: String) {
    guard let watch = watches[id] else { return }
    watch.stop()
    watch.reset()
    Task { await load(id) }
  }

  private func fail(_ id: String, error: Error) {
    guard let watch = watches.removeValue(forKey: id) else { return }
    watch.stop()
    watch.reset()
    for continuation in watch.continuations.values { continuation.finish(throwing: error) }
  }

  private func handle(_ incoming: CodexAppServer.Incoming) async {
    switch incoming {
    case .dropped:
      for id in watches.keys { reload(id) }
    case .notification(let method, let message):
      notify(method, message)
    case .request(let daemonID, let method, let message):
      await serverRequest(daemonID, method, message)
    }
  }

  private func notify(_ method: String, _ message: Data) {
    guard let event = try? JSONDecoder().decode(Params<Event>.self, from: message).params else {
      log.error("Couldn't read \(method, privacy: .public)")
      return
    }
    if Self.listEvents.contains(method) { listContinuation.yield(()) }
    guard let threadID = event.threadId else { return }
    if method == "thread/reverted" {
      reload(threadID)
      return
    }
    guard let watch = watches[threadID] else { return }
    watch.apply(method, event)
    scheduleFlush(threadID)
  }

  /// Answers the requests the app-server makes that Pinnace can't act on at once, and holds the rest for the person.
  private func serverRequest(_ daemonID: RequestID, _ method: String, _ message: Data) async {
    switch method {
    case "item/tool/call":
      try? await server.respond(
        to: daemonID, ["success": false, "contentItems": [["type": "inputText", "text": "Pinnace has no such tool."]]]
      )
    case "account/chatgptAuthTokens/refresh", "attestation/generate":
      try? await server.reject(to: daemonID, code: -32603, message: "Pinnace can't provide this")
    default:
      await hold(daemonID, method, message)
    }
  }

  private func hold(_ daemonID: RequestID, _ method: String, _ message: Data) async {
    let held = try? heldRequest(
      daemonID, method: method, message: message, hostID: UUID().uuidString,
      files: { threadID, itemID in self.watches[threadID]?.files(of: itemID) ?? [] }
    )
    guard let held, let watch = watches[held.threadID] else {
      try? await server.reject(to: daemonID, code: -32603, message: "Pinnace can't answer this request")
      return
    }
    watch.hold(held)
    if let deadline = held.request.deadline {
      watch.expiries[held.request.id] = Task { [weak self] in
        try? await Task.sleep(for: .milliseconds(max(0, deadline - Int64(Date.now.timeIntervalSince1970 * 1000))))
        guard !Task.isCancelled else { return }
        await self?.expire(held.request.id, of: held.threadID)
      }
    }
    scheduleFlush(held.threadID)
  }

  private func expire(_ requestID: String, of threadID: String) {
    watches[threadID]?.drop(requestID)
    scheduleFlush(threadID)
  }

  private func handBack(_ id: String, wasTaken: Bool) async {
    try? await Task.sleep(for: .seconds(1))
    guard watches[id] == nil else { return }
    do {
      if wasTaken {
        let title = try await title(of: id)
        try await server.call("thread/archive", ["threadId": .string(id)])
        try await CodexDesktop.takeBack(id, title: title)
      } else {
        try await CodexDesktop.open("codex://threads/\(id)")
      }
    } catch {
      log.error("Couldn't give \(id, privacy: .public) back to the ChatGPT app: \(error)")
    }
  }

  private func agentThread(_ thread: CodexThread, settings: AgentSettings) -> AgentThread {
    AgentThread(
      provider: provider, id: thread.id, title: String(thread.title.prefix { !$0.isNewline }), cwd: thread.cwd,
      updatedAt: thread.updatedAt, appPath: Self.appPath, readOnly: false, settings: settings,
      status: AgentStatus(state: thread.status.state, requests: [])
    )
  }

  /// The settings a turn starts with. A turn that is already running takes none: they wait for the next turn.
  private static func overrides(_ settings: AgentSettings) -> [String: JSON] {
    [
      "model": settings.model.map { JSON.string($0) },
      "effort": settings.effort.map { JSON.string($0) },
      "serviceTier": settings.tier.map { JSON.string($0) },
      "approvalPolicy": settings.approval.map { JSON.string($0.codexName) },
    ].compactMapValues { $0 }
  }

  /// The input of a turn: its text, then each image as a data URL.
  private static func input(_ text: String, images: [Data]) -> JSON {
    let textItems = text.isEmpty ? [] : [JSON.object(["type": "text", "text": .string(text)])]
    let imageItems = images.map { image in
      JSON.object(["type": "image", "url": .string("data:image/jpeg;base64," + image.base64EncodedString())])
    }
    return .array(textItems + imageItems)
  }
}

private extension CodexStatus {
  var state: ThreadState {
    switch type {
    case "systemError": .failed
    case "active": waiting ? .waiting : .running
    case "idle": .done
    default: .idle
    }
  }
}

/// A thread as the app-server describes it, which lists and reads return.
private struct CodexThread: Decodable, Sendable {
  let id: String
  let name: String?
  let preview: String
  let cwd: String
  let updatedAt: Int64
  let status: CodexStatus
  let path: String?
  let model: String?
  let reasoningEffort: String?

  var title: String { name ?? preview }
}

/// A thread with the settings it runs under, as resuming, reading, starting and forking return it.
private struct ThreadSession: Decodable, Sendable {
  let thread: CodexThread
  let model: String?
  let reasoningEffort: String?
  let serviceTier: String?
  let approvalPolicy: JSON?

  var settings: AgentSettings {
    AgentSettings(
      model: model ?? thread.model, effort: reasoningEffort ?? thread.reasoningEffort, tier: serviceTier,
      approval: Approval(policy: approvalPolicy)
    )
  }
}

private struct Page<Element: Decodable & Sendable>: Decodable, Sendable {
  let data: [Element]
  let nextCursor: String?
}

private struct CodexModel: Decodable, Sendable {
  struct Effort: Decodable, Sendable {
    let reasoningEffort: String
  }

  struct Tier: Decodable, Sendable {
    let id: String
    let name: String
    let description: String
  }

  let model: String
  let displayName: String
  let description: String
  let hidden: Bool
  let isDefault: Bool
  let defaultReasoningEffort: String
  let supportedReasoningEfforts: [Effort]
  let serviceTiers: [Tier]?
  let defaultServiceTier: String?
}

private struct ReviewStarted: Decodable, Sendable {
  let reviewThreadId: String
}
