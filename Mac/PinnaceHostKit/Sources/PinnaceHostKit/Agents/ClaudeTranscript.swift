import Foundation
import PinnaceProtocol

/// One Claude Code transcript as Pinnace reads it: the records Claude appends to `~/.claude/projects/<folder>/<id>.jsonl`,
/// and the thread and items they make (spec 6.3). Transcripts run to tens of megabytes, so only their head and tail load.
struct ClaudeTranscript {
  private(set) var cwd: String?
  private(set) var model: String?
  /// The mode of the last prompt, or the mode Claude noted since, as it changes between prompts.
  private(set) var permissionMode: PermissionMode?
  private(set) var usage: AgentUsage?
  private(set) var items: [AgentItem] = []
  private var changed: Set<String> = []
  private var customTitle: String?
  private var agentName: String?
  private var firstPrompt: String?

  /// The custom title, else the name Claude gave the thread, else its first prompt.
  var title: String {
    String((customTitle ?? agentName ?? firstPrompt ?? "").prefix { !$0.isNewline })
  }

  /// The item in progress, output left out, which a client shows while the thread runs.
  var current: AgentItem? {
    guard var item = items.last(where: { $0.kind != .todo && ($0.state == .running || $0.state == .pending) }) else {
      return nil
    }
    item.output = nil
    return item
  }

  /// The items that changed since the last call.
  mutating func takeChanged() -> [AgentItem] {
    let updated = items.filter { changed.contains($0.id) }
    changed = []
    return updated
  }

  /// The head of the transcript, then its last `tail` bytes. The middle is skipped: the title and the thread's settings
  /// come from the records Claude repeats, so the ends are enough.
  static func load(_ url: URL, tail: Int) throws -> (transcript: ClaudeTranscript, offset: UInt64) {
    let size = try url.resourceValues(forKeys: [.fileSizeKey]).fileSize ?? 0
    let head = try read(url, from: 0, upTo: headBytes)
    let start = max(Int(head.offset), size - tail)
    let rest = try read(url, from: UInt64(start), dropsFirstLine: start > Int(head.offset))
    var transcript = ClaudeTranscript()
    (head.records + rest.records).forEach { transcript.absorb($0) }
    return (transcript, rest.offset)
  }

  /// The complete records from `offset` on, and the offset just past the last of them. A line cut off at the end is left
  /// for the next read; a read that starts mid-line drops its first segment.
  static func read(
    _ url: URL, from offset: UInt64, upTo limit: Int? = nil, dropsFirstLine: Bool = false
  ) throws -> (records: [JSON], offset: UInt64) {
    let handle = try FileHandle(forReadingFrom: url)
    defer { try? handle.close() }
    try handle.seek(toOffset: offset)
    let data = if let limit { try handle.read(upToCount: limit) ?? Data() } else { try handle.readToEnd() ?? Data() }
    guard let last = data.lastIndex(of: UInt8(ascii: "\n")) else { return ([], offset) }
    let lines = data[...last].split(separator: UInt8(ascii: "\n"))
    let kept = dropsFirstLine ? lines.dropFirst() : lines[...]
    // A line that isn't JSON is left out: the writer may have been cut off mid-record.
    let records = kept.compactMap { try? JSONDecoder().decode(JSON.self, from: Data($0)) }
    return (records, offset + UInt64(last + 1))
  }

  private static let headBytes = 256 * 1024

  mutating func absorb(_ record: JSON) {
    cwd = cwd ?? record["cwd"]?.text
    // A prompt carries the mode it was sent in, and a `permission-mode` record notes the mode on its own.
    if let mode = record["permissionMode"]?.text { permissionMode = PermissionMode(claudeName: mode) }
    switch record["type"]?.text ?? "" {
    case "user": absorbUser(record)
    case "assistant": absorbAssistant(record)
    case "system": absorbSystem(record)
    case "custom-title": customTitle = record["customTitle"]?.text ?? customTitle
    case "agent-name": agentName = record["agentName"]?.text ?? agentName
    default: break
    }
  }

  private mutating func absorbUser(_ record: JSON) {
    guard record["isMeta"]?.flag != true, record["isCompactSummary"]?.flag != true else { return }
    // A background task's report comes in as a prompt as well, from Claude rather than the person.
    guard (record["origin"]?["kind"]?.text ?? "human") == "human" else { return }
    guard let uuid = record["uuid"]?.text else { return }
    switch record["message"]?["content"] ?? .null {
    case .string(let prompt): absorbPrompt(uuid, prompt, images: [])
    case .array(let blocks): absorbUserBlocks(uuid, blocks, result: record["toolUseResult"])
    default: return
    }
  }

