//! Live state, item decoding, pending requests, and running commands of one watched Codex thread.

use std::collections::HashMap;

use pinnace_protocol::codec::{
    AgentGoal, AgentItem, AgentSettingValue, AgentSettings, AgentThread, AgentTodo, AgentUsage, ItemKind, ItemState,
    ThreadState,
};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::agents::codex::requests::HeldRequest;
use crate::agents::items::{AgentItemExt, ItemLog, append_output, new_item};
use crate::agents::{AgentError, ThreadUpdate, random_uuid};

const WAITING_FOR_INPUT: &str = "Waiting for input";

#[derive(Debug, Clone, Deserialize)]
pub struct Turn {
    pub id: String,
    pub status: String,
    #[serde(default)]
    pub items: Vec<CodexItem>,
    pub error: Option<TurnProblem>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TurnProblem {
    pub message: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileChange {
    pub path: String,
    pub diff: String,
}

#[derive(Debug, Clone)]
pub struct CodexItem {
    pub item: Option<AgentItem>,
    pub process_id: Option<String>,
}

impl<'de> Deserialize<'de> for CodexItem {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        let id = value.get("id").and_then(Value::as_str).unwrap_or_default().to_owned();
        let state = match value.get("status").and_then(Value::as_str) {
            Some("inProgress") => ItemState::Running,
            Some("failed") => ItemState::Failed,
            Some("declined") => ItemState::Denied,
            _ => ItemState::Done,
        };
        let process_id = value.get("processId").and_then(Value::as_str).map(ToOwned::to_owned);
        Ok(CodexItem { item: decode_item(id, state, &value), process_id })
    }
}

fn decode_item(id: String, state: ItemState, value: &Value) -> Option<AgentItem> {
    let kind = value.get("type").and_then(Value::as_str)?;
    let str_field = |k| value.get(k).and_then(Value::as_str);
    match kind {
        "userMessage" => {
            let mut text_parts = Vec::new();
            let mut images = Vec::new();
            if let Some(parts) = value.get("content").and_then(Value::as_array) {
                for part in parts {
                    if let Some(text) = part.get("text").and_then(Value::as_str) {
                        text_parts.push(text);
                    }
                    if let Some(path) = part.get("path").and_then(Value::as_str) {
                        images.push(path.to_owned());
                    }
                }
            }
            Some(new_item(id, ItemKind::User, ItemState::Done, text_parts.join("\n")).with_images(images))
        }
        "agentMessage" => Some(new_item(id, ItemKind::Assistant, ItemState::Done, str_field("text").unwrap_or_default())),
        "plan" => Some(new_item(id, ItemKind::Plan, ItemState::Done, str_field("text").unwrap_or_default())),
        "reasoning" => {
            let summary = string_list(value.get("summary")).join("\n\n");
            let content = string_list(value.get("content")).join("\n\n");
            Some(new_item(id, ItemKind::Reasoning, ItemState::Done, summary).with_output(Some(content)))
        }
        "commandExecution" => Some(
            new_item(id, ItemKind::Command, state, str_field("command").unwrap_or_default())
                .with_detail(str_field("cwd").map(ToOwned::to_owned))
                .with_output(str_field("aggregatedOutput").map(ToOwned::to_owned))
                .with_exit_code(value.get("exitCode").and_then(Value::as_i64).map(|c| c as i32)),
        ),
        "fileChange" => {
            let changes: Vec<FileChange> = value
                .get("changes")
                .cloned()
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            let files = changes.iter().map(|c| c.path.clone()).collect();
            Some(new_item(id, ItemKind::Edit, state, "").with_files(files).with_output(Some(diff_output(&changes))))
        }
        "mcpToolCall" => Some(new_item(
            id,
            ItemKind::Tool,
            state,
            format!("{}.{}", str_field("server")?, str_field("tool")?),
        )),
        "dynamicToolCall" | "collabAgentToolCall" => {
            Some(new_item(id, ItemKind::Tool, state, str_field("tool")?).with_detail(str_field("prompt").map(ToOwned::to_owned)))
        }
        "subAgentActivity" => Some(new_item(id, ItemKind::Tool, state, str_field("agentPath")?)),
        "webSearch" => Some(new_item(id, ItemKind::Tool, state, str_field("query")?)),
        "imageView" => Some(new_item(id, ItemKind::Tool, state, "").with_images(vec![str_field("path")?.to_owned()])),
        "imageGeneration" => Some(
            new_item(id, ItemKind::Tool, state, str_field("revisedPrompt").unwrap_or_default())
                .with_images(str_field("savedPath").map(|p| vec![p.to_owned()]).unwrap_or_default()),
        ),
        "sleep" => {
            let ms = value.get("durationMs").and_then(Value::as_i64)?;
            Some(new_item(id, ItemKind::Tool, state, "sleep").with_detail(Some(format!("{ms} ms"))))
        }
        "functionCallOutput" => {
            Some(new_item(id, ItemKind::Tool, state, str_field("name")?).with_output(str_field("output").map(ToOwned::to_owned)))
        }
        "hookPrompt" => {
            let text = value
                .get("fragments")
                .and_then(Value::as_array)
                .map(|list| list.iter().filter_map(|f| f.get("text").and_then(Value::as_str)).collect::<Vec<_>>().join("\n"))
                .unwrap_or_default();
            Some(new_item(id, ItemKind::Notice, ItemState::Done, text))
        }
        "enteredReviewMode" | "exitedReviewMode" => Some(new_item(id, ItemKind::Notice, ItemState::Done, str_field("review")?)),
        "contextCompaction" => Some(new_item(id, ItemKind::Compaction, ItemState::Done, "")),
        _ => None,
    }
}

fn diff_output(changes: &[FileChange]) -> String {
    changes.iter().map(|c| format!("{}\n{}", c.path, c.diff)).collect::<Vec<_>>().join("\n")
}

fn string_list(value: Option<&Value>) -> Vec<&str> {
    value
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

#[derive(Debug, Clone, Default)]
pub struct CodexStatus {
    pub kind: String,
    pub active_flags: Vec<String>,
}

impl CodexStatus {
    pub fn from_json(value: &Value) -> Option<Self> {
        let kind = value.get("type")?.as_str()?.to_owned();
        let active_flags = value
            .get("activeFlags")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).map(ToOwned::to_owned).collect())
            .unwrap_or_default();
        Some(CodexStatus { kind, active_flags })
    }

