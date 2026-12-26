//! Shared timeline store, JSON helpers, item/request builders, and bounded output buffering for coding-agent adapters.

use std::collections::{HashMap, HashSet};

use pinnace_protocol::codec::{
    AgentItem, AgentQuestion, AgentRequest, AgentTodo, Decision, ItemKind, ItemState, RequestKind,
};
use serde_json::{Map, Value};

/// Output past this many bytes keeps its end, cut cleanly on a UTF-8 character boundary.
pub const OUTPUT_LIMIT: usize = 64 * 1024;

/// Ergonomic typed field lookups on [`serde_json::Value`] objects.
pub(crate) trait ValueExt {
    fn str(&self, key: &str) -> Option<&str>;
    fn str_or<'a>(&'a self, key: &str, default: &'a str) -> &'a str;
    fn string(&self, key: &str) -> Option<String>;
    fn i64(&self, key: &str) -> Option<i64>;
    fn u64(&self, key: &str) -> Option<u64>;
    fn f64(&self, key: &str) -> Option<f64>;
    fn bool(&self, key: &str) -> bool;
    fn arr(&self, key: &str) -> Option<&[Value]>;
    fn obj(&self, key: &str) -> Option<&Map<String, Value>>;
}

impl ValueExt for Value {
    fn str(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(Value::as_str)
    }
    fn str_or<'a>(&'a self, key: &str, default: &'a str) -> &'a str {
        self.str(key).unwrap_or(default)
    }
    fn string(&self, key: &str) -> Option<String> {
        self.str(key).map(ToOwned::to_owned)
    }
    fn i64(&self, key: &str) -> Option<i64> {
        self.get(key).and_then(Value::as_i64)
    }
    fn u64(&self, key: &str) -> Option<u64> {
        self.get(key).and_then(Value::as_u64)
    }
    fn f64(&self, key: &str) -> Option<f64> {
        self.get(key).and_then(Value::as_f64)
    }
    fn bool(&self, key: &str) -> bool {
        self.get(key).and_then(Value::as_bool).unwrap_or(false)
    }
    fn arr(&self, key: &str) -> Option<&[Value]> {
        self.get(key).and_then(Value::as_array).map(Vec::as_slice)
    }
    fn obj(&self, key: &str) -> Option<&Map<String, Value>> {
        self.get(key).and_then(Value::as_object)
    }
}

pub fn clipped_output(output: &str) -> String {
    if output.len() <= OUTPUT_LIMIT {
        return output.to_owned();
    }
    let mut start = output.len() - OUTPUT_LIMIT;
    while !output.is_char_boundary(start) {
        start += 1;
    }
    format!("…\n{}", &output[start..])
}

/// Appends `delta` to `target` in place, compacting from the front only when the buffer grows past twice
/// [`OUTPUT_LIMIT`] so streaming output stays amortized $O(1)$ per chunk.
pub fn append_output(target: &mut Option<String>, delta: &str) {
    if delta.is_empty() {
        return;
    }
    let buf = target.get_or_insert_with(String::new);
    buf.push_str(delta);
    if buf.len() > OUTPUT_LIMIT * 2 {
        let mut cut = buf.len() - OUTPUT_LIMIT;
        while !buf.is_char_boundary(cut) {
            cut += 1;
        }
        buf.replace_range(..cut, "…\n");
    }
}

fn finalize_item(mut item: AgentItem) -> AgentItem {
    if let Some(out) = &item.output
        && out.len() > OUTPUT_LIMIT + 8
    {
        item.output = Some(clipped_output(out));
    }
    item
}

pub fn new_item(id: impl Into<String>, kind: ItemKind, state: ItemState, text: impl Into<String>) -> AgentItem {
    AgentItem {
        id: id.into(),
        kind,
        state,
        text: text.into(),
        detail: None,
        output: None,
        files: Vec::new(),
        images: Vec::new(),
        exit_code: None,
        todos: Vec::new(),
    }
}

pub trait AgentItemExt {
    fn with_detail(self, detail: Option<String>) -> Self;
    fn with_output(self, output: Option<String>) -> Self;
    fn with_files(self, files: Vec<String>) -> Self;
    fn with_images(self, images: Vec<String>) -> Self;
    fn with_exit_code(self, code: Option<i32>) -> Self;
    fn with_todos(self, todos: Vec<AgentTodo>) -> Self;
}

impl AgentItemExt for AgentItem {
    fn with_detail(mut self, detail: Option<String>) -> Self {
        self.detail = detail;
        self
    }
    fn with_output(mut self, output: Option<String>) -> Self {
        self.output = output.filter(|s| !s.is_empty()).map(|s| clipped_output(&s));
        self
    }
    fn with_files(mut self, files: Vec<String>) -> Self {
        self.files = files;
        self
    }
    fn with_images(mut self, images: Vec<String>) -> Self {
        self.images = images;
        self
    }
    fn with_exit_code(mut self, code: Option<i32>) -> Self {
        self.exit_code = code;
        self
    }
    fn with_todos(mut self, todos: Vec<AgentTodo>) -> Self {
        self.todos = todos;
        self
    }
}

pub fn new_request(
    id: impl Into<String>,
    kind: RequestKind,
    text: impl Into<String>,
    decisions: Vec<Decision>,
) -> AgentRequest {
    AgentRequest {
        id: id.into(),
        kind,
        item_id: None,
        text: text.into(),
        detail: None,
        targets: Vec::new(),
        rule: None,
        decisions,
        questions: Vec::new(),
        deadline: None,
    }
}

