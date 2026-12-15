import Foundation
import PinnaceProtocol

/// What an answer sends back to the app-server, by the decision the person chose.
enum Ask: Sendable {
  /// The result for each decision the request offers.
  case fixed([Decision: JSON])
  /// Questions answered by position; the result keys each answer by its question's id.
  case questions(ids: [String])
  /// Form fields answered by position; an accept sends their values as `content`.
  case form(fields: [FormField])
}

struct FormField: Sendable {
  let key: String
  let question: AgentQuestion
}

/// A server request the person answers, held until they do or it resolves on its own.
struct HeldRequest: Sendable {
  let daemonID: RequestID
  let threadID: String
  let request: AgentRequest
  let ask: Ask
}

/// The request a server request asks of the person, or nil for a method Pinnace doesn't answer. `files` gives the paths
/// an item changes, since a file approval names only its item.
func heldRequest(
  _ daemonID: RequestID, method: String, message: Data, hostID: String,
  files: (_ threadID: String, _ itemID: String) -> [String]
) throws -> HeldRequest? {
  switch method {
  case "item/commandExecution/requestApproval":
    return commandRequest(daemonID, try decode(CommandApproval.self, message), hostID: hostID)
  case "item/fileChange/requestApproval":
    let params = try decode(FileApproval.self, message)
    return fileRequest(daemonID, params, hostID: hostID, targets: files(params.threadId, params.itemId))
  case "item/permissions/requestApproval":
    let params = try decode(PermissionsApproval.self, message)
    let profile = try decode(PermissionsScope.self, message).permissions
    return permissionsRequest(daemonID, params, profile, hostID: hostID)
  case "item/tool/requestUserInput":
    return userInputRequest(daemonID, try decode(UserInput.self, message), hostID: hostID)
  case "mcpServer/elicitation/request":
    return elicitationRequest(daemonID, try decode(Elicitation.self, message), hostID: hostID)
  case "execCommandApproval":
    let params = try decode(LegacyExec.self, message)
    return legacyRequest(
      daemonID, threadID: params.conversationId, kind: .command, text: params.command.joined(separator: " "),
      reason: params.reason, targets: [params.cwd], hostID: hostID
    )
  case "applyPatchApproval":
    let params = try decode(LegacyPatch.self, message)
    return legacyRequest(
      daemonID, threadID: params.conversationId, kind: .edit, text: "", reason: params.reason,
      targets: params.fileChanges.keys.sorted(), hostID: hostID
    )
  default:
    return nil
  }
}

/// The result a decision sends back for `ask`. `answers` is positional: one entry per question, or per form field.
func response(_ ask: Ask, _ decision: Decision, answers: [[String]]) throws -> JSON {
  switch ask {
  case .fixed(let results):
    guard let result = results[decision] else { throw AgentError.actionFailed("This request doesn't take that answer") }
    return result
  case .questions(let ids):
    guard decision == .allow else { return ["answers": .object([:])] }
    guard answers.count == ids.count else { throw AgentError.actionFailed("The answers don't match the questions") }
    let replies = zip(ids, answers).map { id, answer in
      (id, JSON.object(["answers": .array(answer.map { JSON.string($0) })]))
    }
    return ["answers": .object(Dictionary(uniqueKeysWithValues: replies))]
  case .form(let fields):
    switch decision {
    case .allow:
      let content = try formContent(fields, answers)
      return ["action": "accept", "content": content]
    case .deny: return ["action": "decline"]
    default: return ["action": "cancel"]
    }
  }
}

private func decode<Value: Decodable>(_ type: Value.Type, _ message: Data) throws -> Value {
  try JSONDecoder().decode(Params<Value>.self, from: message).params
}

/// The decision results the app-server takes for a plain approval: a file change, or a command without an amendment.
private let standardResults: [Decision: JSON] = [
  .allow: ["decision": "accept"],
  .allowSession: ["decision": "acceptForSession"],
  .deny: ["decision": "decline"],
  .cancel: ["decision": "cancel"],
]

/// The results of the older approval requests, which carry no item and take their own decision words.
private let legacyResults: [Decision: JSON] = [
  .allow: ["decision": "approved"],
  .allowSession: ["decision": "approved_for_session"],
  .deny: ["decision": "denied"],
  .cancel: ["decision": "abort"],
]