    pub fn waiting(&self) -> bool {
        !self.active_flags.is_empty()
    }

    pub fn thread_state(&self) -> ThreadState {
        match self.kind.as_str() {
            "systemError" => ThreadState::Failed,
            "active" if self.waiting() => ThreadState::Waiting,
            "active" => ThreadState::Running,
            "idle" => ThreadState::Done,
            _ => ThreadState::Idle,
        }
    }
}

pub struct ThreadWatch {
    pub thread: AgentThread,
    sent: Option<AgentThread>,
    items: ItemLog,
    pub requests: Vec<HeldRequest>,
    pub expiries: HashMap<String, JoinHandle<()>>,
    pub turn_id: Option<String>,
    pub daemon: CodexStatus,
    ended: (ThreadState, Option<String>),
    pub turn_of: HashMap<String, String>,
    pub processes: HashMap<String, String>,
    pub is_loaded: bool,
    pub rollout_path: Option<String>,
    pub follower_task: Option<JoinHandle<()>>,
    pub refreshing_task: Option<JoinHandle<()>>,
    pub flushing_task: Option<JoinHandle<()>>,
    pub senders: HashMap<String, mpsc::Sender<Result<ThreadUpdate, AgentError>>>,
}

impl ThreadWatch {
    pub fn new(thread: AgentThread) -> Self {
        ThreadWatch {
            thread,
            sent: None,
            items: ItemLog::default(),
            requests: Vec::new(),
            expiries: HashMap::new(),
            turn_id: None,
            daemon: CodexStatus { kind: "notLoaded".into(), active_flags: Vec::new() },
            ended: (ThreadState::Idle, None),
            turn_of: HashMap::new(),
            processes: HashMap::new(),
            is_loaded: false,
            rollout_path: None,
            follower_task: None,
            refreshing_task: None,
            flushing_task: None,
            senders: HashMap::new(),
        }
    }

