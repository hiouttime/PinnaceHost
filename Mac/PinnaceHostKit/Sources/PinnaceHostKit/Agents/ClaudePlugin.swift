import Foundation
import PinnaceProtocol

/// Claude Code's threads: the transcripts under `~/.claude/projects`, and each live session's state from the registry in
/// `~/.claude/sessions` (spec 11). Claude keeps no lock, and a second writer forks the transcript, so the Host writes a
/// session only through its own Claude: started once no other Claude could write the session (`take`), and kept while it
/// is the only writer and a client watches the session (`keep`).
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
  /// How long the desktop app's Claude gets to exit once asked to.
  private static let releasePolls = 50
  private static let releasePoll = Duration.milliseconds(100)
  private static let keepPoll = Duration.milliseconds(500)

  private var projects: URL { root.appending(path: "projects") }

  public var isInstalled: Bool { FileManager.default.fileExists(atPath: projects.path) }

  public func threads() async throws -> [AgentThread] {
    let sessions = liveSessions()
    let held = await terminals.pids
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
    try await launch(id, folder: folder, mode: nil, claudeArguments: ["--session-id", id])
    return AgentThread(
      provider: provider, id: id, title: "", cwd: folder, updatedAt: Int64(Date.now.timeIntervalSince1970),
      appPath: nil, readOnly: false, settings: AgentSettings(), status: AgentStatus(state: .idle, requests: [])
    )
  }

  /// Types the prompt into the thread's terminal, taking the session first when the Host doesn't hold it, in the
  /// permission mode the prompt asks for. The text goes in as a paste and the Enter after it sends it: typed out, a long
  /// line comes in so fast that Claude takes it for a paste and the Enter for a line break, and a multi-line one keeps its
  /// line breaks this way.
  public func send(_ id: String, text: String, images: [Data], settings: AgentSettings) async throws {
    guard images.isEmpty else { throw AgentError.actionFailed("Claude can't take pictures from Pinnace yet") }
    if let mode = settings.permissionMode { try await restart(id, in: mode) }
    if await terminals.pids[id] == nil { try await take(id, mode: settings.permissionMode) }
    try await terminals.type("\u{1b}[200~\(text)\u{1b}[201~\r", into: id)
  }

  /// Esc stops Claude's turn. Only a terminal the Host holds can be stopped; other sessions are someone else's to stop.
  public func interrupt(_ id: String) async throws {
    guard await terminals.pids[id] != nil else { return }
    try await terminals.type("\u{1b}", into: id)
  }

  /// Answers a permission prompt the Host holds. Claude's dialog stays up in the terminal, and whichever answers first wins.
  public func answer(_ id: String, request: String, decision: Decision, text: String?, answers: [[String]]) async throws {
    try await hooks.answer(id, request: request, decision: decision, text: text, answers: answers)
  }

  /// Gives the session back once the Host's Claude is idle (`keep`), so the desktop app or a terminal goes on from the
  /// whole transcript.
  public func didFinishWatching(_ id: String) async {
    await terminals.setWatched(id, false)
  }

  /// Makes the Host the session's writer, by resuming it in its own folder. The desktop app's idle Claude gives the
  /// session up: the desktop takes an idle exit quietly, and starts the session again from the transcript when it's next
  /// shown. A Claude at work, or one in someone's terminal, keeps the session. Without a `mode`, Claude goes on in the
  /// session's own.
  private func take(_ id: String, mode: PermissionMode?) async throws {
    let others = liveSessions()[id] ?? []
    guard others.allSatisfy(\.releasable) else { throw AgentError.readOnly }
    others.forEach { kill($0.pid, SIGTERM) }
    for _ in 0..<Self.releasePolls {
      guard others.contains(where: \.isAlive) else { break }
      try await Task.sleep(for: Self.releasePoll)
    }
    guard !others.contains(where: \.isAlive) else { throw AgentError.actionFailed("Claude desktop kept the session") }
    let url = try transcriptURL(id)
    let folder = try ClaudeTranscript.load(url, tail: Self.listTail).transcript.cwd
    guard let folder else { throw AgentError.actionFailed("This session doesn't say which folder it ran in") }
    try await launch(id, folder: folder, mode: mode, claudeArguments: ["--resume", id])
  }

  /// Claude takes a permission mode only as it starts, so the Host's Claude is started again when the prompt asks for
  /// another mode. Only between turns: a prompt that comes during a turn is steered into it, and the mode waits for the
  /// next one. A session with no prompt yet has no transcript to resume, so it starts again on its id.
  private func restart(_ id: String, in mode: PermissionMode) async throws {
    guard let pid = await terminals.pids[id], let launched = await terminals.launch(of: id),
      liveSessions()[id]?.first(where: { $0.pid == pid })?.state == .done
    else { return }
    let url = try findTranscript(id)
    let current = try url.flatMap { try ClaudeTranscript.load($0, tail: Self.listTail).transcript.permissionMode }
    guard (current ?? launched.mode) != mode else { return }
    await terminals.stop(id)
    for _ in 0..<Self.releasePolls {
      guard await terminals.pids[id] != nil else { break }
      try await Task.sleep(for: Self.releasePoll)
    }
    guard await terminals.pids[id] == nil else { throw AgentError.actionFailed("Claude didn't stop to change its mode") }
    let resume = [url == nil ? "--session-id" : "--resume", id]
    try await launch(id, folder: launched.folder, mode: mode, claudeArguments: resume)
  }

  /// Runs `claude` on the terminal, and returns once its prompt takes keys. Before its registry entry has a status, a
  /// resumed Claude takes the text but drops the Enter.
  private func launch(_ id: String, folder: String, mode: PermissionMode?, claudeArguments: [String]) async throws {
    let settings = try await hooks.settings()
    let pid = try await terminals.spawn(
      id, folder: folder, mode: mode,
      claudeArguments: claudeArguments + (mode.map { ["--permission-mode", $0.claudeName] } ?? []) + ["--settings", settings]
    )
    for _ in 0..<Self.launchPolls {
      if liveSessions()[id]?.contains(where: { $0.pid == pid && $0.ready }) == true {
        Task { await keep(id, pid: pid) }
        return
      }
      try await Task.sleep(for: Self.launchPoll)
    }
    await terminals.stop(id)
    throw AgentError.actionFailed("Claude didn't start in \(folder). If it asks to trust the folder, run `claude` there once.")
  }

  /// Watches the Host's Claude until it exits. Between turns it lets the session go once no client watches it, or once
  /// another Claude works on it or has it in a terminal, whose writes the Host's copy of the transcript would miss. And
  /// the desktop app's idle Claude that started before the Host's last turn ended has an old copy too, so it's asked to
  /// exit; the desktop starts it again from the transcript when it's next shown. One still starting has read the
  /// transcript already, so the Host waits for it to settle rather than leave it a copy that's out of date.
  private func keep(_ id: String, pid: pid_t) async {
    var working = false
    var worked = Date.distantPast
    while await terminals.pids[id] == pid {
      try? await Task.sleep(for: Self.keepPoll)
      let lives = liveSessions()[id] ?? []
      guard let ours = lives.first(where: { $0.pid == pid }) else { continue }
      guard ours.state == .done else {
        working = true
        continue
      }
      if working { worked = .now }
      working = false
      let others = lives.filter { $0.pid != pid }
      guard !others.contains(where: { $0.desktop && !$0.ready }) else { continue }
      others.filter { $0.releasable && $0.startedAt < worked }.forEach { kill($0.pid, SIGTERM) }
      guard await terminals.isWatched(id), others.allSatisfy(\.releasable) else {
        await terminals.stop(id)
        return
      }
    }
  }

  /// Sends the thread as its transcript stands, then each change as Claude appends it, until the watch is cancelled.
  /// A session the Host has just started has no transcript until its first prompt, so the watch waits for one.
  private func follow(_ id: String, _ continuation: AsyncThrowingStream<ThreadUpdate, Error>.Continuation) async throws {
    await terminals.setWatched(id, true)
    var found = try findTranscript(id)
    while found == nil, await terminals.pids[id] != nil {
      try await Task.sleep(for: Self.pollInterval)
      found = try findTranscript(id)
    }
    guard let url = found else { throw AgentError.threadNotFound(id) }
    let loaded = try ClaudeTranscript.load(url, tail: Self.watchTail)
    var transcript = loaded.transcript
    var offset = loaded.offset
    var held = await terminals.pids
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
      held = await terminals.pids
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

  /// A thread is running or waiting only while a Claude of its session is at it; a finished one is done. It is writable
  /// unless a Claude other than the Host's has it and won't give it up (`take`).
  private func agentThread(
    _ url: URL, _ transcript: ClaudeTranscript, sessions: [String: [LiveSession]], held: [String: pid_t],
    requests: [String: [AgentRequest]]
  ) -> AgentThread {
    let id = url.deletingPathExtension().lastPathComponent
    let lives = sessions[id] ?? []
    let live = lives.first { $0.state != .done } ?? lives.first
    let state = live?.state ?? .done
    return AgentThread(
      provider: provider, id: id, title: transcript.title, cwd: transcript.cwd,
      updatedAt: Int64(modified(url).timeIntervalSince1970), appPath: nil,
      readOnly: !lives.allSatisfy { $0.pid == held[id] || $0.releasable },
      settings: AgentSettings(model: transcript.model, permissionMode: transcript.permissionMode),
      status: AgentStatus(
        state: state, current: state == .running ? transcript.current : nil, text: live?.text,
        requests: requests[id] ?? [], usage: transcript.usage
      )
    )
  }

  /// The permission prompts the Host holds. A session the registry no longer shows waiting has settled its prompt at the
  /// terminal, so those are released before the prompts are listed.
  private func openRequests(_ sessions: [String: [LiveSession]]) async -> [String: [AgentRequest]] {
    await hooks.settle(Set(sessions.filter { $0.value.contains { $0.state == .waiting } }.keys))
    return await hooks.pending()
  }

  /// The running Claudes of each session. A session has more than one when the desktop app or a terminal starts its own
  /// while the Host's runs.
  private func liveSessions() -> [String: [LiveSession]] {
    let directory = root.appending(path: "sessions")
    let files = (try? FileManager.default.contentsOfDirectory(at: directory, includingPropertiesForKeys: nil)) ?? []
    let lives = files
      .filter { $0.pathExtension == "json" }
      .compactMap { file in
        (try? JSONDecoder().decode(JSON.self, from: Data(contentsOf: file))).flatMap(LiveSession.init)
      }
    return Dictionary(grouping: lives, by: \.session)
  }
}

private struct LiveSession: Sendable {
  let session: String
  let pid: pid_t
  let state: ThreadState
  let text: String?
  /// Whether Claude's prompt takes keys yet.
  let ready: Bool
  /// Started by the desktop app, which takes an idle exit quietly and starts the session again when it's next shown.
  let desktop: Bool
  let startedAt: Date

  /// A registry entry whose process is still running, or nil once it has exited.
  init?(_ entry: JSON) {
    guard let session = entry["sessionId"]?.text, let pid = entry["pid"]?.number, kill(pid_t(pid), 0) == 0 else {
      return nil
    }
    let waiting = entry["waitingFor"]?.text
    self.session = session
    self.pid = pid_t(pid)
    state = waiting != nil ? .waiting : entry["status"]?.text == "busy" ? .running : .done
    text = waiting
    ready = entry["status"] != nil
    desktop = entry["entrypoint"]?.text?.hasPrefix("claude-desktop") == true
    startedAt = Date(timeIntervalSince1970: Double(entry["startedAt"]?.number ?? 0) / 1000)
  }

  /// The desktop app's Claude between turns, which the Host may ask to exit.
  var releasable: Bool { desktop && ready && state == .done }

  var isAlive: Bool { kill(pid, 0) == 0 }
}