private struct CommandApproval: Decodable {
  struct Network: Decodable {
    let host: String
  }

  struct Amendment: Decodable {
    let action: String
    let host: String
  }

  let itemId: String
  let threadId: String
  let command: String?
  let reason: String?
  let networkApprovalContext: Network?
  let proposedExecpolicyAmendment: [String]?
  let proposedNetworkPolicyAmendments: [Amendment]?
}

private func commandRequest(_ daemonID: RequestID, _ params: CommandApproval, hostID: String) -> HeldRequest {
  let results = allowAlways(params).map { standardResults.merging([.allowAlways: ["decision": $0]]) { $1 } }
    ?? standardResults
  let request = AgentRequest(
    id: hostID, kind: .command, itemId: params.itemId, text: params.command ?? "", detail: params.reason,
    targets: params.networkApprovalContext.map { [$0.host] } ?? [],
    rule: params.proposedExecpolicyAmendment?.joined(separator: " "),
    decisions: Decision.allCases.filter { results[$0] != nil }, questions: [], deadline: nil
  )
  return HeldRequest(daemonID: daemonID, threadID: params.threadId, request: request, ask: .fixed(results))
}

/// The decision allowAlways sends: the network host for a network request, otherwise the command's prefix.
private func allowAlways(_ params: CommandApproval) -> JSON? {
  if params.networkApprovalContext != nil {
    guard let amendment = params.proposedNetworkPolicyAmendments?.first else { return nil }
    return .object([
      "applyNetworkPolicyAmendment": .object([
        "network_policy_amendment": .object(["action": .string(amendment.action), "host": .string(amendment.host)]),
      ]),
    ])
  }
  guard let prefix = params.proposedExecpolicyAmendment else { return nil }
  return .object([
    "acceptWithExecpolicyAmendment": .object(["execpolicy_amendment": .array(prefix.map { JSON.string($0) })]),
  ])
}

private struct FileApproval: Decodable {
  let itemId: String
  let threadId: String
  let reason: String?
  let grantRoot: String?
}

private func fileRequest(_ daemonID: RequestID, _ params: FileApproval, hostID: String, targets: [String]) -> HeldRequest {
  let detail = [params.reason, params.grantRoot.map { "grant root: \($0)" }].compactMap { $0 }.joined(separator: "\n")
  let request = AgentRequest(
    id: hostID, kind: .edit, itemId: params.itemId, text: "", detail: detail.isEmpty ? nil : detail,
    targets: targets, rule: nil, decisions: Decision.allCases.filter { standardResults[$0] != nil }, questions: [],
    deadline: nil
  )
  return HeldRequest(daemonID: daemonID, threadID: params.threadId, request: request, ask: .fixed(standardResults))
}

private struct PermissionsApproval: Decodable {
  let itemId: String
  let threadId: String
  let reason: String?
  /// Sent back as granted, so the grant is exactly what was asked, including the fields Pinnace doesn't read.
  let permissions: JSON
}

private struct PermissionsScope: Decodable {
  struct Profile: Decodable {
    struct FileSystem: Decodable {
      let read: [String]?
      let write: [String]?
    }

    struct Network: Decodable {
      let enabled: Bool?
    }

    let fileSystem: FileSystem?
    let network: Network?
  }

  let permissions: Profile
}

private func permissionsRequest(
  _ daemonID: RequestID, _ params: PermissionsApproval, _ profile: PermissionsScope.Profile, hostID: String
) -> HeldRequest {
  let paths = (profile.fileSystem?.read ?? []) + (profile.fileSystem?.write ?? [])
  let results: [Decision: JSON] = [
    .allow: ["permissions": params.permissions, "scope": "turn"],
    .allowSession: ["permissions": params.permissions, "scope": "session"],
    .deny: ["permissions": .object([:])],
  ]
  let request = AgentRequest(
    id: hostID, kind: .access, itemId: params.itemId, text: "", detail: params.reason,
    targets: profile.network?.enabled == true ? paths + ["network"] : paths, rule: nil,
    decisions: [.allow, .allowSession, .deny], questions: [], deadline: nil
  )
  return HeldRequest(daemonID: daemonID, threadID: params.threadId, request: request, ask: .fixed(results))
}

private struct UserInput: Decodable {
  struct Question: Decodable {
    struct Option: Decodable {
      let label: String
      let description: String
    }

