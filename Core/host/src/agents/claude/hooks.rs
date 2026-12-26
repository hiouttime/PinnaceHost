//! Loopback HTTP PermissionRequest hook server for `claude` processes launched by the host.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use pinnace_protocol::codec::{AgentChoice, AgentQuestion, AgentRequest, Decision, FieldKind, RequestKind};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, oneshot};

use crate::agents::items::{AgentRequestExt, new_request};
use crate::agents::{AgentError, random_uuid};

struct HeldPermission {
    session: String,
    request: AgentRequest,
    input: Value,
    suggestions: Vec<Value>,
    reply: oneshot::Sender<Vec<u8>>,
    seen_waiting: bool,
}

struct HooksState {
    port: Option<u16>,
    held: Vec<HeldPermission>,
}

pub struct ClaudeHooks {
    path: String,
    state: Arc<Mutex<HooksState>>,
}

impl Default for ClaudeHooks {
    fn default() -> Self {
        ClaudeHooks {
            path: format!("/claude/permission/{}", random_uuid()),
            state: Arc::new(Mutex::new(HooksState { port: None, held: Vec::new() })),
        }
    }
}

impl ClaudeHooks {
    pub async fn settings(&self) -> Result<String, AgentError> {
        let port = self.listen().await?;
        Ok(json!({
            "hooks": {
                "PermissionRequest": [{
                    "matcher": "*",
                    "hooks": [{
                        "type": "http",
                        "url": format!("http://127.0.0.1:{port}{}", self.path),
                        "timeout": 3600,
                    }],
                }]
            }
        })
        .to_string())
    }

    pub async fn answer(
        &self,
        session: &str,
        request_id: &str,
        decision: Decision,
        text: Option<&str>,
        answers: &[Vec<String>],
    ) -> Result<(), AgentError> {
        let permission = {
            let mut state = self.state.lock().await;
            let index = state
                .held
                .iter()
                .position(|entry| entry.session == session && entry.request.id == request_id)
                .ok_or(AgentError::RequestGone)?;
            state.held.remove(index)
        };
        let outcome = verdict(&permission, decision, text, answers)?;
        let body = serde_json::to_vec(&json!({
            "hookSpecificOutput": {
                "hookEventName": "PermissionRequest",
                "decision": outcome,
            }
        }))
        .map_err(|error| AgentError::ActionFailed(error.to_string()))?;
        let _ = permission.reply.send(body);
        Ok(())
    }

    pub async fn pending(&self) -> HashMap<String, Vec<AgentRequest>> {
        let state = self.state.lock().await;
        let mut map: HashMap<String, Vec<AgentRequest>> = HashMap::new();
        for entry in &state.held {
            map.entry(entry.session.clone()).or_default().push(entry.request.clone());
        }
        map
    }

    pub async fn settle(&self, waiting: &HashSet<String>) {
        let resolved: Vec<HeldPermission> = {
            let mut state = self.state.lock().await;
            let mut keep = Vec::new();
            let mut resolved = Vec::new();
            for mut entry in state.held.drain(..) {
                if waiting.contains(&entry.session) {
                    entry.seen_waiting = true;
                }
                if entry.seen_waiting && !waiting.contains(&entry.session) {
                    resolved.push(entry);
                } else {
                    keep.push(entry);
                }
            }
            state.held = keep;
            resolved
        };
        for entry in resolved {
            let _ = entry.reply.send(b"{}".to_vec());
        }
    }

    async fn listen(&self) -> Result<u16, AgentError> {
        let mut state = self.state.lock().await;
        if let Some(port) = state.port {
            return Ok(port);
        }
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|error| AgentError::ActionFailed(error.to_string()))?;
        let port = listener
            .local_addr()
            .map_err(|error| AgentError::ActionFailed(error.to_string()))?
            .port();
        state.port = Some(port);
        let shared = Arc::clone(&self.state);
        let expected_path = self.path.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let shared = Arc::clone(&shared);
                let expected_path = expected_path.clone();
                tokio::spawn(async move {
                    handle_connection(stream, shared, expected_path).await;
                });
            }
        });
        Ok(port)
    }
}

