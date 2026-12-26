//! Claude Code JSONL transcript reader (`~/.claude/projects/<folder>/<id>.jsonl`).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use pinnace_protocol::codec::{AgentItem, AgentTodo, AgentUsage, ItemKind, ItemState, QueuedPrompt};
use serde_json::Value;

use crate::agents::first_line;
use crate::agents::items::{AgentItemExt, ItemLog, ValueExt, clipped_output, new_item};

const HEAD_BYTES: u64 = 256 * 1024;

pub fn normalize_permission_mode(name: &str) -> Option<&'static str> {
    match name {
        "default" | "manual" => Some("manual"),
        "acceptEdits" => Some("acceptEdits"),
        "plan" => Some("plan"),
        "auto" => Some("auto"),
        _ => None,
    }
}

#[derive(Default)]
pub struct ClaudeTranscript {
    pub cwd: Option<String>,
    pub model: Option<String>,
    pub permission_mode: Option<String>,
    pub effort: Option<String>,
    pub usage: Option<AgentUsage>,
    pub unread: Vec<QueuedPrompt>,
    log: ItemLog,
    by_desktop: bool,
    custom_title: Option<String>,
    agent_name: Option<String>,
    first_prompt: Option<String>,
}

impl ClaudeTranscript {
    pub fn title(&self) -> String {
        first_line(
            self.custom_title
                .as_deref()
                .or(self.agent_name.as_deref())
                .or(self.first_prompt.as_deref())
                .unwrap_or_default(),
        )
    }

    pub fn items(&self) -> &[AgentItem] {
        self.log.as_slice()
    }

    pub fn snapshot(&self) -> Vec<AgentItem> {
        self.log.snapshot_filtered(|_| true)
    }

    pub fn current(&self) -> Option<AgentItem> {
        self.log.current_filtered(|_| true)
    }

    pub fn clear_changed(&mut self) {
        self.log.clear_dirty();
    }

    pub fn take_changed(&mut self) -> Vec<AgentItem> {
        self.log.take_dirty_filtered(|_| true)
    }

    pub fn load(path: &Path, tail: u64) -> std::io::Result<(Self, u64)> {
        let size = path.metadata()?.len();
        let (head_records, head_offset) = read_records(path, 0, Some(HEAD_BYTES), false)?;
        let start = head_offset.max(size.saturating_sub(tail));
        let (tail_records, end_offset) = read_records(path, start, None, start > head_offset)?;
        let mut transcript = ClaudeTranscript::default();
        for record in head_records.into_iter().chain(tail_records) {
            transcript.absorb(&record);
        }
        Ok((transcript, end_offset))
    }

    pub fn absorb(&mut self, record: &Value) {
        if self.cwd.is_none() {
            self.cwd = record.string("cwd");
        }
        if let Some(entrypoint) = record.str("entrypoint") {
            self.by_desktop = entrypoint.starts_with("claude-desktop");
        }
        let kind = record.str_or("type", "");
        if let Some(mode) = record.str("permissionMode")
            && (kind != "permission-mode" || !self.by_desktop)
        {
            self.permission_mode = normalize_permission_mode(mode).map(ToOwned::to_owned);
        }
        match kind {
            "user" => self.absorb_user(record),
            "assistant" => self.absorb_assistant(record),
            "system" => self.absorb_system(record),
            "attachment" => self.absorb_attachment(record),
            "queue-operation" => self.absorb_queue_operation(record),
            "custom-title" => self.custom_title = record.string("customTitle").or_else(|| self.custom_title.take()),
            "agent-name" => self.agent_name = record.string("agentName").or_else(|| self.agent_name.take()),
            "api-request" => {
                if let Some(effort) = record.get("params").and_then(|v| v.get("output_config")).and_then(|v| v.string("effort")) {
                    self.effort = Some(effort);
                }
            }
            _ => {}
        }
    }

    fn absorb_user(&mut self, record: &Value) {
        if record.bool("isMeta")
            || record.bool("isCompactSummary")
            || record.get("origin").and_then(|v| v.str("kind")).unwrap_or("human") != "human"
        {
            return;
        }
        let (Some(uuid), Some(content)) = (record.str("uuid"), record.get("message").and_then(|v| v.get("content"))) else {
            return;
        };
        match content {
            Value::String(prompt) => {
                self.unread.clear();
                self.absorb_prompt(uuid, prompt, Vec::new());
            }
            Value::Array(blocks) => {
                if blocks.iter().any(|b| b.str("type") == Some("text")) {
                    self.unread.clear();
                }
                self.absorb_user_blocks(uuid, blocks, record.get("toolUseResult"));
            }
            _ => {}
        }
    }

