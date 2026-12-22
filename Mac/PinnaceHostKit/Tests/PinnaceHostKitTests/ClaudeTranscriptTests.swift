import Foundation
@testable import PinnaceHostKit
import PinnaceProtocol
import Testing

@Test func claudeTranscriptBecomesItems() throws {
  let fixture = """
    {"type":"custom-title","customTitle":"Pinnace work","sessionId":"s"}
    {"type":"user","uuid":"u1","cwd":"/Users/me/app","message":{"role":"user","content":"Fix the build"}}
    {"type":"user","uuid":"meta","isMeta":true,"message":{"role":"user","content":"<hidden>"}}
    {"type":"assistant","uuid":"a1","message":{"model":"claude-opus-5-5","content":[{"type":"thinking","thinking":"Plan first\\nthen code"},{"type":"text","text":"On it."},{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"swift build","description":"Build"}}],"usage":{"input_tokens":10,"cache_creation_input_tokens":5,"cache_read_input_tokens":100,"output_tokens":3}}}
    {"type":"user","uuid":"r1","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":[{"type":"text","text":"Build failed"}],"is_error":true}]}}
    {"type":"assistant","uuid":"a2","message":{"model":"claude-opus-5-5","content":[{"type":"tool_use","id":"t2","name":"Edit","input":{"file_path":"/src/a.swift"}},{"type":"tool_use","id":"t3","name":"TodoWrite","input":{"todos":[{"content":"Fix","status":"in_progress"},{"content":"Test","status":"pending"}]}}]}}
    {"type":"user","uuid":"r2","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t2","content":"ok"}]}}
    {"type":"user","uuid":"img","message":{"role":"user","content":[{"type":"text","text":"See this"},{"type":"image","source":{"type":"base64","media_type":"image/png","data":"AAEC"}}]}}
    {"type":"user","uuid":"int","message":{"role":"user","content":"[Request interrupted by user]"}}
    {"type":"system","subtype":"compact_boundary","uuid":"c1"}
    {"type":"system","subtype":"api_error","uuid":"e1","error":{"message":"Overloaded"}}
    {"type":"assistant","uuid":"a3","message":{"model":"claude-opus-5-5","content":[{"type":"tool_use","id":"t4","name":"Read","input":{"file_path":"/src/shot.png"}}]}}
    {"type":"user","uuid":"r4","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t4","content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":"AAEC"}}]}]}}
    """
  var transcript = ClaudeTranscript()
  for line in fixture.split(separator: "\n") {
    transcript.absorb(try JSONDecoder().decode(JSON.self, from: Data(line.utf8)))
  }

  #expect(transcript.title == "Pinnace work")
  #expect(transcript.cwd == "/Users/me/app")
  #expect(transcript.model == "claude-opus-5-5")
  #expect(transcript.usage == AgentUsage(used: 115))
  #expect(transcript.items.map(\.id) == ["u1", "a1#0", "a1#1", "t1", "t2", "t3", "img", "int", "c1", "e1", "t4"])
  #expect(transcript.current == nil)

  let reasoning = try #require(transcript.items.first { $0.id == "a1#0" })
  #expect(reasoning.kind == .reasoning && reasoning.text == "Plan first" && reasoning.output == "Plan first\nthen code")

  let command = try #require(transcript.items.first { $0.id == "t1" })
  #expect(command.kind == .command && command.state == .failed)
  #expect(command.text == "swift build" && command.detail == "Build" && command.output == "Build failed")

  let edit = try #require(transcript.items.first { $0.id == "t2" })
  #expect(edit.kind == .edit && edit.state == .done && edit.files == ["/src/a.swift"] && edit.output == "ok")

  let todos = try #require(transcript.items.first { $0.id == "t3" })
  #expect(todos.kind == .todo && todos.state == .running)
  #expect(todos.todos == [AgentTodo(text: "Fix", state: .running), AgentTodo(text: "Test", state: .pending)])

  let image = try #require(transcript.items.first { $0.id == "img" })
  #expect(image.text == "See this" && image.images == ["img#0"])

  let interrupted = try #require(transcript.items.first { $0.id == "int" })
  #expect(interrupted.kind == .notice && interrupted.text == "Request interrupted by user")

  let failure = try #require(transcript.items.first { $0.id == "e1" })
  #expect(failure.kind == .notice && failure.text == "Overloaded")

  let screenshot = try #require(transcript.items.first { $0.id == "t4" })
  #expect(screenshot.state == .done && screenshot.images == ["r4#0"])
}

