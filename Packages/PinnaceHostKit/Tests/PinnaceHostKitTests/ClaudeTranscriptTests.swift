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
