//! Translates Codex server JSON-RPC approval/question/elicitation requests into protocol `AgentRequest`s and answers.

use std::collections::HashMap;

use pinnace_protocol::codec::{AgentChoice, AgentQuestion, AgentRequest, Decision, FieldKind, RequestKind};
use serde_json::{Map, Value, json};

use crate::agents::items::{AgentRequestExt, ValueExt, new_request};
use crate::agents::{AgentError, now_ms};

#[derive(Debug, Clone)]
pub enum Ask {
    Fixed(HashMap<Decision, Value>),
    Questions(Vec<String>),
    Form(Vec<FormField>),
}

#[derive(Debug, Clone)]
pub struct FormField {
    pub key: String,
    pub question: AgentQuestion,
}

#[derive(Debug, Clone)]
pub struct HeldRequest {
    pub daemon_id: Value,
    pub thread_id: String,
    pub request: AgentRequest,
    pub ask: Ask,
}

const STANDARD_DECISIONS: &[Decision] = &[Decision::Allow, Decision::AllowSession, Decision::Deny, Decision::Cancel];

pub fn held_request(
    daemon_id: Value,
    method: &str,
    params: &Value,
    host_id: String,
    files: impl FnOnce(&str, &str) -> Vec<String>,
) -> Option<HeldRequest> {
    match method {
        "item/commandExecution/requestApproval" => command_request(daemon_id, params, host_id),
        "item/fileChange/requestApproval" => {
            let (thread_id, item_id) = (params.str("threadId")?, params.str("itemId")?);
            let targets = files(thread_id, item_id);
            Some(file_request(daemon_id, thread_id.to_owned(), item_id.to_owned(), params, host_id, targets))
        }
        "item/permissions/requestApproval" => permissions_request(daemon_id, params, host_id),
        "item/tool/requestUserInput" => user_input_request(daemon_id, params, host_id),
        "mcpServer/elicitation/request" => elicitation_request(daemon_id, params, host_id),
        "execCommandApproval" => {
            let thread_id = params.string("conversationId")?;
            let text = params
                .arr("command")
                .map(|arr| arr.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "))
                .unwrap_or_default();
            Some(HeldRequest {
                daemon_id,
                thread_id,
                request: new_request(host_id, RequestKind::Command, text, STANDARD_DECISIONS.to_vec())
                    .with_detail(params.string("reason"))
                    .with_targets(params.string("cwd").into_iter().collect()),
                ask: Ask::Fixed(legacy_results()),
            })
        }
        "applyPatchApproval" => {
            let thread_id = params.string("conversationId")?;
            let mut targets: Vec<String> = params
                .obj("fileChanges")
                .map(|obj| obj.keys().cloned().collect())
                .unwrap_or_default();
            targets.sort();
            Some(HeldRequest {
                daemon_id,
                thread_id,
                request: new_request(host_id, RequestKind::Edit, "", STANDARD_DECISIONS.to_vec())
                    .with_detail(params.string("reason"))
                    .with_targets(targets),
                ask: Ask::Fixed(legacy_results()),
            })
        }
        _ => None,
    }
}

pub fn response(ask: &Ask, decision: Decision, answers: &[Vec<String>]) -> Result<Value, AgentError> {
    match ask {
        Ask::Fixed(results) => results
            .get(&decision)
            .cloned()
            .ok_or_else(|| AgentError::ActionFailed("This request doesn't take that answer".into())),
        Ask::Questions(ids) => {
            if decision != Decision::Allow {
                return Ok(json!({ "answers": {} }));
            }
            if answers.len() != ids.len() {
                return Err(AgentError::ActionFailed("The answers don't match the questions".into()));
            }
            let replies: Map<String, Value> = ids
                .iter()
                .zip(answers)
                .map(|(id, answer)| (id.clone(), json!({ "answers": answer })))
                .collect();
            Ok(json!({ "answers": replies }))
        }
        Ask::Form(fields) => match decision {
            Decision::Allow => Ok(json!({ "action": "accept", "content": form_content(fields, answers)? })),
            Decision::Deny => Ok(json!({ "action": "decline" })),
            _ => Ok(json!({ "action": "cancel" })),
        },
    }
}

fn standard_results() -> HashMap<Decision, Value> {
    HashMap::from([
        (Decision::Allow, json!({ "decision": "accept" })),
        (Decision::AllowSession, json!({ "decision": "acceptForSession" })),
        (Decision::Deny, json!({ "decision": "decline" })),
        (Decision::Cancel, json!({ "decision": "cancel" })),
    ])
}

fn legacy_results() -> HashMap<Decision, Value> {
    HashMap::from([
        (Decision::Allow, json!({ "decision": "approved" })),
        (Decision::AllowSession, json!({ "decision": "approved_for_session" })),
        (Decision::Deny, json!({ "decision": "denied" })),
        (Decision::Cancel, json!({ "decision": "abort" })),
    ])
}

fn command_request(daemon_id: Value, params: &Value, host_id: String) -> Option<HeldRequest> {
    let (thread_id, item_id) = (params.string("threadId")?, params.string("itemId")?);
    let mut results = standard_results();
    if let Some(always) = allow_always(params) {
        results.insert(Decision::AllowAlways, json!({ "decision": always }));
    }
    let decisions = [Decision::Allow, Decision::AllowSession, Decision::AllowAlways, Decision::Deny, Decision::Cancel]
        .into_iter()
        .filter(|d| results.contains_key(d))
        .collect();
    let targets = params
        .get("networkApprovalContext")
        .and_then(|ctx| ctx.string("host"))
        .into_iter()
        .collect();
    let rule = params
        .arr("proposedExecpolicyAmendment")
        .map(|arr| arr.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "));
    Some(HeldRequest {
        daemon_id,
        thread_id,
        request: new_request(host_id, RequestKind::Command, params.str_or("command", ""), decisions)
            .with_item(Some(item_id))
            .with_detail(params.string("reason"))
            .with_targets(targets)
            .with_rule(rule),
        ask: Ask::Fixed(results),
    })
}

fn allow_always(params: &Value) -> Option<Value> {
    if params.get("networkApprovalContext").is_some_and(|v| !v.is_null()) {
        let amendment = params.arr("proposedNetworkPolicyAmendments")?.first()?;
        return Some(json!({
            "applyNetworkPolicyAmendment": {
                "network_policy_amendment": {
                    "action": amendment.str("action")?,
                    "host": amendment.str("host")?,
                }
            }
        }));
    }
    let prefix = params.arr("proposedExecpolicyAmendment")?;
    Some(json!({ "acceptWithExecpolicyAmendment": { "execpolicy_amendment": prefix } }))
}

fn file_request(
    daemon_id: Value,
    thread_id: String,
    item_id: String,
    params: &Value,
    host_id: String,
    targets: Vec<String>,
) -> HeldRequest {
    let mut parts = Vec::new();
    if let Some(reason) = params.string("reason") {
        parts.push(reason);
    }
    if let Some(root) = params.str("grantRoot") {
        parts.push(format!("grant root: {root}"));
    }
    HeldRequest {
        daemon_id,
        thread_id,
        request: new_request(host_id, RequestKind::Edit, "", STANDARD_DECISIONS.to_vec())
            .with_item(Some(item_id))
            .with_detail((!parts.is_empty()).then(|| parts.join("\n")))
            .with_targets(targets),
        ask: Ask::Fixed(standard_results()),
    }
}

fn permissions_request(daemon_id: Value, params: &Value, host_id: String) -> Option<HeldRequest> {
    let (thread_id, item_id) = (params.string("threadId")?, params.string("itemId")?);
    let permissions = params.get("permissions")?.clone();
    let mut paths = Vec::new();
    if let Some(fs) = permissions.get("fileSystem") {
        for key in ["read", "write"] {
            if let Some(arr) = fs.arr(key) {
                paths.extend(arr.iter().filter_map(Value::as_str).map(ToOwned::to_owned));
            }
        }
    }
    if permissions.get("network").is_some_and(|n| n.bool("enabled")) {
        paths.push("network".into());
    }
    let results = HashMap::from([
        (Decision::Allow, json!({ "permissions": permissions, "scope": "turn" })),
        (Decision::AllowSession, json!({ "permissions": permissions, "scope": "session" })),
        (Decision::Deny, json!({ "permissions": {} })),
    ]);
    Some(HeldRequest {
        daemon_id,
        thread_id,
        request: new_request(
            host_id,
            RequestKind::Access,
            "",
            vec![Decision::Allow, Decision::AllowSession, Decision::Deny],
        )
        .with_item(Some(item_id))
        .with_detail(params.string("reason"))
        .with_targets(paths),
        ask: Ask::Fixed(results),
    })
}

fn user_input_request(daemon_id: Value, params: &Value, host_id: String) -> Option<HeldRequest> {
    let (thread_id, item_id) = (params.string("threadId")?, params.string("itemId")?);
    let list = params.arr("questions")?;
    let mut ids = Vec::with_capacity(list.len());
    let mut questions = Vec::with_capacity(list.len());
    for entry in list {
        ids.push(entry.string("id")?);
        let options: Vec<AgentChoice> = entry
            .arr("options")
            .unwrap_or(&[])
            .iter()
            .map(|opt| {
                let label = opt.str_or("label", "");
                AgentChoice {
                    label: label.to_owned(),
                    value: label.to_owned(),
                    detail: opt.string("description"),
                    preview: None,
                }
            })
            .collect();
        questions.push(AgentQuestion {
            kind: if options.is_empty() { FieldKind::Text } else { FieldKind::Choice },
            header: entry.str_or("header", "").to_owned(),
            text: entry.str_or("question", "").to_owned(),
            options,
            multiple: false,
            other: entry.bool("isOther"),
            secret: entry.bool("isSecret"),
            required: true,
            preset: None,
            min: None,
            max: None,
            detail: None,
        });
    }
    let summary = questions.iter().map(|q| q.text.as_str()).collect::<Vec<_>>().join("\n");
    let deadline = params.i64("autoResolutionMs").map(|ms| now_ms() + ms);
    Some(HeldRequest {
        daemon_id,
        thread_id,
        request: new_request(host_id, RequestKind::Question, summary, vec![Decision::Allow, Decision::Cancel])
            .with_item(Some(item_id))
            .with_questions(questions)
            .with_deadline(deadline),
        ask: Ask::Questions(ids),
    })
}

fn elicitation_request(daemon_id: Value, params: &Value, host_id: String) -> Option<HeldRequest> {
    let thread_id = params.string("threadId")?;
    let server_name = params.string("serverName");
    let message = params.str_or("message", "");
    let decisions = vec![Decision::Allow, Decision::Deny, Decision::Cancel];
    match params.str("mode")? {
        "url" => {
            let results = HashMap::from([
                (Decision::Allow, json!({ "action": "accept" })),
                (Decision::Deny, json!({ "action": "decline" })),
                (Decision::Cancel, json!({ "action": "cancel" })),
            ]);
            Some(HeldRequest {
                daemon_id,
                thread_id,
                request: new_request(host_id, RequestKind::Mcp, message, decisions)
                    .with_detail(server_name)
                    .with_targets(params.string("url").into_iter().collect()),
                ask: Ask::Fixed(results),
            })
        }
        "form" | "openai/form" | "openaiForm" => {
            let schema = params.get("requestedSchema");
            let required: Vec<&str> = schema
                .and_then(|s| s.arr("required"))
                .map(|arr| arr.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            let mut entries: Vec<(&String, &Value)> = schema
                .and_then(|s| s.obj("properties"))
                .map(|obj| obj.iter().collect())
                .unwrap_or_default();
            entries.sort_by_key(|(key, _)| *key);
            let fields: Vec<FormField> = entries
                .into_iter()
                .map(|(key, prop)| form_field(key, prop, required.contains(&key.as_str())))
                .collect();
            let questions = fields.iter().map(|f| f.question.clone()).collect();
            Some(HeldRequest {
                daemon_id,
                thread_id,
                request: new_request(host_id, RequestKind::Mcp, message, decisions)
                    .with_detail(server_name)
                    .with_questions(questions),
                ask: Ask::Form(fields),
            })
        }
        _ => None,
    }
}

fn form_field(key: &str, prop: &Value, required: bool) -> FormField {
    let options = property_choices(prop);
    let prop_type = prop.str("type");
    let kind = if !options.is_empty() {
        FieldKind::Choice
    } else {
        match prop_type {
            Some("boolean") => FieldKind::Bool,
            Some("number" | "integer") => FieldKind::Number,
            _ => FieldKind::Text,
        }
    };
    let constraints: Vec<String> = ["format", "minLength", "maxLength", "minItems", "maxItems"]
        .into_iter()
        .filter_map(|field| {
            let value = prop.get(field).filter(|v| !v.is_null())?;
            let rendered = value.as_str().map(ToOwned::to_owned).unwrap_or_else(|| value.to_string());
            Some(format!("{field} {rendered}"))
        })
        .collect();
    let preset = prop.get("default").and_then(|v| match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    });
    FormField {
        key: key.to_owned(),
        question: AgentQuestion {
            kind,
            header: prop.str_or("title", key).to_owned(),
            text: prop.str_or("description", "").to_owned(),
            options,
            multiple: prop_type == Some("array"),
            other: false,
            secret: false,
            required,
            preset,
            min: prop.f64("minimum"),
            max: prop.f64("maximum"),
            detail: (!constraints.is_empty()).then(|| constraints.join(", ")),
        },
    }
}

fn property_choices(prop: &Value) -> Vec<AgentChoice> {
    let items = prop.get("items");
    if let Some(values) = items.and_then(|i| i.arr("enum")).or_else(|| prop.arr("enum")) {
        return values
            .iter()
            .filter_map(Value::as_str)
            .map(|v| AgentChoice { label: v.to_owned(), value: v.to_owned(), detail: None, preview: None })
            .collect();
    }
    [items.and_then(|i| i.arr("oneOf")), items.and_then(|i| i.arr("anyOf")), prop.arr("oneOf")]
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|opt| {
            let val = opt.str("const")?;
            Some(AgentChoice {
                label: opt.str_or("title", val).to_owned(),
                value: val.to_owned(),
                detail: None,
                preview: None,
            })
        })
        .collect()
}

fn form_content(fields: &[FormField], answers: &[Vec<String>]) -> Result<Value, AgentError> {
    if answers.len() != fields.len() {
        return Err(AgentError::ActionFailed("The answers don't match the form".into()));
    }
    let mut map = Map::new();
    for (field, answer) in fields.iter().zip(answers) {
        if let Some(value) = form_value(&field.question, answer)? {
            map.insert(field.key.clone(), value);
        }
    }
    Ok(Value::Object(map))
}

fn form_value(question: &AgentQuestion, answer: &[String]) -> Result<Option<Value>, AgentError> {
    let values: Vec<&str> = answer.iter().map(String::as_str).filter(|s| !s.is_empty()).collect();
    if question.multiple {
        return Ok((!values.is_empty()).then(|| Value::Array(values.into_iter().map(|s| Value::String(s.to_owned())).collect())));
    }
    let Some(&first) = values.first() else { return Ok(None) };
    match question.kind {
        FieldKind::Text | FieldKind::Choice => Ok(Some(Value::String(first.to_owned()))),
        FieldKind::Bool => Ok(Some(Value::Bool(first == "true"))),
        FieldKind::Number => {
            if let Ok(integer) = first.parse::<i64>() {
                Ok(Some(json!(integer)))
            } else if let Ok(number) = first.parse::<f64>()
                && let Some(n) = serde_json::Number::from_f64(number)
            {
                Ok(Some(Value::Number(n)))
            } else {
                Err(AgentError::ActionFailed(format!("{} isn't a number", question.header)))
            }
        }
    }
}
