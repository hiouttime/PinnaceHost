import PinnaceProtocol

/// Output past this many bytes keeps its end, and the cut is marked at its start, as a client shows only the last lines.
private let outputLimit = 64 * 1024

func clippedOutput(_ output: String) -> String {
  let bytes = output.utf8
  guard bytes.count > outputLimit else { return output }
  return "…\n" + String(decoding: bytes.suffix(outputLimit), as: UTF8.self)
}

/// A turn of a thread, with the items it holds, as the app-server lists them.
struct Turn: Decodable, Sendable {
  struct Problem: Decodable, Sendable {
    let message: String
  }

  let id: String
  let status: String
  let items: [CodexItem]
  let error: Problem?
}

/// A thread item as the item Pinnace shows for it; kinds it doesn't show have none.
struct CodexItem: Decodable, Sendable {
  private enum Key: String, CodingKey {
    case type, id, status, processId, text, content, summary, command, cwd, aggregatedOutput, exitCode, changes
    case server, tool, prompt, query, path, revisedPrompt, savedPath, durationMs, agentPath, name, output, review
    case fragments
  }

  private struct Part: Decodable {
    let text: String?
    let path: String?
  }

  struct FileChange: Decodable, Sendable {
    let path: String
    let diff: String
  }

  private struct Fragment: Decodable {
    let text: String
  }

  let item: AgentItem?
  /// The process a command runs in, which `command/exec/write` sends a terminal's input to.
  let processID: String?

  init(from decoder: any Decoder) throws {
    let container = try decoder.container(keyedBy: Key.self)
    let id = try container.decode(String.self, forKey: .id)
    let state = Self.state(try container.decodeIfPresent(String.self, forKey: .status))
    processID = try container.decodeIfPresent(String.self, forKey: .processId)
    item = try Self.item(id, state, container)
  }

  private static func state(_ status: String?) -> ItemState {
    switch status {
    case "inProgress": .running
    case "failed": .failed
    case "declined": .denied
    default: .done
    }
  }

  private static func item(_ id: String, _ state: ItemState, _ container: KeyedDecodingContainer<Key>) throws -> AgentItem? {
    switch try container.decode(String.self, forKey: .type) {
    case "userMessage":
      let parts = try container.decodeIfPresent([Part].self, forKey: .content) ?? []
      return make(id, .user, text: parts.compactMap(\.text).joined(separator: "\n"), images: parts.compactMap(\.path))
    case "agentMessage":
      return make(id, .assistant, text: try container.decodeIfPresent(String.self, forKey: .text) ?? "")
    case "plan":
      return make(id, .plan, text: try container.decodeIfPresent(String.self, forKey: .text) ?? "")
    case "reasoning":
      let summary = try container.decodeIfPresent([String].self, forKey: .summary) ?? []
      let content = try container.decodeIfPresent([String].self, forKey: .content) ?? []
      return make(id, .reasoning, text: summary.joined(separator: "\n\n"), output: content.joined(separator: "\n\n"))
    case "commandExecution":
      return make(
        id, .command, state,
        text: try container.decodeIfPresent(String.self, forKey: .command) ?? "",
        detail: try container.decodeIfPresent(String.self, forKey: .cwd),
        output: try container.decodeIfPresent(String.self, forKey: .aggregatedOutput),
        exitCode: try container.decodeIfPresent(Int32.self, forKey: .exitCode)
      )
    case "fileChange":
      let changes = try container.decodeIfPresent([FileChange].self, forKey: .changes) ?? []
      return make(id, .edit, state, output: Self.diffOutput(changes), files: changes.map(\.path))
    case "mcpToolCall":
      let server = try container.decode(String.self, forKey: .server)
      let tool = try container.decode(String.self, forKey: .tool)
      return make(id, .tool, state, text: "\(server).\(tool)")
    case "dynamicToolCall", "collabAgentToolCall":
      return make(
        id, .tool, state,
        text: try container.decode(String.self, forKey: .tool),
        detail: try container.decodeIfPresent(String.self, forKey: .prompt)
      )
    case "subAgentActivity":
      return make(id, .tool, state, text: try container.decode(String.self, forKey: .agentPath))
    case "webSearch":
      return make(id, .tool, state, text: try container.decode(String.self, forKey: .query))
    case "imageView":
      return make(id, .tool, state, images: [try container.decode(String.self, forKey: .path)])
    case "imageGeneration":
      return make(
        id, .tool, state,
        text: try container.decodeIfPresent(String.self, forKey: .revisedPrompt) ?? "",
        images: try container.decodeIfPresent(String.self, forKey: .savedPath).map { [$0] } ?? []
      )
    case "sleep":
      let milliseconds = try container.decode(Int64.self, forKey: .durationMs)
      return make(id, .tool, state, text: "sleep", detail: "\(milliseconds) ms")
    case "functionCallOutput":
      return make(
        id, .tool, state,
        text: try container.decode(String.self, forKey: .name),
        output: try container.decodeIfPresent(String.self, forKey: .output)
      )
    case "hookPrompt":
      let fragments = try container.decodeIfPresent([Fragment].self, forKey: .fragments) ?? []
      return make(id, .notice, text: fragments.map(\.text).joined(separator: "\n"))
    case "enteredReviewMode", "exitedReviewMode":
      return make(id, .notice, text: try container.decode(String.self, forKey: .review))
    case "contextCompaction":
      return make(id, .compaction)
    default:
      return nil
    }
  }

  /// The diff of each changed file, under its path.
  static func diffOutput(_ changes: [FileChange]) -> String {
    changes.map { "\($0.path)\n\($0.diff)" }.joined(separator: "\n")
  }

  static func make(
    _ id: String, _ kind: ItemKind, _ state: ItemState = .done, text: String = "", detail: String? = nil,
    output: String? = nil, files: [String] = [], images: [String] = [], exitCode: Int32? = nil,
    todos: [AgentTodo] = []
  ) -> AgentItem {
    AgentItem(
      id: id, kind: kind, state: state, text: text, detail: detail,
      output: output.flatMap { $0.isEmpty ? nil : clippedOutput($0) },
      files: files, images: images, exitCode: exitCode, todos: todos
    )
  }
}
