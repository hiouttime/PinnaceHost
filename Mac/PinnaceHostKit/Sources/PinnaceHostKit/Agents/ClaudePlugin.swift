import Foundation
import PinnaceProtocol

/// Claude Code's threads: the transcripts under `~/.claude/projects`, and each live session's state from the registry in
/// `~/.claude/sessions` (spec 11). The Host writes a thread only while it holds the thread's terminal, or while no live
/// process has the session: Claude keeps no lock, so a second writer forks the transcript.
public struct ClaudePlugin: AgentPlugin {
  public let provider = "claude"
  private let root = FileManager.default.homeDirectoryForCurrentUser.appending(path: ".claude")
  private let terminals = ClaudeTerminals()
  private let hooks = ClaudeHooks()
  /// The newest threads a listing reads; each costs one read of its transcript's end.
  private static let listLimit = 60
  private static let listTail = 128 * 1024
  /// A watch reads further back than a listing, so the items it shows reach further.
  private static let watchTail = 4 * 1024 * 1024
  private static let pollInterval = Duration.milliseconds(300)
  /// Claude lists itself in the registry as it starts, and adds a status once its prompt takes keys. A folder it hasn't
  /// been trusted in waits at a prompt and never lists itself.
  private static let launchPolls = 80
  private static let launchPoll = Duration.milliseconds(250)

  private var projects: URL { root.appending(path: "projects") }

  public var isInstalled: Bool { FileManager.default.fileExists(atPath: projects.path) }

  public func threads() async throws -> [AgentThread] {
    let sessions = liveSessions()
    let held = await terminals.ids
    let requests = await openRequests(sessions)
    return try allTranscripts()
      .sorted { modified($0) > modified($1) }
      .prefix(Self.listLimit)
      .map { url in
        let loaded = try ClaudeTranscript.load(url, tail: Self.listTail)
        return agentThread(url, loaded.transcript, sessions: sessions, held: held, requests: requests)
      }
  }

  public func watch(_ id: String) -> AsyncThrowingStream<ThreadUpdate, Error> {
    let (stream, continuation) = AsyncThrowingStream.makeStream(of: ThreadUpdate.self, throwing: Error.self)
    let task = Task {
      do {
        try await follow(id, continuation)
        continuation.finish()
      } catch {
        continuation.finish(throwing: error)
      }
    }
    continuation.onTermination = { _ in task.cancel() }
    return stream
  }

  /// An image is named `<message uuid>#<index among the message's pictures>`, its bytes base64 in the transcript. Pictures
  /// include those inside tool results.
  public func image(_ id: String, path: String) async throws -> Data {
    let parts = path.components(separatedBy: "#")
    guard parts.count == 2, let index = Int(parts[1]) else {
      throw AgentError.actionFailed("That image isn't in the thread")
    }
    let data = try Data(contentsOf: transcriptURL(id))
    let record = data.split(separator: UInt8(ascii: "\n"))
      .first { $0.range(of: Data("\"uuid\":\"\(parts[0])\"".utf8)) != nil }
      .flatMap { try? JSONDecoder().decode(JSON.self, from: Data($0)) }
    let pictures = ClaudeTranscript.pictures(parts[0], record?["message"]?["content"]?.list ?? [])
    guard pictures.indices.contains(index), let encoded = pictures[index].image["source"]?["data"]?.text,
      let bytes = Data(base64Encoded: encoded)
    else {
      throw AgentError.actionFailed("That image isn't in the thread")
    }
    return bytes
  }

  /// Starts `claude` on a new session id in `cwd` (home when nil). The transcript appears with the first prompt.
  public func start(cwd: String?) async throws -> AgentThread {
    let id = UUID().uuidString.lowercased()
    let folder = cwd ?? NSHomeDirectory()
    try await launch(id, folder: folder, claudeArguments: ["--session-id", id])
    return AgentThread(
      provider: provider, id: id, title: "", cwd: folder, updatedAt: Int64(Date.now.timeIntervalSince1970),
      appPath: nil, readOnly: false, settings: AgentSettings(), status: AgentStatus(state: .idle, requests: [])
    )
  }