pub trait AgentRequestExt {
    fn with_item(self, item_id: Option<String>) -> Self;
    fn with_detail(self, detail: Option<String>) -> Self;
    fn with_targets(self, targets: Vec<String>) -> Self;
    fn with_rule(self, rule: Option<String>) -> Self;
    fn with_questions(self, questions: Vec<AgentQuestion>) -> Self;
    fn with_deadline(self, deadline: Option<i64>) -> Self;
}

impl AgentRequestExt for AgentRequest {
    fn with_item(mut self, item_id: Option<String>) -> Self {
        self.item_id = item_id;
        self
    }
    fn with_detail(mut self, detail: Option<String>) -> Self {
        self.detail = detail;
        self
    }
    fn with_targets(mut self, targets: Vec<String>) -> Self {
        self.targets = targets;
        self
    }
    fn with_rule(mut self, rule: Option<String>) -> Self {
        self.rule = rule;
        self
    }
    fn with_questions(mut self, questions: Vec<AgentQuestion>) -> Self {
        self.questions = questions;
        self
    }
    fn with_deadline(mut self, deadline: Option<i64>) -> Self {
        self.deadline = deadline;
        self
    }
}

/// Ordered timeline of [`AgentItem`]s with $O(1)$ lookup by ID and dirty-item tracking for incremental `ThreadUpdate`s.
#[derive(Default)]
pub struct ItemLog {
    items: Vec<AgentItem>,
    index: HashMap<String, usize>,
    dirty: HashSet<usize>,
}

impl ItemLog {
    pub fn as_slice(&self) -> &[AgentItem] {
        &self.items
    }

    pub fn get(&self, id: &str) -> Option<&AgentItem> {
        self.index.get(id).map(|&idx| &self.items[idx])
    }

    pub fn contains(&self, id: &str) -> bool {
        self.index.contains_key(id)
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.index.clear();
        self.dirty.clear();
    }

    pub fn clear_dirty(&mut self) {
        self.dirty.clear();
    }

    pub fn take_all(&mut self) -> Vec<AgentItem> {
        self.index.clear();
        self.dirty.clear();
        std::mem::take(&mut self.items)
    }

    pub fn upsert(&mut self, item: AgentItem) {
        if let Some(&idx) = self.index.get(&item.id) {
            if self.items[idx] == item {
                return;
            }
            self.items[idx] = item;
            self.dirty.insert(idx);
        } else {
            let idx = self.items.len();
            self.index.insert(item.id.clone(), idx);
            self.items.push(item);
            self.dirty.insert(idx);
        }
    }

    pub fn edit(&mut self, id: &str, mutate: impl FnOnce(&mut AgentItem)) -> bool {
        let Some(&idx) = self.index.get(id) else { return false };
        mutate(&mut self.items[idx]);
        self.dirty.insert(idx);
        true
    }

    pub fn take_dirty_filtered(&mut self, mut include: impl FnMut(&AgentItem) -> bool) -> Vec<AgentItem> {
        if self.dirty.is_empty() {
            return Vec::new();
        }
        let mut indices: Vec<usize> = self.dirty.drain().collect();
        indices.sort_unstable();
        indices
            .into_iter()
            .filter_map(|idx| {
                let item = &self.items[idx];
                include(item).then(|| finalize_item(item.clone()))
            })
            .collect()
    }

    pub fn snapshot_filtered(&self, mut include: impl FnMut(&AgentItem) -> bool) -> Vec<AgentItem> {
        self.items
            .iter()
            .filter(|item| include(item))
            .map(|item| finalize_item(item.clone()))
            .collect()
    }

    pub fn current_filtered(&self, mut include: impl FnMut(&AgentItem) -> bool) -> Option<AgentItem> {
        let mut item = self
            .items
            .iter()
            .rev()
            .find(|item| {
                item.kind != ItemKind::Todo
                    && matches!(item.state, ItemState::Running | ItemState::Pending)
                    && include(item)
            })?
            .clone();
        item.output = None;
        Some(item)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_output_bounds_growth_on_utf8_boundaries() {
        let mut buf = None;
        let chunk = "你好世界\n".repeat(4000);
        for _ in 0..8 {
            append_output(&mut buf, &chunk);
        }
        let clipped = clipped_output(buf.as_deref().unwrap());
        assert!(clipped.starts_with("…\n"));
        assert!(clipped.len() <= OUTPUT_LIMIT + 8);
    }

    #[test]
    fn item_log_indexes_and_tracks_dirty_in_order() {
        let mut log = ItemLog::default();
        log.upsert(new_item("a", ItemKind::User, ItemState::Done, "hi"));
        log.upsert(new_item("b", ItemKind::Command, ItemState::Running, "cargo test"));
        assert_eq!(log.take_dirty_filtered(|_| true).len(), 2);
        log.upsert(new_item("a", ItemKind::User, ItemState::Done, "hi"));
        assert!(log.take_dirty_filtered(|_| true).is_empty());
        log.edit("b", |item| append_output(&mut item.output, "ok"));
        let dirty = log.take_dirty_filtered(|_| true);
        assert_eq!(dirty.len(), 1);
        assert_eq!(dirty[0].id, "b");
        assert_eq!(dirty[0].output.as_deref(), Some("ok"));
    }
}