    fn absorb_attachment(&mut self, record: &Value) {
        let Some(att) = record.get("attachment") else { return };
        if att.str("type") == Some("queued_command")
            && att.str("commandMode") == Some("prompt")
            && att.get("origin").and_then(|v| v.str("kind")).unwrap_or("human") == "human"
            && let (Some(uuid), Some(prompt)) = (record.str("uuid"), att.str("prompt"))
        {
            self.absorb_prompt(uuid, prompt, Vec::new());
        }
    }

    fn absorb_queue_operation(&mut self, record: &Value) {
        let (Some(text), Some(time)) = (record.str("content"), record.str("timestamp")) else { return };
        match record.str_or("operation", "") {
            "enqueue" if !text.starts_with('<') => {
                self.unread.push(QueuedPrompt { id: time.to_owned(), text: text.to_owned(), failure: None });
            }
            "remove" => self.unread.retain(|item| item.text != text),
            _ => {}
        }
    }

    fn absorb_prompt(&mut self, uuid: &str, text: &str, images: Vec<String>) {
        let cleaned = strip_system_reminders(text);
        let prompt = cleaned.trim();
        if prompt.starts_with("[Request interrupted") {
            self.log.upsert(new_item(uuid, ItemKind::Notice, ItemState::Done, "Request interrupted by user"));
            return;
        }
        if let Some(name) = tagged("command-name", prompt) {
            let args = tagged("command-args", prompt).unwrap_or_default();
            let command = [name, args].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ");
            self.log.upsert(new_item(uuid, ItemKind::User, ItemState::Done, command));
            return;
        }
        if let Some(output) = tagged("local-command-stdout", prompt) {
            let notice = strip_ansi(&output);
            let notice = notice.trim();
            if !notice.is_empty() && !notice.starts_with("Compacted") {
                self.log.upsert(new_item(uuid, ItemKind::Notice, ItemState::Done, notice));
            }
            return;
        }
        if let Some(command) = tagged("bash-input", prompt) {
            let parts: Vec<String> = ["bash-stdout", "bash-stderr"]
                .into_iter()
                .filter_map(|tag| tagged(tag, prompt))
                .filter(|p| !p.is_empty())
                .collect();
            let mut item = new_item(uuid, ItemKind::Command, ItemState::Done, command);
            item.output = Some(clipped_output(&parts.join("\n")));
            self.log.upsert(item);
            return;
        }
        if prompt.is_empty() && images.is_empty() {
            return;
        }
        if !prompt.is_empty() && self.first_prompt.is_none() {
            self.first_prompt = Some(prompt.to_owned());
        }
        self.log.upsert(new_item(uuid, ItemKind::User, ItemState::Done, prompt).with_images(images));
    }

    fn absorb_user_blocks(&mut self, uuid: &str, blocks: &[Value], result: Option<&Value>) {
        for block in blocks {
            if block.str("type") == Some("tool_result") {
                self.absorb_result(block, result);
            }
        }
        let pics = pictures(uuid, blocks);
        for (index, (owner, _)) in pics.iter().enumerate() {
            if owner != uuid {
                self.log.edit(owner, |item| item.images.push(format!("{uuid}#{index}")));
            }
        }
        let text = blocks
            .iter()
            .filter(|b| b.str("type") == Some("text"))
            .filter_map(|b| b.str("text"))
            .collect::<Vec<_>>()
            .join("\n");
        let images = pics
            .iter()
            .enumerate()
            .filter(|(_, (owner, _))| owner == uuid)
            .map(|(index, _)| format!("{uuid}#{index}"))
            .collect();
        self.absorb_prompt(uuid, &text, images);
    }