  /// Types the prompt into the thread's terminal, resuming the session first when the Host doesn't hold it. Multi-line
  /// text goes in as a paste, so Claude keeps its line breaks and the final Enter sends it.
  public func send(_ id: String, text: String, images: [Data], settings: AgentSettings) async throws {
    guard images.isEmpty else { throw AgentError.actionFailed("Claude can't take pictures from Pinnace yet") }
    let held = await terminals.ids
    if !held.contains(id) { try await resume(id) }
    let body = text.contains("\n") ? "\u{1b}[200~\(text)\u{1b}[201~" : text
    try await terminals.type(body + "\r", into: id)
  }

  /// Esc stops Claude's turn. Only a terminal the Host holds can be stopped; other sessions are someone else's to stop.
  public func interrupt(_ id: String) async throws {
    let held = await terminals.ids
    guard held.contains(id) else { return }
    try await terminals.type("\u{1b}", into: id)
  }

  /// Answers a permission prompt the Host holds. Claude's dialog stays up in the terminal, and whichever answers first wins.
  public func answer(_ id: String, request: String, decision: Decision, text: String?, answers: [[String]]) async throws {
    try await hooks.answer(id, request: request, decision: decision, text: text, answers: answers)
  }

  /// Makes the Host the writer of a session no live process has, by resuming it in its own folder.
  private func resume(_ id: String) async throws {
    guard liveSessions()[id] == nil else { throw AgentError.readOnly }
    let url = try transcriptURL(id)
    let folder = try ClaudeTranscript.load(url, tail: Self.listTail).transcript.cwd
    guard let folder else { throw AgentError.actionFailed("This session doesn't say which folder it ran in") }
    try await launch(id, folder: folder, claudeArguments: ["--resume", id])
  }

  /// Runs `claude` on the terminal, and returns once its prompt takes keys. Before its registry entry has a status, a
  /// resumed Claude takes the text but drops the Enter.
  private func launch(_ id: String, folder: String, claudeArguments: [String]) async throws {
    let settings = try await hooks.settings()
    try await terminals.spawn(id, folder: folder, claudeArguments: claudeArguments + ["--settings", settings])
    for _ in 0..<Self.launchPolls {
      if liveSessions()[id]?.ready == true { return }
      try await Task.sleep(for: Self.launchPoll)
    }
    await terminals.stop(id)
    throw AgentError.actionFailed("Claude didn't start in \(folder). If it asks to trust the folder, run `claude` there once.")
  }

  /// Sends the thread as its transcript stands, then each change as Claude appends it, until the watch is cancelled.
  /// A session the Host has just started has no transcript until its first prompt, so the watch waits for one.
  private func follow(_ id: String, _ continuation: AsyncThrowingStream<ThreadUpdate, Error>.Continuation) async throws {
    var found = try findTranscript(id)
    while found == nil, await terminals.ids.contains(id) {
      try await Task.sleep(for: Self.pollInterval)
      found = try findTranscript(id)
    }
    guard let url = found else { throw AgentError.threadNotFound(id) }
    let loaded = try ClaudeTranscript.load(url, tail: Self.watchTail)
    var transcript = loaded.transcript
    var offset = loaded.offset
    var held = await terminals.ids
    let initialSessions = liveSessions()
    var thread = agentThread(
      url, transcript, sessions: initialSessions, held: held, requests: await openRequests(initialSessions)
    )
    continuation.yield(ThreadUpdate(thread: thread, reset: true, items: transcript.items))
    _ = transcript.takeChanged()
    while true {
      try await Task.sleep(for: Self.pollInterval)
      let grown = try ClaudeTranscript.read(url, from: offset)
      grown.records.forEach { transcript.absorb($0) }
      offset = grown.offset
      held = await terminals.ids
      let sessions = liveSessions()
      let requests = await openRequests(sessions)
      let next = agentThread(url, transcript, sessions: sessions, held: held, requests: requests)
      let items = transcript.takeChanged()
      guard next != thread || !items.isEmpty else { continue }
      thread = next
      continuation.yield(ThreadUpdate(thread: thread, reset: false, items: items))
    }
  }