    let id: String
    let header: String
    let question: String
    let isOther: Bool?
    let isSecret: Bool?
    let options: [Option]?
  }

  let itemId: String
  let threadId: String
  let autoResolutionMs: Int64?
  let questions: [Question]
}

private func userInputRequest(_ daemonID: RequestID, _ params: UserInput, hostID: String) -> HeldRequest {
  let request = AgentRequest(
    id: hostID, kind: .question, itemId: params.itemId,
    text: params.questions.map(\.question).joined(separator: "\n"), detail: nil, targets: [], rule: nil,
    decisions: [.allow, .cancel], questions: params.questions.map(agentQuestion),
    // The app-server resolves the question itself once `autoResolutionMs` passes, so the deadline is the same moment.
    deadline: params.autoResolutionMs.map { Int64(Date.now.timeIntervalSince1970 * 1000) + $0 }
  )
  return HeldRequest(
    daemonID: daemonID, threadID: params.threadId, request: request,
    ask: .questions(ids: params.questions.map(\.id))
  )
}

private func agentQuestion(_ question: UserInput.Question) -> AgentQuestion {
  let options = question.options ?? []
  return AgentQuestion(
    kind: options.isEmpty ? .text : .choice, header: question.header, text: question.question,
    options: options.map { AgentChoice(label: $0.label, value: $0.label, detail: $0.description, preview: nil) },
    multiple: false, other: question.isOther ?? false, secret: question.isSecret ?? false, required: true,
    preset: nil, min: nil, max: nil, detail: nil
  )
}

private struct Elicitation: Decodable {
  let threadId: String
  let serverName: String
  let mode: String
  let message: String
  let url: String?
  let requestedSchema: Schema?
}

private func elicitationRequest(_ daemonID: RequestID, _ params: Elicitation, hostID: String) -> HeldRequest? {
  switch params.mode {
  case "url": return linkRequest(daemonID, params, hostID: hostID)
  case "form", "openai/form", "openaiForm": return formRequest(daemonID, params, hostID: hostID)
  default: return nil
  }
}

private func linkRequest(_ daemonID: RequestID, _ params: Elicitation, hostID: String) -> HeldRequest {
  let results: [Decision: JSON] = [.allow: ["action": "accept"], .deny: ["action": "decline"], .cancel: ["action": "cancel"]]
  let request = AgentRequest(
    id: hostID, kind: .mcp, itemId: nil, text: params.message, detail: params.serverName,
    targets: params.url.map { [$0] } ?? [], rule: nil, decisions: [.allow, .deny, .cancel], questions: [], deadline: nil
  )
  return HeldRequest(daemonID: daemonID, threadID: params.threadId, request: request, ask: .fixed(results))
}

private func formRequest(_ daemonID: RequestID, _ params: Elicitation, hostID: String) -> HeldRequest {
  let required = params.requestedSchema?.required ?? []
  // The schema's property order is lost in decoding, so fields come in key order.
  let fields = (params.requestedSchema?.properties ?? [:]).sorted { $0.key < $1.key }.map { entry in
    formField(entry.key, entry.value.value, required: required.contains(entry.key))
  }
  let request = AgentRequest(
    id: hostID, kind: .mcp, itemId: nil, text: params.message, detail: params.serverName, targets: [], rule: nil,
    decisions: [.allow, .deny, .cancel], questions: fields.map(\.question), deadline: nil
  )
  return HeldRequest(daemonID: daemonID, threadID: params.threadId, request: request, ask: .form(fields: fields))
}

private func legacyRequest(
  _ daemonID: RequestID, threadID: String, kind: RequestKind, text: String, reason: String?, targets: [String],
  hostID: String
) -> HeldRequest {
  let request = AgentRequest(
    id: hostID, kind: kind, itemId: nil, text: text, detail: reason, targets: targets, rule: nil,
    decisions: [.allow, .allowSession, .deny, .cancel], questions: [], deadline: nil
  )
  return HeldRequest(daemonID: daemonID, threadID: threadID, request: request, ask: .fixed(legacyResults))
}

private struct LegacyExec: Decodable {
  let conversationId: String
  let command: [String]
  let cwd: String
  let reason: String?
}

private struct LegacyPatch: Decodable {
  let conversationId: String
  let fileChanges: [String: JSON]
  let reason: String?
}