    fn absorb_result(&mut self, block: &Value, result: Option<&Value>) {
        let Some(id) = block.str("tool_use_id") else { return };
        let Some(kind) = self.log.get(id).map(|item| item.kind) else { return };
        let failed = block.bool("is_error");
        let shown = (!failed)
            .then(|| {
                result.and_then(|value| match kind {
                    ItemKind::Edit => format_diff(value),
                    _ => format_answers(value),
                })
            })
            .flatten();
        let quiet = result.and_then(Value::as_str) == Some("User rejected tool use") || (kind == ItemKind::Plan && !failed);
        let output = (!quiet).then(|| {
            let text = shown.unwrap_or_else(|| result_text(block.get("content").unwrap_or(&Value::Null)));
            clipped_output(&text)
        });
        self.log.edit(id, |item| {
            item.output = output;
            if kind != ItemKind::Todo {
                item.state = if failed { ItemState::Failed } else { ItemState::Done };
            }
        });
    }

    fn absorb_assistant(&mut self, record: &Value) {
        let (Some(uuid), Some(message)) = (record.str("uuid"), record.get("message")) else { return };
        if message.str("model") == Some("<synthetic>") {
            if !record.bool("isApiErrorMessage") {
                return;
            }
            let text = message
                .arr("content")
                .map(|blocks| blocks.iter().filter_map(|b| b.str("text")).collect::<Vec<_>>().join("\n"))
                .unwrap_or_default();
            let text = if text.is_empty() { "The request failed" } else { &text };
            self.log.upsert(new_item(uuid, ItemKind::Notice, ItemState::Done, text));
            return;
        }
        if let Some(model) = message.string("model") {
            self.model = Some(model);
        }
        if let Some(usage) = message.get("usage") {
            let mut sum = 0i64;
            let mut any = false;
            for key in ["input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"] {
                if let Some(val) = usage.i64(key) {
                    sum += val;
                    any = true;
                }
            }
            if any {
                self.usage = Some(AgentUsage { used: sum, window: None });
            }
        }
        for (index, block) in message.arr("content").unwrap_or(&[]).iter().enumerate() {
            match block.str_or("type", "") {
                "text" => {
                    let text = block.str_or("text", "");
                    if !text.is_empty() {
                        self.log.upsert(new_item(format!("{uuid}#{index}"), ItemKind::Assistant, ItemState::Done, text));
                    }
                }
                "thinking" => {
                    let thinking = block.str_or("thinking", "");
                    if !thinking.is_empty() {
                        let mut item = new_item(format!("{uuid}#{index}"), ItemKind::Reasoning, ItemState::Done, first_line(thinking));
                        item.output = Some(thinking.to_owned());
                        self.log.upsert(item);
                    }
                }
                "tool_use" => {
                    if let (Some(id), Some(name)) = (block.str("id"), block.str("name")) {
                        self.log.upsert(tool_item(id, name, block.get("input").unwrap_or(&Value::Null)));
                    }
                }
                _ => {}
            }
        }
    }

    fn absorb_system(&mut self, record: &Value) {
        let Some(uuid) = record.str("uuid") else { return };
        match record.str_or("subtype", "") {
            "compact_boundary" => self.log.upsert(new_item(uuid, ItemKind::Compaction, ItemState::Done, "")),
            "api_error" => {
                let text = record.get("error").and_then(|e| e.str("message")).unwrap_or("The request failed");
                self.log.upsert(new_item(uuid, ItemKind::Notice, ItemState::Done, text));
            }
            _ => {}
        }
    }
}

pub fn read_records(
    path: &Path,
    offset: u64,
    limit: Option<u64>,
    drops_first_line: bool,
) -> std::io::Result<(Vec<Value>, u64)> {
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut data = Vec::new();
    match limit {
        Some(limit) => file.take(limit).read_to_end(&mut data)?,
        None => file.read_to_end(&mut data)?,
    };
    let Some(last_newline) = data.iter().rposition(|byte| *byte == b'\n') else {
        return Ok((Vec::new(), offset));
    };
    let mut lines = data[..last_newline].split(|byte| *byte == b'\n').filter(|line| !line.is_empty());
    if drops_first_line {
        let _ = lines.next();
    }
    let records = lines.filter_map(|line| serde_json::from_slice::<Value>(line).ok()).collect();
    Ok((records, offset + last_newline as u64 + 1))
}