/// What Claude writes for the model, or in the terminal's own words, comes out as what the person did and chose.
@Test func claudeTranscriptSpeaksForThePerson() throws {
  let fixture = """
    {"type":"user","uuid":"brief","message":{"role":"user","content":"<system-reminder>\\nSide session.\\n</system-reminder>\\n\\nTidy the docs"}}
    {"type":"user","uuid":"task","origin":{"kind":"task-notification"},"message":{"role":"user","content":"<task-notification>done</task-notification>"}}
    {"type":"assistant","uuid":"a1","message":{"model":"claude-opus-5-5","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"sleep 30"}}],"usage":{"input_tokens":50}}}
    {"type":"user","uuid":"r1","toolUseResult":"User rejected tool use","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"The user doesn't want to proceed with this tool use.","is_error":true}]}}
    {"type":"user","uuid":"int","message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user for tool use]"}]}}
    {"type":"assistant","uuid":"syn","message":{"model":"<synthetic>","content":[{"type":"text","text":"No response requested."}],"usage":{"input_tokens":0}}}
    {"type":"assistant","uuid":"err","isApiErrorMessage":true,"message":{"model":"<synthetic>","content":[{"type":"text","text":"API Error: 529 Overloaded"}]}}
    {"type":"user","uuid":"slash","message":{"role":"user","content":"<command-name>/model</command-name>\\n<command-message>model</command-message>\\n<command-args>opus</command-args>"}}
    {"type":"user","uuid":"said","message":{"role":"user","content":"<local-command-stdout>Set model to \\u001b[1mopus\\u001b[22m</local-command-stdout>"}}
    {"type":"user","uuid":"compacted","message":{"role":"user","content":"<local-command-stdout>\\u001b[2mCompacted (ctrl+o to see full summary)\\u001b[22m</local-command-stdout>"}}
    {"type":"user","uuid":"bang","message":{"role":"user","content":"<bash-input>ls &gt; out.txt</bash-input><bash-stdout></bash-stdout><bash-stderr>ls: x: No such file</bash-stderr>"}}
    {"type":"assistant","uuid":"a2","message":{"model":"claude-opus-5-5","content":[{"type":"tool_use","id":"q1","name":"AskUserQuestion","input":{}},{"type":"tool_use","id":"p1","name":"ExitPlanMode","input":{"plan":"# Plan"}},{"type":"tool_use","id":"p2","name":"ExitPlanMode","input":{"plan":"# Plan, again"}},{"type":"tool_use","id":"w1","name":"Write","input":{"file_path":"/a.md"}}]}}
    {"type":"user","uuid":"r2","toolUseResult":{"questions":[{"question":"Where should the reminder go?","header":"Reminder","multiSelect":true},{"question":"How strict?","header":"Strictness"}],"answers":{"Where should the reminder go?":"summary, add","How strict?":"Loose"}},"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"q1","content":"User has answered your questions"}]}}
    {"type":"user","uuid":"r3","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"p1","content":"Keep the threshold configurable","is_error":true}]}}
    {"type":"user","uuid":"r4","toolUseResult":{"plan":"# Plan, again"},"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"p2","content":"User has approved your plan. You can now start coding."}]}}
    {"type":"user","uuid":"r5","toolUseResult":{"type":"create","filePath":"/a.md","content":"one\\ntwo","structuredPatch":[]},"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"w1","content":"File created successfully at: /a.md"}]}}
    """
  var transcript = ClaudeTranscript()
  for line in fixture.split(separator: "\n") {
    transcript.absorb(try JSONDecoder().decode(JSON.self, from: Data(line.utf8)))
  }

  #expect(transcript.usage == AgentUsage(used: 50))
  #expect(transcript.items.map(\.id) == ["brief", "t1", "int", "err", "slash", "said", "bang", "q1", "p1", "p2", "w1"])
  #expect(transcript.items.map(\.text).prefix(7) == [
    "Tidy the docs", "sleep 30", "Request interrupted by user", "API Error: 529 Overloaded", "/model opus",
    "Set model to opus", "ls > out.txt",
  ])

  let stopped = try #require(transcript.items.first { $0.id == "t1" })
  #expect(stopped.state == .failed && stopped.output == nil)

  let shell = try #require(transcript.items.first { $0.id == "bang" })
  #expect(shell.kind == .command && shell.output == "ls: x: No such file")

  let question = try #require(transcript.items.first { $0.id == "q1" })
  #expect(question.state == .done && question.output == "Reminder: summary, add\nStrictness: Loose")

  let turnedDown = try #require(transcript.items.first { $0.id == "p1" })
  #expect(turnedDown.state == .failed && turnedDown.output == "Keep the threshold configurable")

  let approved = try #require(transcript.items.first { $0.id == "p2" })
  #expect(approved.state == .done && approved.output == nil)

  let created = try #require(transcript.items.first { $0.id == "w1" })
  #expect(created.output == "/a.md\n@@ -0,0 +1,2 @@\n+one\n+two")
}

@Test func claudeTranscriptFollowsThePermissionMode() throws {
  var transcript = ClaudeTranscript()
  let absorb = { (line: String) in transcript.absorb(try JSONDecoder().decode(JSON.self, from: Data(line.utf8))) }
  #expect(transcript.permissionMode == nil)
  try absorb(#"{"type":"user","uuid":"u1","permissionMode":"plan","message":{"role":"user","content":"Plan it"}}"#)
  #expect(transcript.permissionMode == .plan)
  try absorb(#"{"type":"permission-mode","permissionMode":"default","sessionId":"s"}"#)
  #expect(transcript.permissionMode == .manual)
  try absorb(#"{"type":"user","uuid":"u2","permissionMode":"acceptEdits","message":{"role":"user","content":"Go"}}"#)
  #expect(transcript.permissionMode == .acceptEdits)
  try absorb(#"{"type":"user","uuid":"u3","permissionMode":"bypassPermissions","message":{"role":"user","content":"Go"}}"#)
  #expect(transcript.permissionMode == nil)
}