    pub fn has_image(&self, path: &str) -> bool {
        self.items.as_slice().iter().any(|item| item.images.iter().any(|img| img == path))
    }

    pub fn snapshot(&mut self) -> ThreadUpdate {
        self.settle();
        ThreadUpdate {
            thread: self.thread.clone(),
            reset: true,
            items: self.items.snapshot_filtered(is_shown),
        }
    }

    pub fn take_update(&mut self) -> Option<ThreadUpdate> {
        self.settle();
        let updated = self.items.take_dirty_filtered(is_shown);
        if updated.is_empty() && self.sent.as_ref() == Some(&self.thread) {
            return None;
        }
        self.sent = Some(self.thread.clone());
        Some(ThreadUpdate { thread: self.thread.clone(), reset: false, items: updated })
    }

    pub fn load(&mut self, turns: Vec<Turn>) {
        let streamed = self.items.take_all();
        self.absorb(turns);
        for item in streamed {
            if !self.items.contains(&item.id) {
                self.items.upsert(item);
            }
        }
        self.is_loaded = true;
        self.items.clear_dirty();
    }

    pub fn absorb(&mut self, turns: Vec<Turn>) {
        let latest = turns.first().map(|t| (t.id.clone(), t.status.clone(), t.error.as_ref().map(|e| e.message.clone())));
        for turn in turns.into_iter().rev() {
            for codex in turn.items {
                let Some(item) = codex.item else { continue };
                self.turn_of.insert(item.id.clone(), turn.id.clone());
                if item.state == ItemState::Running {
                    if let Some(pid) = codex.process_id {
                        self.processes.insert(item.id.clone(), pid);
                    }
                } else {
                    self.processes.remove(&item.id);
                }
                self.items.upsert(item);
            }
        }
        if let Some((id, status, error)) = latest {
            if status == "inProgress" {
                self.turn_id = Some(id);
            } else {
                self.turn_id = None;
                self.ended = outcome(&status, error.as_deref());
            }
        }
    }

    pub fn reset(&mut self) {
        for (_, task) in self.expiries.drain() {
            task.abort();
        }
        self.requests.clear();
        self.items.clear();
        self.turn_id = None;
        self.turn_of.clear();
        self.processes.clear();
        self.daemon = CodexStatus { kind: "notLoaded".into(), active_flags: Vec::new() };
        self.ended = (ThreadState::Idle, None);
        self.is_loaded = false;
    }

    pub fn stop(&mut self) {
        for task in [self.follower_task.take(), self.refreshing_task.take(), self.flushing_task.take()].into_iter().flatten() {
            task.abort();
        }
        self.rollout_path = None;
    }

    pub fn files_of(&self, item_id: &str) -> Vec<String> {
        self.items.get(item_id).map(|item| item.files.clone()).unwrap_or_default()
    }

    pub fn hold(&mut self, held: HeldRequest) {
        let item_id = held.request.item_id.clone();
        self.requests.push(held);
        if let Some(id) = item_id.as_deref() {
            self.items.edit(id, |item| item.state = ItemState::Pending);
        }
    }

    pub fn drop_request(&mut self, request_id: &str) {
        let Some(index) = self.requests.iter().position(|held| held.request.id == request_id) else {
            return;
        };
        let held = self.requests.remove(index);
        if let Some(expiry) = self.expiries.remove(request_id) {
            expiry.abort();
        }
        if let Some(id) = held.request.item_id.as_deref() {
            self.items.edit(id, |item| {
                if item.state == ItemState::Pending {
                    item.state = ItemState::Running;
                }
            });
        }
    }