pub fn pictures<'a>(uuid: &str, blocks: &'a [Value]) -> Vec<(String, &'a Value)> {
    let mut out = Vec::new();
    for block in blocks {
        match block.str("type") {
            Some("image") => out.push((uuid.to_owned(), block)),
            Some("tool_result") => {
                let owner = block.str_or("tool_use_id", "");
                for entry in block.arr("content").unwrap_or(&[]) {
                    if entry.str("type") == Some("image") {
                        out.push((owner.to_owned(), entry));
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn tool_item(id: &str, name: &str, input: &Value) -> AgentItem {
    match name {
        "Bash" => new_item(id, ItemKind::Command, ItemState::Running, input.str_or("command", ""))
            .with_detail(input.string("description")),
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => {
            let files = ["file_path", "notebook_path"].into_iter().filter_map(|k| input.string(k)).collect();
            new_item(id, ItemKind::Edit, ItemState::Running, "").with_files(files)
        }
        "TodoWrite" => {
            let todos: Vec<AgentTodo> = input
                .arr("todos")
                .unwrap_or(&[])
                .iter()
                .map(|todo| AgentTodo {
                    text: todo.str_or("content", "").to_owned(),
                    state: match todo.str("status") {
                        Some("completed") => ItemState::Done,
                        Some("in_progress") => ItemState::Running,
                        _ => ItemState::Pending,
                    },
                })
                .collect();
            let state = if todos.iter().all(|t| t.state == ItemState::Done) { ItemState::Done } else { ItemState::Running };
            new_item(id, ItemKind::Todo, state, "").with_todos(todos)
        }
        "ExitPlanMode" => new_item(id, ItemKind::Plan, ItemState::Running, input.str_or("plan", "")),
        "AskUserQuestion" => new_item(id, ItemKind::Tool, ItemState::Running, "AskUserQuestion"),
        "Task" => new_item(id, ItemKind::Tool, ItemState::Running, input.str_or("description", name)),
        _ => {
            let detail = ["file_path", "path", "pattern", "url", "query"]
                .into_iter()
                .find_map(|k| input.string(k));
            new_item(id, ItemKind::Tool, ItemState::Running, name).with_detail(detail)
        }
    }
}

fn format_answers(result: &Value) -> Option<String> {
    let answers = result.get("answers")?;
    let lines: Vec<String> = result
        .arr("questions")?
        .iter()
        .filter_map(|q| {
            let text = q.str("question")?;
            let answer = answers.str(text)?;
            Some(format!("{}: {answer}", q.str_or("header", text)))
        })
        .collect();
    Some(lines.join("\n"))
}

fn format_diff(result: &Value) -> Option<String> {
    let path = result.str("filePath")?;
    if let Some(hunks) = result.arr("structuredPatch").filter(|h| !h.is_empty()) {
        let mut lines = vec![path.to_owned()];
        for hunk in hunks {
            let (os, ol, ns, nl) = (
                hunk.i64("oldStart").unwrap_or(0),
                hunk.i64("oldLines").unwrap_or(0),
                hunk.i64("newStart").unwrap_or(0),
                hunk.i64("newLines").unwrap_or(0),
            );
            lines.push(format!("@@ -{os},{ol} +{ns},{nl} @@"));
            if let Some(patch_lines) = hunk.arr("lines") {
                lines.extend(patch_lines.iter().filter_map(Value::as_str).map(ToOwned::to_owned));
            }
        }
        return Some(lines.join("\n"));
    }
    if result.str("type") == Some("create")
        && let Some(content) = result.str("content")
    {
        let added: Vec<String> = content.split('\n').map(|line| format!("+{line}")).collect();
        let mut lines = vec![path.to_owned(), format!("@@ -0,0 +1,{} @@", added.len())];
        lines.extend(added);
        return Some(lines.join("\n"));
    }
    None
}

fn result_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks.iter().filter_map(|b| b.str("text")).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    }
}

fn strip_system_reminders(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<system-reminder>") {
        out.push_str(&rest[..start]);
        let after = &rest[start + "<system-reminder>".len()..];
        let Some(end) = after.find("</system-reminder>") else { return out };
        rest = &after[end + "</system-reminder>".len()..];
    }
    out.push_str(rest);
    out
}

fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            for seq in chars.by_ref() {
                if seq == 'm' {
                    break;
                }
            }
            continue;
        }
        out.push(ch);
    }
    out
}

