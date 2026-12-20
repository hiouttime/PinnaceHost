import Foundation
import PinnaceProtocol

/// A thread Pinnace follows: its state and items as a client shows them, and the requests it holds open for the person.
final class ThreadWatch {
  let id: String
  var continuations: [UUID: AsyncThrowingStream<ThreadUpdate, Error>.Continuation] = [:]
  var thread: AgentThread
  /// The thread as it was last sent, so a flush sends it again only when it changed.
  var sent: AgentThread?
  var items: [AgentItem] = []
  /// The items changed since the last flush, by id.
  var changed: Set<String> = []
  var requests: [HeldRequest] = []
  /// Ends a request its deadline passes, by its host id.
  var expiries: [String: Task<Void, Never>] = [:]
  var turnID: String?
  /// The thread's status in the app-server; a turn that runs or a request that waits shows here first.
  var daemon = CodexStatus(type: "notLoaded", activeFlags: nil)
  /// How the last turn ended, which shows once nothing runs.
  var ended: (state: ThreadState, text: String?) = (.idle, nil)
  /// The turn each item belongs to, which reverting before an item needs.
  var turnOf: [String: String] = [:]
  /// The process a running command reads its input from.
  var processes: [String: String] = [:]
  var isLoaded = false
  var follower: DispatchSourceFileSystemObject?
  var refreshing: Task<Void, Never>?
  var flushing: Task<Void, Never>?

  init(thread: AgentThread) {
    id = thread.id
    self.thread = thread
  }

  /// The whole thread, for a client that has none of it yet.
  func snapshot() -> ThreadUpdate {
    settle()
    return ThreadUpdate(thread: thread, reset: true, items: items.filter(Self.isShown))
  }

  /// What changed since the last flush, or nil when a client would see nothing new.
  func takeUpdate() -> ThreadUpdate? {
    settle()
    let updated = items.filter { changed.contains($0.id) && Self.isShown($0) }
    changed = []
    guard !updated.isEmpty || thread != sent else { return nil }
    sent = thread
    return ThreadUpdate(thread: thread, reset: false, items: updated)
  }

  /// Shows the history of the thread, then whatever streamed in before the history arrived.
  func load(_ turns: [Turn]) {
    let streamed = items
    items = []
    absorb(turns)
    let loaded = Set(items.map(\.id))
    items += streamed.filter { !loaded.contains($0.id) }
    isLoaded = true
    changed = []
  }

  /// Records the items of turns, which come newest first, and where the thread's turn stands.
  func absorb(_ turns: [Turn]) {
    for turn in turns.reversed() {
      for codex in turn.items {
        guard let item = codex.item else { continue }
        turnOf[item.id] = turn.id
        processes[item.id] = item.state == .running ? codex.processID : nil
        upsert(item)
      }
    }
    guard let latest = turns.first else { return }
    if latest.status == "inProgress" {
      turnID = latest.id
    } else {
      turnID = nil
      ended = Self.outcome(status: latest.status, error: latest.error?.message)
    }
  }

  /// Forgets what the thread held, before it is loaded again.
  func reset() {
    for expiry in expiries.values { expiry.cancel() }
    expiries = [:]
    requests = []
    items = []
    changed = []
    turnID = nil
    turnOf = [:]
    processes = [:]
    daemon = CodexStatus(type: "notLoaded", activeFlags: nil)
    ended = (.idle, nil)
    isLoaded = false
  }

  /// Stops the rollout file watch and any refresh or flush in progress.
  func stop() {
    follower?.cancel()
    follower = nil
    refreshing?.cancel()
    refreshing = nil
    flushing?.cancel()
    flushing = nil
  }

  func files(of itemId: String) -> [String] {
    items.last { $0.id == itemId }?.files ?? []
  }

  func hold(_ held: HeldRequest) {
    requests.append(held)
    edit(held.request.itemId) { $0.state = .pending }
  }

  /// Takes a request off the thread, whether answered, resolved by the app-server, or past its deadline.
  func drop(_ requestID: String) {
    guard let held = requests.first(where: { $0.request.id == requestID }) else { return }
    requests.removeAll { $0.request.id == requestID }
    expiries.removeValue(forKey: requestID)?.cancel()
    edit(held.request.itemId) { if $0.state == .pending { $0.state = .running } }
  }