/// A value that decodes to nil when it doesn't match, so one odd field costs only itself.
struct Lenient<Value: Decodable>: Decodable {
  let value: Value?

  init(from decoder: any Decoder) throws {
    value = try? Value(from: decoder)
  }
}

private struct Schema: Decodable {
  let properties: [String: Lenient<Property>]?
  let required: [String]?
}

private struct Property: Decodable {
  struct Option: Decodable {
    let const: String?
    let title: String?
  }

  struct Items: Decodable {
    private enum CodingKeys: String, CodingKey {
      case values = "enum"
      case oneOf, anyOf
    }

    let values: [String]?
    let oneOf: [Option]?
    let anyOf: [Option]?
  }

  private enum CodingKeys: String, CodingKey {
    case type, title, description, format, minLength, maxLength, minimum, maximum, minItems, maxItems, items, oneOf
    case values = "enum"
    case defaultValue = "default"
  }

  let type: String?
  let title: String?
  let description: String?
  let format: String?
  let minLength: Int?
  let maxLength: Int?
  let minimum: Double?
  let maximum: Double?
  let minItems: Int?
  let maxItems: Int?
  let items: Items?
  let oneOf: [Option]?
  let values: [String]?
  let defaultValue: JSON?

  /// The options a choice offers: an enum's values, or the titled consts of a oneOf or anyOf.
  var choices: [AgentChoice] {
    if let values = items?.values ?? values {
      return values.map { AgentChoice(label: $0, value: $0, detail: nil, preview: nil) }
    }
    let titled = (items?.oneOf ?? []) + (items?.anyOf ?? []) + (oneOf ?? [])
    return titled.compactMap { option in
      option.const.map { AgentChoice(label: option.title ?? $0, value: $0, detail: nil, preview: nil) }
    }
  }

  /// Anything that isn't a choice, boolean or number is text, so no field is dropped.
  var kind: FieldKind {
    if !choices.isEmpty { return .choice }
    switch type {
    case "boolean": return .bool
    case "number", "integer": return .number
    default: return .text
    }
  }

  var multiple: Bool { type == "array" }

  var constraints: String? {
    let parts = [
      format.map { "format \($0)" }, minLength.map { "minLength \($0)" }, maxLength.map { "maxLength \($0)" },
      minItems.map { "minItems \($0)" }, maxItems.map { "maxItems \($0)" },
    ].compactMap { $0 }
    return parts.isEmpty ? nil : parts.joined(separator: ", ")
  }

  var preset: String? {
    switch defaultValue {
    case .string(let text)?: text
    case .int(let number)?: "\(number)"
    case .double(let number)?: "\(number)"
    case .bool(let flag)?: "\(flag)"
    default: nil
    }
  }
}

private func formField(_ key: String, _ property: Property?, required: Bool) -> FormField {
  let question = AgentQuestion(
    kind: property?.kind ?? .text, header: property?.title ?? key, text: property?.description ?? "",
    options: property?.choices ?? [], multiple: property?.multiple ?? false, other: false, secret: false,
    required: required, preset: property?.preset, min: property?.minimum, max: property?.maximum,
    detail: property?.constraints
  )
  return FormField(key: key, question: question)
}

/// The `content` of an accept: each answered field by its key, typed by the field's kind. Unanswered fields are left out.
private func formContent(_ fields: [FormField], _ answers: [[String]]) throws -> JSON {
  guard answers.count == fields.count else { throw AgentError.actionFailed("The answers don't match the form") }
  let values = try zip(fields, answers).compactMap { field, answer in
    try formValue(field.question, answer).map { (field.key, $0) }
  }
  return .object(Dictionary(uniqueKeysWithValues: values))
}

private func formValue(_ question: AgentQuestion, _ answer: [String]) throws -> JSON? {
  let values = answer.filter { !$0.isEmpty }
  if question.multiple { return values.isEmpty ? nil : .array(values.map { JSON.string($0) }) }
  guard let first = values.first else { return nil }
  switch question.kind {
  case .text, .choice: return .string(first)
  case .bool: return .bool(first == "true")
  case .number:
    if let integer = Int(first) { return .int(integer) }
    guard let number = Double(first) else { throw AgentError.actionFailed("\(question.header) isn't a number") }
    return .double(number)
  }
}