fn tagged(name: &str, text: &str) -> Option<String> {
    let open = format!("<{name}>");
    let close = format!("</{name}>");
    let start = text.find(&open)? + open.len();
    let end = text[start..].find(&close)? + start;
    Some(
        text[start..end]
            .trim()
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::AgentPlugin;

    #[test]
    fn claude_transcript_becomes_items() {
        let fixture = [
            r#"{"type":"custom-title","customTitle":"Pinnace work","sessionId":"s"}"#,
            r#"{"type":"user","uuid":"u1","cwd":"/Users/me/app","message":{"role":"user","content":"Fix the build"}}"#,
            r#"{"type":"user","uuid":"meta","isMeta":true,"message":{"role":"user","content":"<hidden>"}}"#,
            r#"{"type":"assistant","uuid":"a1","message":{"model":"claude-opus-5-5","content":[{"type":"thinking","thinking":"Plan first\nthen code"},{"type":"text","text":"On it."},{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"swift build","description":"Build"}}],"usage":{"input_tokens":10,"cache_creation_input_tokens":5,"cache_read_input_tokens":100,"output_tokens":3}}}"#,
            r#"{"type":"user","uuid":"r1","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":[{"type":"text","text":"Build failed"}],"is_error":true}]}}"#,
            r#"{"type":"assistant","uuid":"a2","message":{"model":"claude-opus-5-5","content":[{"type":"tool_use","id":"t2","name":"Edit","input":{"file_path":"/src/a.swift"}},{"type":"tool_use","id":"t3","name":"TodoWrite","input":{"todos":[{"content":"Fix","status":"in_progress"},{"content":"Test","status":"pending"}]}}]}}"#,
            r#"{"type":"user","uuid":"r2","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t2","content":"ok"}]}}"#,
            r#"{"type":"user","uuid":"img","message":{"role":"user","content":[{"type":"text","text":"See this"},{"type":"image","source":{"type":"base64","media_type":"image/png","data":"AAEC"}}]}}"#,
            r#"{"type":"user","uuid":"int","message":{"role":"user","content":"[Request interrupted by user]"}}"#,
            r#"{"type":"system","subtype":"compact_boundary","uuid":"c1"}"#,
            r#"{"type":"system","subtype":"api_error","uuid":"e1","error":{"message":"Overloaded"}}"#,
            r#"{"type":"assistant","uuid":"a3","message":{"model":"claude-opus-5-5","content":[{"type":"tool_use","id":"t4","name":"Read","input":{"file_path":"/src/shot.png"}}]}}"#,
            r#"{"type":"user","uuid":"r4","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t4","content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":"AAEC"}}]}]}}"#,
        ];
        let mut transcript = ClaudeTranscript::default();
        for line in fixture {
            transcript.absorb(&serde_json::from_str(line).unwrap());
        }
        assert_eq!(transcript.title(), "Pinnace work");
        assert_eq!(transcript.cwd.as_deref(), Some("/Users/me/app"));
        assert_eq!(transcript.model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(transcript.usage, Some(AgentUsage { used: 115, window: None }));
        assert_eq!(
            transcript.items().iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            vec!["u1", "a1#0", "a1#1", "t1", "t2", "t3", "img", "int", "c1", "e1", "t4"]
        );
        assert!(transcript.current().is_none());
        assert_eq!(transcript.items().iter().find(|i| i.id == "t4").unwrap().images, vec!["r4#0"]);
    }

    #[test]
    fn claude_transcript_speaks_for_the_person() {
        let fixture = [
            r#"{"type":"user","uuid":"brief","message":{"role":"user","content":"<system-reminder>\nSide session.\n</system-reminder>\n\nTidy the docs"}}"#,
            r#"{"type":"user","uuid":"task","origin":{"kind":"task-notification"},"message":{"role":"user","content":"<task-notification>done</task-notification>"}}"#,
            r#"{"type":"assistant","uuid":"a1","message":{"model":"claude-opus-5-5","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"sleep 30"}}],"usage":{"input_tokens":50}}}"#,
            r#"{"type":"user","uuid":"r1","toolUseResult":"User rejected tool use","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"denied","is_error":true}]}}"#,
            r#"{"type":"user","uuid":"int","message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user for tool use]"}]}}"#,
            r#"{"type":"assistant","uuid":"syn","message":{"model":"<synthetic>","content":[{"type":"text","text":"No response requested."}],"usage":{"input_tokens":0}}}"#,
            r#"{"type":"assistant","uuid":"err","isApiErrorMessage":true,"message":{"model":"<synthetic>","content":[{"type":"text","text":"API Error: 529 Overloaded"}]}}"#,
            r#"{"type":"user","uuid":"slash","message":{"role":"user","content":"<command-name>/model</command-name>\n<command-args>opus</command-args>"}}"#,
            r#"{"type":"user","uuid":"said","message":{"role":"user","content":"<local-command-stdout>Set model to \u001b[1mopus\u001b[22m</local-command-stdout>"}}"#,
            r#"{"type":"user","uuid":"compacted","message":{"role":"user","content":"<local-command-stdout>\u001b[2mCompacted (ctrl+o to see full summary)\u001b[22m</local-command-stdout>"}}"#,
            r#"{"type":"user","uuid":"bang","message":{"role":"user","content":"<bash-input>ls &gt; out.txt</bash-input><bash-stdout></bash-stdout><bash-stderr>ls: x: No such file</bash-stderr>"}}"#,
        ];
        let mut transcript = ClaudeTranscript::default();
        for line in fixture {
            transcript.absorb(&serde_json::from_str(line).unwrap());
        }
        assert_eq!(
            transcript.items().iter().map(|i| i.text.as_str()).collect::<Vec<_>>(),
            vec![
                "Tidy the docs",
                "sleep 30",
                "Request interrupted by user",
                "API Error: 529 Overloaded",
                "/model opus",
                "Set model to opus",
                "ls > out.txt",
            ]
        );
        let stopped = transcript.items().iter().find(|i| i.id == "t1").unwrap();
        assert_eq!(stopped.state, ItemState::Failed);
        assert!(stopped.output.is_none());
    }

    #[test]
    fn claude_transcript_follows_permission_mode_and_desktop_notes() {
        let mut transcript = ClaudeTranscript::default();
        assert_eq!(transcript.permission_mode, None);
        transcript.absorb(
            &serde_json::from_str(r#"{"type":"user","uuid":"u1","permissionMode":"plan","message":{"role":"user","content":"Plan it"}}"#)
                .unwrap(),
        );
        assert_eq!(transcript.permission_mode.as_deref(), Some("plan"));
        transcript.absorb(&serde_json::from_str(r#"{"type":"permission-mode","permissionMode":"default","sessionId":"s"}"#).unwrap());
        assert_eq!(transcript.permission_mode.as_deref(), Some("manual"));
        transcript.absorb(
            &serde_json::from_str(r#"{"type":"user","uuid":"u3","permissionMode":"bypassPermissions","message":{"role":"user","content":"Go"}}"#)
                .unwrap(),
        );
        assert_eq!(transcript.permission_mode, None);
        transcript.absorb(
            &serde_json::from_str(
                r#"{"type":"user","uuid":"u5","permissionMode":"default","entrypoint":"claude-desktop-3p","message":{"role":"user","content":"Go"}}"#,
            )
            .unwrap(),
        );
        transcript.absorb(&serde_json::from_str(r#"{"type":"permission-mode","permissionMode":"auto","sessionId":"s"}"#).unwrap());
        assert_eq!(transcript.permission_mode.as_deref(), Some("manual"));
    }

    #[test]
    fn transcript_summary_cache_hits_when_stamp_unchanged() {
        let dir = std::env::temp_dir().join(format!("pinnace-claude-cache-{}", crate::agents::random_uuid()));
        let proj = dir.join("projects/demo");
        std::fs::create_dir_all(&proj).unwrap();
        let file = proj.join("s1.jsonl");
        std::fs::write(
            &file,
            r#"{"type":"user","uuid":"u1","cwd":"/tmp","message":{"role":"user","content":"Hello cache"}}"#.to_owned() + "\n",
        )
        .unwrap();
        let plugin = crate::agents::claude::ClaudePlugin::with_root(Some(dir.clone()));
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let first = rt.block_on(plugin.threads()).unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].title, "Hello cache");
        let second = rt.block_on(plugin.threads()).unwrap();
        assert_eq!(second[0].title, "Hello cache");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