async fn handle_connection(mut stream: TcpStream, state: Arc<Mutex<HooksState>>, expected_path: String) {
    let Ok((path, body)) = read_post(&mut stream).await else {
        let _ = write_response(&mut stream, b"{}").await;
        return;
    };
    let Some(hook) = (path == expected_path).then(|| serde_json::from_slice::<Value>(&body).ok()).flatten() else {
        let _ = write_response(&mut stream, b"{}").await;
        return;
    };
    let (Some(session), Some(tool), Some(input)) = (
        hook.get("session_id").and_then(Value::as_str),
        hook.get("tool_name").and_then(Value::as_str),
        hook.get("tool_input"),
    ) else {
        let _ = write_response(&mut stream, b"{}").await;
        return;
    };
    let suggestions = hook.get("permission_suggestions").and_then(Value::as_array).cloned().unwrap_or_default();
    let request_id = random_uuid();
    let request = claude_request(&request_id, tool, input, !suggestions.is_empty());
    let (reply_tx, mut reply_rx) = oneshot::channel();
    state.lock().await.held.push(HeldPermission {
        session: session.to_owned(),
        request,
        input: input.clone(),
        suggestions,
        reply: reply_tx,
        seen_waiting: false,
    });
    let mut probe = [0u8; 1];
    let body = tokio::select! {
        res = &mut reply_rx => res.unwrap_or_else(|_| b"{}".to_vec()),
        _ = stream.read(&mut probe) => {
            state.lock().await.held.retain(|entry| entry.request.id != request_id);
            return;
        }
    };
    let _ = write_response(&mut stream, &body).await;
}

async fn read_post(stream: &mut TcpStream) -> std::io::Result<(String, Vec<u8>)> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        if let Some(post) = parse_post(&buffer) {
            return Ok(post);
        }
        let count = stream.read(&mut chunk).await?;
        if count == 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "hook closed early"));
        }
        buffer.extend_from_slice(&chunk[..count]);
        if buffer.len() > 8 * 1024 * 1024 {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "hook payload too large"));
        }
    }
}

fn parse_post(received: &[u8]) -> Option<(String, Vec<u8>)> {
    let head_end = received.windows(4).position(|w| w == b"\r\n\r\n")?;
    let mut lines = std::str::from_utf8(&received[..head_end]).ok()?.split("\r\n");
    let path = lines.next()?.split(' ').nth(1)?.to_owned();
    let mut content_length = 0usize;
    for line in lines {
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            content_length = value.trim().parse().ok()?;
        }
    }
    let body = &received[head_end + 4..];
    (body.len() >= content_length).then(|| (path, body[..content_length].to_vec()))
}

async fn write_response(stream: &mut TcpStream, body: &[u8]) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.flush().await
}

fn verdict(
    permission: &HeldPermission,
    decision: Decision,
    text: Option<&str>,
    answers: &[Vec<String>],
) -> Result<Value, AgentError> {
    match decision {
        Decision::Allow => match permission.request.kind {
            RequestKind::Question => Ok(json!({ "behavior": "allow", "updatedInput": answered(permission, answers)? })),
            RequestKind::Plan => Ok(json!({ "behavior": "allow", "updatedInput": permission.input })),
            _ => Ok(json!({ "behavior": "allow" })),
        },
        Decision::AllowSession => {
            let scoped: Vec<Value> = permission
                .suggestions
                .iter()
                .map(|s| {
                    let Some(mut fields) = s.as_object().cloned() else { return s.clone() };
                    fields.insert("destination".into(), Value::String("session".into()));
                    Value::Object(fields)
                })
                .collect();
            Ok(json!({ "behavior": "allow", "updatedPermissions": scoped }))
        }
        Decision::Deny => Ok(json!({ "behavior": "deny", "message": text.unwrap_or("The user declined on their phone.") })),
        Decision::Cancel => Ok(json!({ "behavior": "deny", "message": "The user cancelled on their phone.", "interrupt": true })),
        Decision::AllowAlways => Err(AgentError::ActionFailed("Claude doesn't take an always-allow from Pinnace".into())),
    }
}

