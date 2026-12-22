import Foundation
import Network
import PinnaceProtocol

/// The permission prompts of the `claude` processes the Host runs. Each process's PermissionRequest hook posts its prompt
/// to a loopback server here and waits on the connection for an answer. The prompt stays in Claude's terminal too, and
/// whichever answers first wins: a prompt the terminal resolves is released once the registry shows its session no
/// longer waiting on it.
actor ClaudeHooks {
  private var listener: NWListener?
  private var held: [HeldPermission] = []
  /// The path the hook posts to, new for each Host run. Only the `claude` processes the Host starts are given it, so a
  /// post from anything else on the Mac, such as a web page probing local ports, never reaches the phone.
  private let path = "/claude/permission/\(UUID().uuidString.lowercased())"

  /// Claude's `--settings`, pointing every process the Host starts at this server. The server starts on first use.
  func settings() async throws -> String {
    let port = try await listen()
    // Seconds Claude waits for the answer before it closes the connection; the prompt then stays in the terminal.
    let hook = JSON.object([
      "type": "http", "url": .string("http://127.0.0.1:\(port)\(path)"), "timeout": .int(3600),
    ])
    let group = JSON.object(["matcher": "*", "hooks": .array([hook])])
    let hookSettings = JSON.object(["hooks": .object(["PermissionRequest": .array([group])])])
    let data = try JSONEncoder().encode(hookSettings)
    return String(decoding: data, as: UTF8.self)
  }

  /// The person's answer to a held prompt, sent on the connection it is held on. Throws when the prompt is gone: the
  /// terminal resolved it, or its session ended.
  func answer(_ session: String, request: String, decision: Decision, text: String?, answers: [[String]]) throws {
    guard let index = held.firstIndex(where: { $0.session == session && $0.request.id == request }) else {
      throw AgentError.requestGone
    }
    let outcome = try verdict(held[index], decision, text: text, answers: answers)
    let body = try JSONEncoder().encode(
      JSON.object(["hookSpecificOutput": .object(["hookEventName": "PermissionRequest", "decision": outcome])])
    )
    let permission = held.remove(at: index)
    respond(body, on: permission.connection)
  }

  /// The prompts each session has open, oldest first.
  func pending() -> [String: [AgentRequest]] {
    Dictionary(grouping: held, by: \.session).mapValues { $0.map(\.request) }
  }

  /// Releases the prompts Claude resolved in its terminal. `waiting` names the sessions the registry shows waiting on a
  /// prompt. A session counts as resolved only after it has been seen waiting: the registry lags the hook by a moment.
  func settle(_ waiting: Set<String>) {
    held.indices.forEach { if waiting.contains(held[$0].session) { held[$0].seenWaiting = true } }
    let resolved = held.filter { $0.seenWaiting && !waiting.contains($0.session) }
    held.removeAll { permission in resolved.contains { $0.request.id == permission.request.id } }
    resolved.forEach { respond(Self.noDecision, on: $0.connection) }
  }

  /// A POST from a hook. A body that isn't a permission prompt gets no decision, so the terminal's dialog stands, and so
  /// does a post to any other path. A prompt is held until it is answered or its connection closes.
  private func accept(_ connection: NWConnection) async {
    connection.start(queue: .global())
    guard let post = try? await readPost(connection), post.path == path,
      let hook = try? JSONDecoder().decode(JSON.self, from: post.body),
      let session = hook["session_id"]?.text,
      let tool = hook["tool_name"]?.text,
      let input = hook["tool_input"]
    else { return respond(Self.noDecision, on: connection) }
    let suggestions = hook["permission_suggestions"]?.list ?? []
    let request = claudeRequest(UUID().uuidString.lowercased(), tool: tool, input: input, offersSession: !suggestions.isEmpty)
    held.append(HeldPermission(session: session, request: request, input: input, suggestions: suggestions, connection: connection))
    connection.receive(minimumIncompleteLength: 1, maximumLength: 1) { [weak self] _, _, complete, error in
      guard complete || error != nil else { return }
      Task { await self?.forget(request.id) }
    }
  }

  /// The connection closed before an answer: Claude timed out or ended.
  private func forget(_ id: String) {
    held.removeAll { $0.request.id == id }
  }

  /// The loopback port the hook posts to, opening the listener on first use.
  private func listen() async throws -> UInt16 {
    if let listener, let port = listener.port { return port.rawValue }
    let parameters = NWParameters.tcp
    parameters.requiredLocalEndpoint = .hostPort(host: "127.0.0.1", port: .any)
    let listener = try NWListener(using: parameters)
    listener.newConnectionHandler = { [weak self] connection in
      Task { await self?.accept(connection) }
    }
    try await withCheckedThrowingContinuation { (ready: CheckedContinuation<Void, Error>) in
      listener.stateUpdateHandler = { state in
        switch state {
        case .ready:
          listener.stateUpdateHandler = nil
          ready.resume()
        case .failed(let error):
          listener.stateUpdateHandler = nil
          ready.resume(throwing: error)
        default: break
        }
      }
      listener.start(queue: .global())
    }
    self.listener = listener
    return listener.port?.rawValue ?? 0
  }

  /// The path and body of a POST, once its headers and the `Content-Length` bytes after them have arrived.
  private func readPost(_ connection: NWConnection) async throws -> (path: String, body: Data) {
    var received = Data()
    while true {
      if let post = Self.post(received) { return post }
      let chunk = try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Data, Error>) in
        connection.receive(minimumIncompleteLength: 1, maximumLength: 64 * 1024) { data, _, _, error in
          guard let data, !data.isEmpty else {
            return continuation.resume(throwing: error ?? AgentError.actionFailed("The hook closed before it finished"))
          }
          continuation.resume(returning: data)
        }
      }
      received += chunk
    }
  }

  /// The path and body of a request whose headers and `Content-Length` bytes have all arrived; nil while more is coming.
  private static func post(_ received: Data) -> (path: String, body: Data)? {
    guard let end = received.range(of: Data("\r\n\r\n".utf8)) else { return nil }
    let lines = String(decoding: received[..<end.lowerBound], as: UTF8.self).components(separatedBy: "\r\n")
    let length = lines
      .compactMap { $0.split(separator: ":", maxSplits: 1) }
      .first { $0.first?.lowercased() == "content-length" }
      .flatMap { Int($0.last?.trimmingCharacters(in: .whitespaces) ?? "") } ?? 0
    let content = received[end.upperBound...]
    guard content.count >= length else { return nil }
    // The request line is `POST <path> HTTP/1.1`.
    let path = lines.first?.split(separator: " ").dropFirst().first.map(String.init) ?? ""
    return (path, Data(content.prefix(length)))
  }

  private func respond(_ body: Data, on connection: NWConnection) {
    let head = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: \(body.count)\r\nConnection: close\r\n\r\n"
    connection.send(content: Data(head.utf8) + body, completion: .contentProcessed { _ in connection.cancel() })
  }

  /// The `decision` of the hook's output for the choice the person made.
  private func verdict(_ permission: HeldPermission, _ decision: Decision, text: String?, answers: [[String]]) throws -> JSON {
    switch decision {
    case .allow:
      switch permission.request.kind {
      case .question:
        let updated = try answered(permission, answers)
        return .object(["behavior": "allow", "updatedInput": updated])
      // Claude takes an allow's `updatedInput` as its input. Echoing the plan back is what lets ExitPlanMode finish.
      case .plan: return .object(["behavior": "allow", "updatedInput": permission.input])
      default: return ["behavior": "allow"]
      }
    case .allowSession:
      return .object(["behavior": "allow", "updatedPermissions": .array(permission.suggestions.map(sessionScoped))])
    case .deny:
      return .object(["behavior": "deny", "message": .string(text ?? "The user declined on their phone.")])
    case .cancel:
      return .object(["behavior": "deny", "message": "The user cancelled on their phone.", "interrupt": .bool(true)])
    case .allowAlways:
      throw AgentError.actionFailed("Claude doesn't take an always-allow from Pinnace")
    }
  }

  /// The question's input with its answers, each keyed by the question's text, as Claude's AskUserQuestion expects.
  private func answered(_ permission: HeldPermission, _ answers: [[String]]) throws -> JSON {
    let questions = permission.request.questions
    guard answers.count == questions.count else { throw AgentError.actionFailed("The answers don't match the questions") }
    let replies = zip(questions, answers).map { question, answer in
      (question.text, JSON.string(answer.joined(separator: ", ")))
    }
    guard case .object(let fields) = permission.input else { throw AgentError.actionFailed("Claude's question has no input") }
    let keyed = Dictionary(replies, uniquingKeysWith: { first, _ in first })
    return .object(fields.merging(["answers": .object(keyed)]) { _, reply in reply })
  }

  /// A suggestion applied to this session only. Claude's suggestions name their scope, but a grant from Pinnace must
  /// never be written to a settings file.
  private func sessionScoped(_ suggestion: JSON) -> JSON {
    guard case .object(let fields) = suggestion else { return suggestion }
    return .object(fields.merging(["destination": "session"]) { _, scope in scope })
  }

  private func claudeRequest(_ id: String, tool: String, input: JSON, offersSession: Bool) -> AgentRequest {
    let approvals: [Decision] = offersSession ? [.allow, .allowSession, .deny, .cancel] : [.allow, .deny, .cancel]
    switch tool {
    case "Bash":
      return AgentRequest(
        id: id, kind: .command, itemId: nil, text: input["command"]?.text ?? "", detail: input["description"]?.text,
        targets: [], rule: nil, decisions: approvals, questions: [], deadline: nil
      )
    case "Write", "Edit", "MultiEdit":
      return AgentRequest(
        id: id, kind: .edit, itemId: nil, text: proposedChange(input), detail: nil,
        targets: input["file_path"]?.text.map { [$0] } ?? [], rule: nil, decisions: approvals, questions: [],
        deadline: nil
      )
    case "AskUserQuestion":
      let questions = askedQuestions(input)
      return AgentRequest(
        id: id, kind: .question, itemId: nil, text: questions.map(\.text).joined(separator: "\n"), detail: nil,
        targets: [], rule: nil, decisions: [.allow, .cancel], questions: questions, deadline: nil
      )
    case "ExitPlanMode":
      return AgentRequest(
        id: id, kind: .plan, itemId: nil, text: input["plan"]?.text ?? "", detail: nil, targets: [], rule: nil,
        decisions: [.allow, .deny, .cancel], questions: [], deadline: nil
      )
    default:
      return AgentRequest(
        id: id, kind: .tool, itemId: nil, text: tool, detail: nil, targets: [], rule: nil, decisions: approvals,
        questions: [], deadline: nil
      )
    }
  }

  /// Claude's always offers "Other" alongside a question's options, so a question always takes free text.
  private func askedQuestions(_ input: JSON) -> [AgentQuestion] {
    (input["questions"]?.list ?? []).map { question in
      let options = question["options"]?.list ?? []
      return AgentQuestion(
        kind: options.isEmpty ? .text : .choice, header: question["header"]?.text ?? "",
        text: question["question"]?.text ?? "",
        options: options.map { option in
          let label = option["label"]?.text ?? ""
          return AgentChoice(
            label: label, value: label, detail: option["description"]?.text, preview: option["preview"]?.text
          )
        },
        multiple: question["multiSelect"]?.flag ?? false, other: true, secret: false, required: true,
        preset: nil, min: nil, max: nil, detail: nil
      )
    }
  }

  /// The file, then the lines an edit takes out and puts in, so the person sees what they allow. The change has no line
  /// numbers yet. Only the start of a long one is kept.
  private func proposedChange(_ input: JSON) -> String {
    func marked(_ text: String?, _ sign: String) -> [String] {
      guard let text, !text.isEmpty else { return [] }
      return text.split(separator: "\n", omittingEmptySubsequences: false).map { sign + $0 }
    }
    let edits = input["edits"]?.list ?? [input]
    let lines = edits.flatMap { marked($0["old_string"]?.text, "-") + marked(($0["new_string"] ?? $0["content"])?.text, "+") }
    let change = ([input["file_path"]?.text ?? ""] + lines).joined(separator: "\n")
    let limit = 8 * 1024
    guard change.utf8.count > limit else { return change }
    return String(decoding: change.utf8.prefix(limit), as: UTF8.self) + "\n…"
  }

  private static let noDecision = Data("{}".utf8)
}

private struct HeldPermission {
  let session: String
  let request: AgentRequest
  /// Claude's `tool_input`, which an answer to a question or a plan builds on.
  let input: JSON
  /// Claude's `permission_suggestions`, which an allow for the session applies.
  let suggestions: [JSON]
  let connection: NWConnection
  /// Whether the registry has shown the session waiting on this prompt.
  var seenWaiting = false
}