  private func transcriptURL(_ id: String) throws -> URL {
    guard let url = try findTranscript(id) else { throw AgentError.threadNotFound(id) }
    return url
  }

  private func findTranscript(_ id: String) throws -> URL? {
    try allTranscripts().first { $0.deletingPathExtension().lastPathComponent == id }
  }

  /// Every top-level transcript. Subagent transcripts sit one folder deeper and are left out.
  private func allTranscripts() throws -> [URL] {
    let folders = try FileManager.default.contentsOfDirectory(at: projects, includingPropertiesForKeys: nil)
    return folders
      .flatMap { (try? FileManager.default.contentsOfDirectory(at: $0, includingPropertiesForKeys: nil)) ?? [] }
      .filter { $0.pathExtension == "jsonl" }
  }

  private func modified(_ url: URL) -> Date {
    (try? url.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate) ?? .distantPast
  }

  /// A thread is running or waiting only while its session is alive; a finished one is done. It is writable when the Host
  /// holds its terminal, or when no live process has it.
  private func agentThread(
    _ url: URL, _ transcript: ClaudeTranscript, sessions: [String: LiveState], held: Set<String>,
    requests: [String: [AgentRequest]]
  ) -> AgentThread {
    let id = url.deletingPathExtension().lastPathComponent
    let live = sessions[id]
    let state = live?.state ?? .done
    return AgentThread(
      provider: provider, id: id, title: transcript.title, cwd: transcript.cwd,
      updatedAt: Int64(modified(url).timeIntervalSince1970), appPath: nil, readOnly: !(held.contains(id) || live == nil),
      settings: AgentSettings(model: transcript.model),
      status: AgentStatus(
        state: state, current: state == .running ? transcript.current : nil, text: live?.text,
        requests: requests[id] ?? [], usage: transcript.usage
      )
    )
  }

  /// The permission prompts the Host holds. A session the registry no longer shows waiting has settled its prompt at the
  /// terminal, so those are released before the prompts are listed.
  private func openRequests(_ sessions: [String: LiveState]) async -> [String: [AgentRequest]] {
    await hooks.settle(Set(sessions.filter { $0.value.state == .waiting }.keys))
    return await hooks.pending()
  }

  private func liveSessions() -> [String: LiveState] {
    let directory = root.appending(path: "sessions")
    let files = (try? FileManager.default.contentsOfDirectory(at: directory, includingPropertiesForKeys: nil)) ?? []
    let entries = files
      .filter { $0.pathExtension == "json" }
      .compactMap { file -> (String, LiveState)? in
        guard let session = try? JSONDecoder().decode(JSON.self, from: Data(contentsOf: file)) else { return nil }
        guard let id = session["sessionId"]?.text, let live = liveState(session) else { return nil }
        return (id, live)
      }
    return Dictionary(entries, uniquingKeysWith: { _, latest in latest })
  }

  /// The state of a registry entry whose process is still running, or nil once it has exited.
  private func liveState(_ session: JSON) -> LiveState? {
    guard let pid = session["pid"]?.number, kill(pid_t(pid), 0) == 0 else { return nil }
    let ready = session["status"] != nil
    if let waiting = session["waitingFor"]?.text { return LiveState(state: .waiting, text: waiting, ready: ready) }
    return LiveState(state: session["status"]?.text == "busy" ? .running : .done, text: nil, ready: ready)
  }
}

private struct LiveState: Sendable {
  let state: ThreadState
  let text: String?
  /// Whether Claude's prompt takes keys yet.
  let ready: Bool
}
