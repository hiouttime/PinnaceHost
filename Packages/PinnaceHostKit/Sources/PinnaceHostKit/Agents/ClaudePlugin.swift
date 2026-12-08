import Foundation
import PinnaceProtocol

/// Claude Code's threads, read-only for now: the transcripts under `~/.claude/projects`, and each live session's state
/// from the registry in `~/.claude/sessions` (spec 11). Nothing is held between calls, so the plugin is a plain value.
public struct ClaudePlugin: AgentPlugin {
  public let provider = "claude"
  private let root = FileManager.default.homeDirectoryForCurrentUser.appending(path: ".claude")

  /// The newest threads a listing reads; each costs one read of its transcript's end.
  private static let listLimit = 60
  private static let listTail = 128 * 1024
  /// A watch reads further back than a listing, so the items it shows reach further.
  private static let watchTail = 4 * 1024 * 1024
  private static let pollInterval = Duration.milliseconds(300)

  private var projects: URL { root.appending(path: "projects") }

  public var isInstalled: Bool { FileManager.default.fileExists(atPath: projects.path) }

  public func threads() async throws -> [AgentThread] {
    let sessions = liveSessions()
    return try allTranscripts()
      .sorted { modified($0) > modified($1) }
      .prefix(Self.listLimit)
      .map { url in
        let loaded = try ClaudeTranscript.load(url, tail: Self.listTail)
        return agentThread(url, loaded.transcript, sessions: sessions)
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

  /// Sends the thread as its transcript stands, then each change as Claude appends it, until the watch is cancelled.
  private func follow(_ id: String, _ continuation: AsyncThrowingStream<ThreadUpdate, Error>.Continuation) async throws {
    let url = try transcriptURL(id)
    let loaded = try ClaudeTranscript.load(url, tail: Self.watchTail)
    var transcript = loaded.transcript
    var offset = loaded.offset
    var thread = agentThread(url, transcript, sessions: liveSessions())
    continuation.yield(ThreadUpdate(thread: thread, reset: true, items: transcript.items))
    _ = transcript.takeChanged()
    while true {
      try await Task.sleep(for: Self.pollInterval)
      let grown = try ClaudeTranscript.read(url, from: offset)
      grown.records.forEach { transcript.absorb($0) }
      offset = grown.offset
      let next = agentThread(url, transcript, sessions: liveSessions())
      let items = transcript.takeChanged()
      guard next != thread || !items.isEmpty else { continue }
      thread = next
      continuation.yield(ThreadUpdate(thread: thread, reset: false, items: items))
    }
  }

  private func transcriptURL(_ id: String) throws -> URL {
    guard let url = try allTranscripts().first(where: { $0.deletingPathExtension().lastPathComponent == id }) else {
      throw AgentError.threadNotFound(id)
    }
    return url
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

  /// A thread is running or waiting only while its session is alive; a finished one is done.
  private func agentThread(_ url: URL, _ transcript: ClaudeTranscript, sessions: [String: LiveState]) -> AgentThread {
    let id = url.deletingPathExtension().lastPathComponent
    let live = sessions[id]
    let state = live?.state ?? .done
    return AgentThread(
      provider: provider, id: id, title: transcript.title, cwd: transcript.cwd,
      updatedAt: Int64(modified(url).timeIntervalSince1970), appPath: nil, readOnly: true,
      settings: AgentSettings(model: transcript.model),
      status: AgentStatus(
        state: state, current: state == .running ? transcript.current : nil, text: live?.text,
        requests: [], usage: transcript.usage
      )
    )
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
    if let waiting = session["waitingFor"]?.text { return LiveState(state: .waiting, text: waiting) }
    return LiveState(state: session["status"]?.text == "busy" ? .running : .done, text: nil)
  }
}

private struct LiveState: Sendable {
  let state: ThreadState
  let text: String?
}