fn answered(permission: &HeldPermission, answers: &[Vec<String>]) -> Result<Value, AgentError> {
    let questions = &permission.request.questions;
    if answers.len() != questions.len() {
        return Err(AgentError::ActionFailed("The answers don't match the questions".into()));
    }
    let mut fields = permission
        .input
        .as_object()
        .cloned()
        .ok_or_else(|| AgentError::ActionFailed("Claude's question has no input".into()))?;
    let mut keyed = Map::new();
    for (question, answer) in questions.iter().zip(answers) {
        keyed.entry(question.text.clone()).or_insert_with(|| Value::String(answer.join(", ")));
    }
    fields.insert("answers".into(), Value::Object(keyed));
    Ok(Value::Object(fields))
}

fn claude_request(id: &str, tool: &str, input: &Value, offers_session: bool) -> AgentRequest {
    let approvals = if offers_session {
        vec![Decision::Allow, Decision::AllowSession, Decision::Deny, Decision::Cancel]
    } else {
        vec![Decision::Allow, Decision::Deny, Decision::Cancel]
    };
    match tool {
        "Bash" => new_request(
            id,
            RequestKind::Command,
            input.get("command").and_then(Value::as_str).unwrap_or_default(),
            approvals,
        )
        .with_detail(input.get("description").and_then(Value::as_str).map(ToOwned::to_owned)),
        "Write" | "Edit" | "MultiEdit" => new_request(id, RequestKind::Edit, proposed_change(input), approvals)
            .with_targets(input.get("file_path").and_then(Value::as_str).map(|p| vec![p.to_owned()]).unwrap_or_default()),
        "AskUserQuestion" => {
            let questions = asked_questions(input);
            let summary = questions.iter().map(|q| q.text.as_str()).collect::<Vec<_>>().join("\n");
            new_request(id, RequestKind::Question, summary, vec![Decision::Allow, Decision::Cancel])
                .with_questions(questions)
        }
        "ExitPlanMode" => new_request(
            id,
            RequestKind::Plan,
            input.get("plan").and_then(Value::as_str).unwrap_or_default(),
            vec![Decision::Allow, Decision::Deny, Decision::Cancel],
        ),
        _ => new_request(id, RequestKind::Tool, tool, approvals),
    }
}

fn asked_questions(input: &Value) -> Vec<AgentQuestion> {
    input
        .get("questions")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .map(|question| {
                    let options: Vec<AgentChoice> = question
                        .get("options")
                        .and_then(Value::as_array)
                        .map(|opts| {
                            opts.iter()
                                .map(|opt| {
                                    let label = opt.get("label").and_then(Value::as_str).unwrap_or_default();
                                    AgentChoice {
                                        label: label.to_owned(),
                                        value: label.to_owned(),
                                        detail: opt.get("description").and_then(Value::as_str).map(ToOwned::to_owned),
                                        preview: opt.get("preview").and_then(Value::as_str).map(ToOwned::to_owned),
                                    }
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    AgentQuestion {
                        kind: if options.is_empty() { FieldKind::Text } else { FieldKind::Choice },
                        header: question.get("header").and_then(Value::as_str).unwrap_or_default().to_owned(),
                        text: question.get("question").and_then(Value::as_str).unwrap_or_default().to_owned(),
                        options,
                        multiple: question.get("multiSelect").and_then(Value::as_bool).unwrap_or(false),
                        other: true,
                        secret: false,
                        required: true,
                        preset: None,
                        min: None,
                        max: None,
                        detail: None,
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

fn proposed_change(input: &Value) -> String {
    let mut lines = vec![input.get("file_path").and_then(Value::as_str).unwrap_or_default().to_owned()];
    let edits: Vec<&Value> = input
        .get("edits")
        .and_then(Value::as_array)
        .map(|list| list.iter().collect())
        .unwrap_or_else(|| vec![input]);
    for edit in edits {
        if let Some(old) = edit.get("old_string").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            lines.extend(old.split('\n').map(|line| format!("-{line}")));
        }
        if let Some(new) = edit
            .get("new_string")
            .or_else(|| edit.get("content"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            lines.extend(new.split('\n').map(|line| format!("+{line}")));
        }
    }
    let change = lines.join("\n");
    let limit = 8 * 1024;
    if change.len() <= limit {
        return change;
    }
    let mut end = limit;
    while !change.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n…", &change[..end])
}