  func resolve(_ daemonID: RequestID) {
    guard let held = requests.first(where: { $0.daemonID == daemonID }) else { return }
    drop(held.request.id)
  }

  func apply(_ method: String, _ event: Event) {
    switch method {
    case "turn/started":
      turnID = event.turn?.id
    case "turn/completed":
      guard let turn = event.turn else { return }
      turnID = nil
      for held in requests { drop(held.request.id) }
      ended = Self.outcome(status: turn.status, error: turn.error?.message)
    case "item/started", "item/completed":
      guard let codex = event.item, let item = codex.item else { return }
      if let turnId = event.turnId { turnOf[item.id] = turnId }
      processes[item.id] = method == "item/started" ? codex.processID : nil
      upsert(item)
    case "item/agentMessage/delta", "item/plan/delta", "item/reasoning/summaryTextDelta":
      edit(event.itemId) { $0.text += event.delta ?? "" }
    case "item/reasoning/summaryPartAdded":
      edit(event.itemId) { if !$0.text.isEmpty { $0.text += "\n\n" } }
    case "item/reasoning/textDelta":
      edit(event.itemId) { $0.output = clippedOutput(($0.output ?? "") + (event.delta ?? "")) }
    case "item/commandExecution/outputDelta", "item/fileChange/outputDelta":
      edit(event.itemId) {
        $0.output = clippedOutput(($0.output ?? "") + (event.delta ?? ""))
        if $0.detail == waitingForInput { $0.detail = nil }
      }
    case "item/mcpToolCall/progress":
      edit(event.itemId) { $0.output = clippedOutput(($0.output ?? "") + (event.message ?? "") + "\n") }
    case "item/commandExecution/terminalInteraction":
      guard let itemId = event.itemId else { return }
      processes[itemId] = event.processId
      edit(itemId) { $0.detail = waitingForInput }
    case "item/fileChange/patchUpdated":
      guard let itemId = event.itemId else { return }
      let changes = event.changes ?? []
      let state = items.last { $0.id == itemId }?.state ?? .running
      upsert(CodexItem.make(itemId, .edit, state, output: CodexItem.diffOutput(changes), files: changes.map(\.path)))
    case "serverRequest/resolved":
      guard let requestId = event.requestId else { return }
      resolve(requestId)
    case "thread/status/changed":
      daemon = event.status?.value ?? daemon
    case "thread/tokenUsage/updated":
      guard let usage = event.tokenUsage else { return }
      thread.status.usage = AgentUsage(used: usage.last.totalTokens, window: usage.modelContextWindow)
    case "thread/goal/updated", "thread/goal/cleared":
      thread.status.goal = event.goal.map {
        AgentGoal(objective: $0.objective, status: $0.status, tokensUsed: $0.tokensUsed, tokenBudget: $0.tokenBudget)
      }
    case "thread/name/updated":
      guard let name = event.threadName else { return }
      thread.title = name
    case "thread/settings/updated":
      guard let settings = event.threadSettings else { return }
      thread.settings = AgentSettings(
        model: settings.model, effort: settings.effort, tier: settings.serviceTier,
        approval: Approval(policy: settings.approvalPolicy)
      )
    case "thread/compacted":
      upsert(CodexItem.make("compaction:\(event.turnId ?? "")", .compaction))
    case "turn/plan/updated":
      guard let turnId = event.turnId else { return }
      let plan = event.plan ?? []
      let allDone = plan.allSatisfy { $0.state == .done }
      upsert(
        CodexItem.make(
          "todo:\(turnId)", .todo, allDone ? .done : .running, todos: plan.map { AgentTodo(text: $0.step, state: $0.state) }
        ))
    case "error":
      let message = event.error?.value?.message ?? "The turn failed"
      if event.willRetry == true {
        upsert(CodexItem.make(UUID().uuidString, .notice, text: message))
      } else {
        ended = (.failed, message)
      }
    case "item/autoApprovalReview/started", "item/autoApprovalReview/completed", "hook/started", "hook/completed",
      "model/rerouted", "model/verification", "model/safetyBuffering/updated", "modelProvider/authRecoveryStarted",
      "modelProvider/authRecoveryCompleted", "turn/moderationMetadata", "warning", "guardianWarning",
      "mcpServer/startupStatus/updated", "mcpServer/oauthLogin/completed":
      upsert(CodexItem.make(UUID().uuidString, .notice, text: event.run?.eventName ?? event.message ?? method))
    default:
      break
    }
  }