    pub fn apply(&mut self, method: &str, event: &Value) {
        match method {
            "turn/started" => {
                self.turn_id = event.get("turn").and_then(|t| t.get("id")).and_then(Value::as_str).map(ToOwned::to_owned);
            }
            "turn/completed" => {
                let Some(turn) = event.get("turn") else { return };
                self.turn_id = None;
                let ids: Vec<String> = self.requests.iter().map(|r| r.request.id.clone()).collect();
                for id in ids {
                    self.drop_request(&id);
                }
                let status = turn.get("status").and_then(Value::as_str).unwrap_or_default();
                let error = turn.get("error").and_then(|e| e.get("message")).and_then(Value::as_str);
                self.ended = outcome(status, error);
            }
            "item/started" | "item/completed" => {
                let Some(codex) = event.get("item").cloned().and_then(|v| serde_json::from_value::<CodexItem>(v).ok()) else {
                    return;
                };
                let Some(item) = codex.item else { return };
                if let Some(turn_id) = event.get("turnId").and_then(Value::as_str) {
                    self.turn_of.insert(item.id.clone(), turn_id.to_owned());
                }
                if method == "item/started" {
                    if let Some(pid) = codex.process_id {
                        self.processes.insert(item.id.clone(), pid);
                    }
                } else {
                    self.processes.remove(&item.id);
                }
                self.items.upsert(item);
            }
            "item/agentMessage/delta" | "item/plan/delta" | "item/reasoning/summaryTextDelta" => {
                if let Some(id) = event.get("itemId").and_then(Value::as_str) {
                    let delta = event.get("delta").and_then(Value::as_str).unwrap_or_default();
                    self.items.edit(id, |item| item.text.push_str(delta));
                }
            }
            "item/reasoning/summaryPartAdded" => {
                if let Some(id) = event.get("itemId").and_then(Value::as_str) {
                    self.items.edit(id, |item| {
                        if !item.text.is_empty() {
                            item.text.push_str("\n\n");
                        }
                    });
                }
            }
            "item/reasoning/textDelta" => {
                if let Some(id) = event.get("itemId").and_then(Value::as_str) {
                    let delta = event.get("delta").and_then(Value::as_str).unwrap_or_default();
                    self.items.edit(id, |item| append_output(&mut item.output, delta));
                }
            }
            "item/commandExecution/outputDelta" | "item/fileChange/outputDelta" => {
                if let Some(id) = event.get("itemId").and_then(Value::as_str) {
                    let delta = event.get("delta").and_then(Value::as_str).unwrap_or_default();
                    self.items.edit(id, |item| {
                        append_output(&mut item.output, delta);
                        if item.detail.as_deref() == Some(WAITING_FOR_INPUT) {
                            item.detail = None;
                        }
                    });
                }
            }
            "item/mcpToolCall/progress" => {
                if let Some(id) = event.get("itemId").and_then(Value::as_str) {
                    let message = event.get("message").and_then(Value::as_str).unwrap_or_default();
                    self.items.edit(id, |item| {
                        append_output(&mut item.output, message);
                        append_output(&mut item.output, "\n");
                    });
                }
            }
            "item/commandExecution/terminalInteraction" => {
                let Some(id) = event.get("itemId").and_then(Value::as_str) else { return };
                if let Some(pid) = event.get("processId").and_then(Value::as_str) {
                    self.processes.insert(id.to_owned(), pid.to_owned());
                }
                self.items.edit(id, |item| item.detail = Some(WAITING_FOR_INPUT.into()));
            }
            "item/fileChange/patchUpdated" => {
                let Some(id) = event.get("itemId").and_then(Value::as_str) else { return };
                let changes: Vec<FileChange> = event
                    .get("changes")
                    .cloned()
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_default();
                let state = self.items.get(id).map_or(ItemState::Running, |item| item.state);
                let files = changes.iter().map(|c| c.path.clone()).collect();
                self.items.upsert(
                    new_item(id, ItemKind::Edit, state, "")
                        .with_files(files)
                        .with_output(Some(diff_output(&changes))),
                );
            }
            "serverRequest/resolved" => {
                if let Some(daemon_id) = event.get("requestId")
                    && let Some(rid) = self.requests.iter().find(|h| &h.daemon_id == daemon_id).map(|h| h.request.id.clone())
                {
                    self.drop_request(&rid);
                }
            }
            "thread/status/changed" => {
                if let Some(status) = event.get("status").and_then(CodexStatus::from_json) {
                    self.daemon = status;
                }
            }
            "thread/tokenUsage/updated" => {
                if let Some(usage) = event.get("tokenUsage")
                    && let Some(total) = usage.get("last").and_then(|l| l.get("totalTokens")).and_then(Value::as_i64)
                {
                    self.thread.status.usage = Some(AgentUsage {
                        used: total,
                        window: usage.get("modelContextWindow").and_then(Value::as_i64),
                    });
                }
            }
            "thread/goal/updated" | "thread/goal/cleared" => {
                self.thread.status.goal = event.get("goal").filter(|g| !g.is_null()).and_then(|g| {
                    Some(AgentGoal {
                        objective: g.get("objective")?.as_str()?.to_owned(),
                        status: g.get("status")?.as_str()?.to_owned(),
                        tokens_used: g.get("tokensUsed")?.as_i64()?,
                        token_budget: g.get("tokenBudget").and_then(Value::as_i64),
                    })
                });
            }
            "thread/name/updated" => {
                if let Some(name) = event.get("threadName").and_then(Value::as_str) {
                    self.thread.title = name.to_owned();
                }
            }
            "thread/settings/updated" => {
                if let Some(s) = event.get("threadSettings") {
                    let mut options = Vec::new();
                    if let Some(tier) = s.get("serviceTier").and_then(Value::as_str) {
                        options.push(AgentSettingValue { key: "tier".into(), value: tier.to_owned() });
                    }
                    if let Some(policy) = s.get("approvalPolicy").and_then(Value::as_str) {
                        options.push(AgentSettingValue { key: "approval".into(), value: policy.to_owned() });
                    }
                    self.thread.settings = AgentSettings {
                        model: s.get("model").and_then(Value::as_str).map(ToOwned::to_owned),
                        effort: s.get("effort").and_then(Value::as_str).map(ToOwned::to_owned),
                        options,
                    };
                }
            }
            "thread/compacted" => {
                let turn_id = event.get("turnId").and_then(Value::as_str).unwrap_or_default();
                self.items.upsert(new_item(format!("compaction:{turn_id}"), ItemKind::Compaction, ItemState::Done, ""));
            }
            "turn/plan/updated" => {
                let Some(turn_id) = event.get("turnId").and_then(Value::as_str) else { return };
                let todos: Vec<AgentTodo> = event
                    .get("plan")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|step| {
                                let text = step.get("step")?.as_str()?.to_owned();
                                let state = match step.get("status").and_then(Value::as_str) {
                                    Some("inProgress") => ItemState::Running,
                                    Some("completed") => ItemState::Done,
                                    _ => ItemState::Pending,
                                };
                                Some(AgentTodo { text, state })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let state = if todos.iter().all(|t| t.state == ItemState::Done) { ItemState::Done } else { ItemState::Running };
                self.items.upsert(new_item(format!("todo:{turn_id}"), ItemKind::Todo, state, "").with_todos(todos));
            }
            "error" => {
                let message = event
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("The turn failed")
                    .to_owned();
                if event.get("willRetry").and_then(Value::as_bool) == Some(true) {
                    self.items.upsert(new_item(random_uuid(), ItemKind::Notice, ItemState::Done, message));
                } else {
                    self.ended = (ThreadState::Failed, Some(message));
                }
            }
            "item/autoApprovalReview/started"
            | "item/autoApprovalReview/completed"
            | "hook/started"
            | "hook/completed"
            | "model/rerouted"
            | "model/verification"
            | "model/safetyBuffering/updated"
            | "modelProvider/authRecoveryStarted"
            | "modelProvider/authRecoveryCompleted"
            | "turn/moderationMetadata"
            | "warning"
            | "guardianWarning"
            | "mcpServer/startupStatus/updated"
            | "mcpServer/oauthLogin/completed" => {
                let text = event
                    .get("run")
                    .and_then(|r| r.get("eventName"))
                    .and_then(Value::as_str)
                    .or_else(|| event.get("message").and_then(Value::as_str))
                    .unwrap_or(method);
                self.items.upsert(new_item(random_uuid(), ItemKind::Notice, ItemState::Done, text));
            }
            _ => {}
        }
    }

    fn settle(&mut self) {
        let (state, text) = self.live_status();
        self.thread.status.state = state;
        self.thread.status.text = text;
        self.thread.status.requests = self.requests.iter().map(|r| r.request.clone()).collect();
        self.thread.status.current = self.items.current_filtered(is_shown);
    }

    fn live_status(&self) -> (ThreadState, Option<String>) {
        if !self.requests.is_empty() || self.daemon.waiting() {
            return (ThreadState::Waiting, None);
        }
        if self.turn_id.is_some() || self.daemon.kind == "active" {
            return (ThreadState::Running, None);
        }
        if self.daemon.kind == "systemError" {
            return (ThreadState::Failed, self.ended.1.clone());
        }
        self.ended.clone()
    }
}

fn is_shown(item: &AgentItem) -> bool {
    item.kind != ItemKind::Reasoning || !item.text.is_empty() || item.output.is_some()
}

fn outcome(status: &str, error: Option<&str>) -> (ThreadState, Option<String>) {
    match status {
        "failed" => (ThreadState::Failed, Some(error.unwrap_or("The turn failed").to_owned())),
        "interrupted" => (ThreadState::Idle, None),
        _ => (ThreadState::Done, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_items_become_items() {
        let raw = r#"[
          {"type": "userMessage", "id": "u", "content": [{"type": "text", "text": "Fix it"}, {"type": "localImage", "path": "x"}]},
          {"type": "agentMessage", "id": "a", "text": "Done.", "phase": null},
          {"type": "reasoning", "id": "r", "summary": [], "content": []},
          {"type": "commandExecution", "id": "c", "command": "ls", "cwd": "/tmp", "status": "inProgress",
           "commandActions": [], "aggregatedOutput": null, "exitCode": null},
          {"type": "fileChange", "id": "f", "status": "completed",
           "changes": [{"path": "/src/a.swift", "kind": {"type": "update"}, "diff": "@@ -1 +1 @@"}]},
          {"type": "webSearch", "id": "w", "query": "swift"},
          {"type": "unknownThing", "id": "z"}
        ]"#;
        let decoded: Vec<CodexItem> = serde_json::from_str(raw).unwrap();
        let items: Vec<Option<AgentItem>> = decoded.into_iter().map(|entry| entry.item).collect();
        assert_eq!(items.len(), 7);
        assert_eq!(items[0].as_ref().unwrap().images, vec!["x"]);
        assert_eq!(items[1].as_ref().unwrap().text, "Done.");
        assert_eq!(items[2].as_ref().unwrap().kind, ItemKind::Reasoning);
        assert_eq!(items[3].as_ref().unwrap().state, ItemState::Running);
        assert_eq!(items[4].as_ref().unwrap().output.as_deref(), Some("/src/a.swift\n@@ -1 +1 @@"));
        assert_eq!(items[5].as_ref().unwrap().text, "swift");
        assert!(items[6].is_none());
    }
}