  /// Besides what the person wrote, a prompt carries Claude's own words: reminders, the marker of a stopped turn, and
  /// what the person did in the terminal itself, a slash command with its output or a shell command (`!`).
  private mutating func absorbPrompt(_ uuid: String, _ text: String, images: [String]) {
    let prompt = text.replacing(/<system-reminder>[\s\S]*?<\/system-reminder>/, with: "")
      .trimmingCharacters(in: .whitespacesAndNewlines)
    if prompt.hasPrefix("[Request interrupted") {
      upsert(AgentItem(id: uuid, kind: .notice, state: .done, text: "Request interrupted by user"))
      return
    }
    if let name = Self.tagged("command-name", prompt) {
      let command = [name, Self.tagged("command-args", prompt) ?? ""].filter { !$0.isEmpty }.joined(separator: " ")
      upsert(AgentItem(id: uuid, kind: .user, state: .done, text: command))
      return
    }
    if let output = Self.tagged("local-command-stdout", prompt) {
      let notice = output.replacing(/\u{1b}\[[0-9;]*m/, with: "")
      // Compacting has an item of its own.
      if !notice.isEmpty, !notice.hasPrefix("Compacted") {
        upsert(AgentItem(id: uuid, kind: .notice, state: .done, text: notice))
      }
      return
    }
    if let command = Self.tagged("bash-input", prompt) {
      let output = ["bash-stdout", "bash-stderr"].compactMap { Self.tagged($0, prompt) }.filter { !$0.isEmpty }
      upsert(AgentItem(
        id: uuid, kind: .command, state: .done, text: command, output: clippedOutput(output.joined(separator: "\n"))
      ))
      return
    }
    guard !prompt.isEmpty || !images.isEmpty else { return }
    if !prompt.isEmpty { firstPrompt = firstPrompt ?? prompt }
    upsert(AgentItem(id: uuid, kind: .user, state: .done, text: prompt, images: images))
  }

  /// What one of Claude's tags holds, its markup escaped.
  private static func tagged(_ name: String, _ text: String) -> String? {
    guard let start = text.range(of: "<\(name)>"),
      let end = text.range(of: "</\(name)>", range: start.upperBound..<text.endIndex)
    else { return nil }
    return text[start.upperBound..<end.lowerBound].trimmingCharacters(in: .whitespacesAndNewlines)
      .replacing("&lt;", with: "<").replacing("&gt;", with: ">").replacing("&amp;", with: "&")
  }

  /// Text and images the person sent, with the results of the tools they answer, which fill in their own items. A record
  /// answers one tool at most, and `result` is what that tool returned, structured.
  private mutating func absorbUserBlocks(_ uuid: String, _ blocks: [JSON], result: JSON?) {
    for block in blocks where block["type"]?.text == "tool_result" {
      absorbResult(block, result)
    }
    let pictures = Self.pictures(uuid, blocks)
    for (index, picture) in pictures.enumerated() where picture.owner != uuid {
      guard let owner = items.lastIndex(where: { $0.id == picture.owner }) else { continue }
      items[owner].images.append("\(uuid)#\(index)")
      changed.insert(picture.owner)
    }
    let text = blocks.filter { $0["type"]?.text == "text" }.compactMap { $0["text"]?.text }.joined(separator: "\n")
    let images = pictures.indices.filter { pictures[$0].owner == uuid }.map { "\(uuid)#\($0)" }
    absorbPrompt(uuid, text, images: images)
  }

  /// The images in a user record, in order, each with the item it belongs to: the message itself, or the tool call its
  /// result answers. A picture's path is `<message uuid>#<its index here>`, so `image()` finds it by the same order.
  static func pictures(_ uuid: String, _ blocks: [JSON]) -> [(owner: String, image: JSON)] {
    blocks.flatMap { block -> [(owner: String, image: JSON)] in
      switch block["type"]?.text {
      case "image": [(owner: uuid, image: block)]
      case "tool_result":
        (block["content"]?.list ?? []).filter { $0["type"]?.text == "image" }
          .map { (owner: block["tool_use_id"]?.text ?? "", image: $0) }
      default: []
      }
    }
  }

  /// An edit that went through shows its diff, as Codex's do, and an answered question what the person chose: the
  /// result's text is written for the model ("has been updated successfully"). So are an approved plan's and a stopped
  /// tool's, cancelled at its request or interrupted while it ran, and the notice after it says what happened; a plan
  /// turned down keeps the person's feedback.
  private mutating func absorbResult(_ block: JSON, _ result: JSON?) {
    guard let id = block["tool_use_id"]?.text, let index = items.lastIndex(where: { $0.id == id }) else { return }
    let failed = block["is_error"]?.flag == true
    let kind = items[index].kind
    let shown = failed ? nil : result.flatMap { kind == .edit ? Self.diff($0) : Self.answers($0) }
    let quiet = result?.text == "User rejected tool use" || (kind == .plan && !failed)
    items[index].output = quiet ? nil : clippedOutput(shown ?? Self.resultText(block["content"] ?? .null))
    if kind != .todo {
      items[index].state = failed ? .failed : .done
    }
    changed.insert(id)
  }

  /// One question a line, by its header, with what was chosen; a multiple choice is joined by commas.
  private static func answers(_ result: JSON) -> String? {
    guard let answers = result["answers"], let questions = result["questions"]?.list else { return nil }
    return questions.compactMap { question in
      guard let text = question["question"]?.text, let answer = answers[text]?.text else { return nil }
      return "\(question["header"]?.text ?? text): \(answer)"
    }.joined(separator: "\n")
  }

  /// The file, then its hunks; a new file has none, so all its lines are added.
  private static func diff(_ result: JSON) -> String? {
    guard let path = result["filePath"]?.text else { return nil }
    let hunks = result["structuredPatch"]?.list ?? []
    if !hunks.isEmpty {
      return ([path] + hunks.flatMap { hunk in
        let range = ["oldStart", "oldLines", "newStart", "newLines"].map { hunk[$0]?.number ?? 0 }
        return ["@@ -\(range[0]),\(range[1]) +\(range[2]),\(range[3]) @@"] + (hunk["lines"]?.list ?? []).compactMap(\.text)
      }).joined(separator: "\n")
    }
    guard result["type"]?.text == "create", let content = result["content"]?.text else { return nil }
    let lines = content.split(separator: "\n", omittingEmptySubsequences: false).map { "+\($0)" }
    return ([path, "@@ -0,0 +1,\(lines.count) @@"] + lines).joined(separator: "\n")
  }

  private mutating func absorbAssistant(_ record: JSON) {
    guard let uuid = record["uuid"]?.text, let message = record["message"] else { return }
    // Claude writes some replies itself, with no model and no usage: an API error, which is a notice, and the "No
    // response requested." that answers a stopped turn when the session is resumed, which is nothing to the person.
    guard message["model"]?.text != "<synthetic>" else {
      guard record["isApiErrorMessage"]?.flag == true else { return }
      let text = (message["content"]?.list ?? []).compactMap { $0["text"]?.text }.joined(separator: "\n")
      upsert(AgentItem(id: uuid, kind: .notice, state: .done, text: text.isEmpty ? "The request failed" : text))
      return
    }
    model = message["model"]?.text ?? model
    let used = ["input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"]
      .compactMap { message["usage"]?[$0]?.number }
    if !used.isEmpty { usage = AgentUsage(used: used.reduce(0, +)) }
    for (index, block) in (message["content"]?.list ?? []).enumerated() {
      switch block["type"]?.text ?? "" {
      case "text": absorbText(block, id: "\(uuid)#\(index)")
      case "thinking": absorbThinking(block, id: "\(uuid)#\(index)")
      case "tool_use": absorbToolUse(block)
      default: break
      }
    }
  }

  private mutating func absorbText(_ block: JSON, id: String) {
    let text = block["text"]?.text ?? ""
    if !text.isEmpty { upsert(AgentItem(id: id, kind: .assistant, state: .done, text: text)) }
  }

  /// The first line of the thinking is its title, and the whole of it is the output.
  private mutating func absorbThinking(_ block: JSON, id: String) {
    let thinking = block["thinking"]?.text ?? ""
    guard !thinking.isEmpty else { return }
    upsert(AgentItem(
      id: id, kind: .reasoning, state: .done, text: String(thinking.prefix { !$0.isNewline }), output: thinking
    ))
  }

  private mutating func absorbToolUse(_ block: JSON) {
    guard let id = block["id"]?.text, let name = block["name"]?.text else { return }
    upsert(Self.toolItem(id, name, block["input"] ?? .null))
  }

  private static func toolItem(_ id: String, _ name: String, _ input: JSON) -> AgentItem {
    switch name {
    case "Bash":
      return AgentItem(
        id: id, kind: .command, state: .running, text: input["command"]?.text ?? "", detail: input["description"]?.text)
    case "Edit", "Write", "MultiEdit", "NotebookEdit":
      let file = [input["file_path"]?.text, input["notebook_path"]?.text].compactMap { $0 }
      return AgentItem(id: id, kind: .edit, state: .running, files: file)
    case "TodoWrite":
      let todos = (input["todos"]?.list ?? []).map {
        AgentTodo(text: $0["content"]?.text ?? "", state: todoState($0["status"]?.text))
      }
      return AgentItem(
        id: id, kind: .todo, state: todos.allSatisfy { $0.state == .done } ? .done : .running, todos: todos)
    case "ExitPlanMode":
      return AgentItem(id: id, kind: .plan, state: .running, text: input["plan"]?.text ?? "")
    case "AskUserQuestion":
      return AgentItem(id: id, kind: .tool, state: .running, text: String(localized: .HostKit.claudeAskUserQuestion))
    case "Task":
      return AgentItem(id: id, kind: .tool, state: .running, text: input["description"]?.text ?? name)
    default:
      let detail = ["file_path", "path", "pattern", "url", "query"].compactMap { input[$0]?.text }.first
      return AgentItem(id: id, kind: .tool, state: .running, text: name, detail: detail)
    }
  }

  private static func todoState(_ status: String?) -> ItemState {
    switch status {
    case "completed": .done
    case "in_progress": .running
    default: .pending
    }
  }

  private mutating func absorbSystem(_ record: JSON) {
    guard let uuid = record["uuid"]?.text else { return }
    switch record["subtype"]?.text ?? "" {
    case "compact_boundary":
      upsert(AgentItem(id: uuid, kind: .compaction, state: .done))
    case "api_error":
      upsert(AgentItem(
        id: uuid, kind: .notice, state: .done, text: record["error"]?["message"]?.text ?? "The request failed"
      ))
    default: break
    }
  }

  private mutating func upsert(_ item: AgentItem) {
    changed.insert(item.id)
    if let index = items.lastIndex(where: { $0.id == item.id }) {
      items[index] = item
      return
    }
    items.append(item)
  }

  private static func resultText(_ content: JSON) -> String {
    switch content {
    case .string(let text): text
    case .array(let blocks): blocks.compactMap { $0["text"]?.text }.joined(separator: "\n")
    default: ""
    }
  }
}

/// Items here carry no files, images or todos unless they name some, so the rest default to empty.
private extension AgentItem {
  init(
    id: String, kind: ItemKind, state: ItemState, text: String = "", detail: String? = nil, output: String? = nil,
    files: [String] = [], images: [String] = [], todos: [AgentTodo] = []
  ) {
    self.init(
      id: id, kind: kind, state: state, text: text, detail: detail, output: output, files: files, images: images,
      exitCode: nil, todos: todos
    )
  }
}

extension PermissionMode {
  /// The mode a transcript names, where `manual` is still `default`. The modes the phone doesn't offer, such as
  /// `bypassPermissions`, have none.
  init?(claudeName: String) {
    switch claudeName {
    case "default", "manual": self = .manual
    case "acceptEdits": self = .acceptEdits
    case "plan": self = .plan
    case "auto": self = .auto
    default: return nil
    }
  }

  /// The name `--permission-mode` takes.
  var claudeName: String {
    switch self {
    case .manual: "manual"
    case .acceptEdits: "acceptEdits"
    case .plan: "plan"
    case .auto: "auto"
    }
  }
}

extension JSON {
  subscript(key: String) -> JSON? {
    guard case .object(let fields) = self else { return nil }
    return fields[key]
  }

  var text: String? {
    if case .string(let text) = self { return text }
    return nil
  }

  var flag: Bool? {
    if case .bool(let flag) = self { return flag }
    return nil
  }

  var number: Int64? {
    if case .int(let number) = self { return Int64(number) }
    return nil
  }

  var list: [JSON] {
    if case .array(let items) = self { return items }
    return []
  }
}