  /// Sets an item by id, or adds it; the item is shown in its place in the order it arrived.
  private func upsert(_ item: AgentItem) {
    if let index = items.lastIndex(where: { $0.id == item.id }) {
      guard items[index] != item else { return }
      items[index] = item
    } else {
      items.append(item)
    }
    changed.insert(item.id)
  }

  private func edit(_ id: String?, _ change: (inout AgentItem) -> Void) {
    guard let id, let index = items.lastIndex(where: { $0.id == id }) else { return }
    change(&items[index])
    changed.insert(id)
  }

  /// Brings the thread's state, requests and current item up to date before it is sent.
  private func settle() {
    let status = liveStatus
    thread.status.state = status.state
    thread.status.text = status.text
    thread.status.requests = requests.map(\.request)
    thread.status.current = current
  }

  /// The state the requests, the daemon and the last turn give, in that order of precedence.
  private var liveStatus: (state: ThreadState, text: String?) {
    if !requests.isEmpty || daemon.waiting { return (.waiting, nil) }
    if turnID != nil || daemon.type == "active" { return (.running, nil) }
    if daemon.type == "systemError" { return (.failed, ended.text) }
    return ended
  }

  /// The item in progress, with its output left out, since a client that wants the output has the item itself.
  private var current: AgentItem? {
    guard
      var item = items.last(where: {
        $0.kind != .todo && ($0.state == .running || $0.state == .pending) && Self.isShown($0)
      })
    else { return nil }
    item.output = nil
    return item
  }

  /// Reasoning is hidden until it has text or output, since an empty reasoning item shows nothing.
  private static func isShown(_ item: AgentItem) -> Bool {
    item.kind != .reasoning || !item.text.isEmpty || item.output != nil
  }

  private static func outcome(status: String, error: String?) -> (state: ThreadState, text: String?) {
    switch status {
    case "failed": (.failed, error ?? "The turn failed")
    case "interrupted": (.idle, nil)
    default: (.done, nil)
    }
  }
}

private let waitingForInput = String(localized: .HostKit.codexWaitingForInput)

/// The notification fields Pinnace reads. A notification carries only some of them. `status` and `error` are strings
/// in the MCP notifications, so they decode leniently.
struct Event: Decodable {
  let threadId: String?
  let turnId: String?
  let itemId: String?
  let turn: Turn?
  let item: CodexItem?
  let delta: String?
  let message: String?
  let error: Lenient<Turn.Problem>?
  let willRetry: Bool?
  let status: Lenient<CodexStatus>?
  let threadName: String?
  let threadSettings: CodexSettings?
  let tokenUsage: CodexUsage?
  let goal: CodexGoal?
  let plan: [PlanStep]?
  let changes: [CodexItem.FileChange]?
  let processId: String?
  let requestId: RequestID?
  let run: HookRun?
}

struct CodexStatus: Decodable, Sendable {
  let type: String
  let activeFlags: [String]?

  var waiting: Bool { !(activeFlags ?? []).isEmpty }
}

struct CodexSettings: Decodable, Sendable {
  let model: String?
  let effort: String?
  let serviceTier: String?
  let approvalPolicy: JSON?
}

struct CodexGoal: Decodable, Sendable {
  let objective: String
  let status: String
  let tokensUsed: Int64
  let tokenBudget: Int64?
}

struct CodexUsage: Decodable, Sendable {
  struct Breakdown: Decodable, Sendable {
    let totalTokens: Int64
  }

  let last: Breakdown
  let modelContextWindow: Int64?
}

struct PlanStep: Decodable, Sendable {
  let step: String
  let status: String

  var state: ItemState {
    switch status {
    case "inProgress": .running
    case "completed": .done
    default: .pending
    }
  }
}

struct HookRun: Decodable {
  let eventName: String
}

extension Approval {
  init?(policy: JSON?) {
    switch policy {
    case .string("untrusted")?: self = .untrusted
    case .string("on-request")?: self = .onRequest
    case .string("never")?: self = .never
    default: return nil
    }
  }

  var codexName: String {
    switch self {
    case .untrusted: "untrusted"
    case .onRequest: "on-request"
    case .never: "never"
    }
  }
}
