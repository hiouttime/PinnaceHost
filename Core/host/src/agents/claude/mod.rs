//! Claude Code adapter reading transcripts under `~/.claude/projects`, live session entries under `~/.claude/sessions`,
//! and driving interactive `claude` sessions through [`PtyPool`].

pub mod hooks;
pub mod transcript;

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use pinnace_protocol::codec::{
    AgentCapability, AgentConfigOption, AgentItem, AgentOptionChoice, AgentOptionRole, AgentRequest, AgentSettingValue,
    AgentSettings, AgentStatus, AgentThread, AgentUsage, Decision, Failure, QueuedPrompt, ThreadState,
};
use serde_json::Value;
use tokio::sync::mpsc;

use crate::agents::items::ValueExt;
use crate::agents::pty::PtyPool;
use crate::agents::{
    AgentError, AgentPlugin, ThreadUpdate, home_dir, locked, now_secs, process_alive, random_uuid, signal_process,
};
use hooks::ClaudeHooks;
use transcript::{ClaudeTranscript, normalize_permission_mode};

const LIST_LIMIT: usize = 60;
const LIST_TAIL: u64 = 128 * 1024;
const WATCH_TAIL: u64 = 4 * 1024 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(300);
const LAUNCH_POLLS: usize = 80;
const LAUNCH_POLL: Duration = Duration::from_millis(250);
const RELEASE_POLLS: usize = 50;
const RELEASE_POLL: Duration = Duration::from_millis(100);
const KEEP_POLL: Duration = Duration::from_millis(500);
const SETTLED_POLLS: usize = 3;
const MISSING_POLLS: usize = 5;
const PROMPT_GRACE_SECS: i64 = 10;

pub const PERMISSION_MODE_KEY: &str = "permission_mode";

#[derive(Clone)]
struct ThreadSummary {
    title: String,
    cwd: Option<String>,
    model: Option<String>,
    permission_mode: Option<String>,
    usage: Option<AgentUsage>,
    unread: Vec<QueuedPrompt>,
    current: Option<AgentItem>,
}

impl ThreadSummary {
    fn from_transcript(t: &ClaudeTranscript) -> Self {
        ThreadSummary {
            title: t.title(),
            cwd: t.cwd.clone(),
            model: t.model.clone(),
            permission_mode: t.permission_mode.clone(),
            usage: t.usage.clone(),
            unread: t.unread.clone(),
            current: t.current(),
        }
    }
}

struct CachedSummary {
    stamp: (i64, u64),
    summary: ThreadSummary,
}

struct CachedSession {
    stamp: (Option<SystemTime>, u64),
    parsed: Option<LiveSession>,
}

pub struct ClaudePlugin {
    me: Weak<Self>,
    root: Option<PathBuf>,
    ptys: Arc<PtyPool>,
    hooks: ClaudeHooks,
    queue: ClaudeQueue,
    summaries: Mutex<HashMap<PathBuf, CachedSummary>>,
    sessions_cache: Mutex<HashMap<PathBuf, CachedSession>>,
}

impl ClaudePlugin {
    pub fn new() -> Arc<Self> {
        Self::with_root(home_dir().map(|home| home.join(".claude")))
    }

    pub fn with_root(root: Option<PathBuf>) -> Arc<Self> {
        Arc::new_cyclic(|me| ClaudePlugin {
            me: me.clone(),
            root,
            ptys: Arc::new(PtyPool::default()),
            hooks: ClaudeHooks::default(),
            queue: ClaudeQueue::default(),
            summaries: Mutex::new(HashMap::new()),
            sessions_cache: Mutex::new(HashMap::new()),
        })
    }

    fn arc(&self) -> Arc<Self> {
        self.me.upgrade().expect("ClaudePlugin alive")
    }

    fn projects_dir(&self) -> Option<PathBuf> {
        self.root.as_ref().map(|root| root.join("projects"))
    }

    fn sessions_dir(&self) -> Option<PathBuf> {
        self.root.as_ref().map(|root| root.join("sessions"))
    }

    fn all_transcripts(&self) -> Vec<(i64, u64, PathBuf)> {
        let Some(projects) = self.projects_dir() else { return Vec::new() };
        let Ok(folders) = std::fs::read_dir(projects) else { return Vec::new() };
        let mut files = Vec::new();
        for folder in folders.flatten() {
            let Ok(entries) = std::fs::read_dir(folder.path()) else { continue };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|ext| ext.to_str()) == Some("jsonl")
                    && let Ok(meta) = entry.metadata()
                {
                    let mtime = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map_or(0, |d| d.as_secs() as i64);
                    files.push((mtime, meta.len(), path));
                }
            }
        }
        files
    }

    fn find_transcript(&self, id: &str) -> Option<PathBuf> {
        let filename = format!("{id}.jsonl");
        std::fs::read_dir(self.projects_dir()?)
            .ok()?
            .flatten()
            .map(|folder| folder.path().join(&filename))
            .find(|candidate| candidate.is_file())
    }

    /// Reads `~/.claude/sessions/*.json`, caching parsed JSON by `(mtime, size)` so idle 300ms polls do zero file reads
    /// or JSON parses and only verify PID liveness via `process_alive`.
    fn live_sessions(&self) -> HashMap<String, Vec<LiveSession>> {
        let Some(dir) = self.sessions_dir() else { return HashMap::new() };
        let Ok(entries) = std::fs::read_dir(dir) else { return HashMap::new() };
        let mut cache = locked(&self.sessions_cache);
        let mut seen = HashSet::new();
        let mut grouped: HashMap<String, Vec<LiveSession>> = HashMap::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            let stamp = (meta.modified().ok(), meta.len());
            seen.insert(path.clone());
            let parsed = match cache.get(&path) {
                Some(cached) if cached.stamp == stamp => cached.parsed.clone(),
                _ => {
                    let next = std::fs::read(&path)
                        .ok()
                        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                        .and_then(|json| LiveSession::parse(&json));
                    cache.insert(path, CachedSession { stamp, parsed: next.clone() });
                    next
                }
            };
            if let Some(live) = parsed
                && process_alive(live.pid, live.started_at_secs)
            {
                grouped.entry(live.session.clone()).or_default().push(live);
            }
        }
        cache.retain(|path, _| seen.contains(path));
        grouped
    }

    fn others(&self, id: &str) -> Vec<LiveSession> {
        let held = self.ptys.pid_of(id);
        self.live_sessions()
            .remove(id)
            .unwrap_or_default()
            .into_iter()
            .filter(|live| Some(live.pid) != held)
            .collect()
    }

    async fn open_requests(&self, sessions: &HashMap<String, Vec<LiveSession>>) -> HashMap<String, Vec<AgentRequest>> {
        let waiting: HashSet<String> = sessions
            .iter()
            .filter(|(_, lives)| lives.iter().any(|live| live.state == ThreadState::Waiting))
            .map(|(id, _)| id.clone())
            .collect();
        self.hooks.settle(&waiting).await;
        self.hooks.pending().await
    }

    #[allow(clippy::too_many_arguments)]
    fn build_thread(
        &self,
        id: String,
        updated_at: i64,
        summary: &ThreadSummary,
        sessions: &HashMap<String, Vec<LiveSession>>,
        held: &HashMap<String, u32>,
        requests: &HashMap<String, Vec<AgentRequest>>,
        queued: &HashMap<String, Vec<QueuedPrompt>>,
    ) -> AgentThread {
        let lives = sessions.get(&id).map(Vec::as_slice).unwrap_or(&[]);
        let held_pid = held.get(&id).copied();
        let others: Vec<&LiveSession> = lives.iter().filter(|live| Some(live.pid) != held_pid).collect();
        let live = lives.iter().find(|e| e.state != ThreadState::Done).or_else(|| lives.first());
        let state = live.map_or(ThreadState::Done, |e| e.state);
        let mut combined_queued = if held_pid.is_some() { summary.unread.clone() } else { Vec::new() };
        if let Some(extra) = queued.get(&id) {
            combined_queued.extend(extra.iter().cloned());
        }
        let options = summary
            .permission_mode
            .iter()
            .map(|mode| AgentSettingValue { key: PERMISSION_MODE_KEY.into(), value: mode.clone() })
            .collect();
        let in_terminal = others.iter().any(|e| e.terminal) && others.iter().all(|e| e.terminal || e.desktop);
        AgentThread {
            provider: "claude".into(),
            id: id.clone(),
            title: summary.title.clone(),
            cwd: summary.cwd.clone(),
            updated_at,
            app_path: None,
            read_only: !others.iter().all(|e| e.desktop),
            settings: AgentSettings { model: summary.model.clone(), effort: None, options },
            status: AgentStatus {
                state,
                current: (state == ThreadState::Running).then(|| summary.current.clone()).flatten(),
                text: live.and_then(|e| e.text.clone()),
                requests: requests.get(&id).cloned().unwrap_or_default(),
                usage: summary.usage.clone(),
                goal: None,
                elsewhere: !others.iter().all(|e| e.idle()),
                queued: combined_queued,
            },
            in_terminal,
            capabilities: claude_capabilities(),
            config_options: claude_config_options(),
        }
    }

    async fn end_sessions(&self, others: &[LiveSession]) -> Result<(), AgentError> {
        for live in others {
            let _ = signal_process(live.pid, live.desktop);
        }
        for _ in 0..RELEASE_POLLS {
            if others.iter().all(|live| !process_alive(live.pid, live.started_at_secs)) {
                return Ok(());
            }
            tokio::time::sleep(RELEASE_POLL).await;
        }
        Err(AgentError::ActionFailed("The other Claude kept the session".into()))
    }

    async fn hold(&self, id: &str, mode: Option<&str>) -> Result<(), AgentError> {
        if let Some(mode) = mode {
            self.restart(id, mode).await?;
        }
        if !self.ptys.contains(id) {
            self.take(id, mode).await?;
        }
        Ok(())
    }

    async fn take(&self, id: &str, mode: Option<&str>) -> Result<(), AgentError> {
        let others = self.live_sessions().remove(id).unwrap_or_default();
        if !others.iter().all(LiveSession::releasable) {
            return Err(AgentError::ReadOnly);
        }
        self.end_sessions(&others).await?;
        let path = self.find_transcript(id).ok_or_else(|| AgentError::ThreadNotFound(id.to_owned()))?;
        let (transcript, _) = ClaudeTranscript::load(&path, WATCH_TAIL)
            .map_err(|error| AgentError::ActionFailed(error.to_string()))?;
        let folder = transcript
            .cwd
            .as_deref()
            .ok_or_else(|| AgentError::ActionFailed("This session doesn't say which folder it ran in".into()))?;
        self.launch(id, folder, mode, resumption_args(id, transcript.effort.as_deref()))
            .await
    }

    async fn restart(&self, id: &str, mode: &str) -> Result<(), AgentError> {
        let (Some(pid), Some((folder, launched_mode))) = (self.ptys.pid_of(id), self.ptys.launch_info(id)) else {
            return Ok(());
        };
        let is_done = self
            .live_sessions()
            .get(id)
            .and_then(|lives| lives.iter().find(|e| e.pid == pid))
            .is_some_and(|e| e.state == ThreadState::Done);
        if !is_done {
            return Ok(());
        }
        let path = self.find_transcript(id);
        let current = path
            .as_ref()
            .and_then(|file| ClaudeTranscript::load(file, LIST_TAIL).ok().and_then(|(t, _)| t.permission_mode));
        if current.as_deref().or(launched_mode.as_deref()) == Some(mode) {
            return Ok(());
        }
        self.ptys.stop(id);
        for _ in 0..RELEASE_POLLS {
            if !self.ptys.contains(id) {
                break;
            }
            tokio::time::sleep(RELEASE_POLL).await;
        }
        if self.ptys.contains(id) {
            return Err(AgentError::ActionFailed("Claude didn't stop to change its mode".into()));
        }
        let args = match path.and_then(|file| ClaudeTranscript::load(&file, WATCH_TAIL).ok()) {
            Some((transcript, _)) => resumption_args(id, transcript.effort.as_deref()),
            None => vec!["--session-id".into(), id.to_owned()],
        };
        self.launch(id, &folder, Some(mode), args).await
    }

    async fn launch(&self, id: &str, folder: &str, mode: Option<&str>, mut args: Vec<String>) -> Result<(), AgentError> {
        let settings = self.hooks.settings().await?;
        if let Some(mode) = mode {
            args.extend(["--permission-mode".into(), mode.to_owned()]);
        }
        args.extend(["--settings".into(), settings]);
        let pid = self.ptys.spawn(id, folder, mode.map(ToOwned::to_owned), "claude", &args)?;
        for _ in 0..LAUNCH_POLLS {
            let ready = self
                .live_sessions()
                .get(id)
                .is_some_and(|lives| lives.iter().any(|e| e.pid == pid && e.ready));
            if ready {
                let plugin = self.arc();
                let session_id = id.to_owned();
                tokio::spawn(async move {
                    plugin.keep(&session_id, pid).await;
                });
                return Ok(());
            }
            tokio::time::sleep(LAUNCH_POLL).await;
        }
        self.ptys.stop(id);
        Err(AgentError::ActionFailed(format!(
            "Claude didn't start in {folder}. If it asks to trust the folder, run `claude` there once."
        )))
    }

    async fn keep(&self, id: &str, pid: u32) {
        let mut working = false;
        let mut worked_at = i64::MIN;
        let launched_at = now_secs();
        while self.ptys.pid_of(id) == Some(pid) {
            tokio::time::sleep(KEEP_POLL).await;
            let lives = self.live_sessions().remove(id).unwrap_or_default();
            let Some(ours) = lives.iter().find(|e| e.pid == pid) else { continue };
            if ours.state != ThreadState::Done {
                working = true;
                continue;
            }
            if working {
                worked_at = now_secs();
            }
            working = false;
            let others: Vec<&LiveSession> = lives.iter().filter(|e| e.pid != pid).collect();
            if others.iter().any(|e| e.desktop && !e.ready) {
                continue;
            }
            for other in &others {
                if other.releasable() && other.started_at_secs < worked_at {
                    let _ = signal_process(other.pid, other.desktop);
                }
            }
            let awaits_prompt = worked_at == i64::MIN && now_secs() < launched_at + PROMPT_GRACE_SECS;
            if !(self.ptys.is_watched(id) || awaits_prompt) || !others.iter().all(|e| e.releasable()) {
                self.ptys.stop(id);
                return;
            }
        }
    }

    async fn deliver(&self, id: String) {
        let mut settled = 0usize;
        while !self.queue.waiting(&id).is_empty() {
            tokio::time::sleep(KEEP_POLL).await;
            settled = if self.others(&id).iter().all(LiveSession::releasable) { settled + 1 } else { 0 };
            if settled < SETTLED_POLLS {
                continue;
            }
            let mode = self.queue.mode(&id);
            match self.hold(&id, mode.as_deref()).await {
                Ok(()) => {}
                Err(AgentError::ReadOnly) => {
                    settled = 0;
                    continue;
                }
                Err(error) => {
                    self.queue.fail(&id, error.to_failure());
                    return;
                }
            }
            let prompts = self.queue.waiting(&id);
            if prompts.is_empty() {
                return;
            }
            let combined = prompts.iter().map(|p| p.text.as_str()).collect::<Vec<_>>().join("\n\n");
            if let Err(error) = self.ptys.write(&id, &format!("\u{1b}[200~{combined}\u{1b}[201~\r")) {
                self.queue.fail(&id, error.to_failure());
                return;
            }
            let ids: Vec<String> = prompts.into_iter().map(|p| p.id).collect();
            self.queue.remove(&ids, &id);
        }
    }

    fn spawn_follow(self: Arc<Self>, id: String, tx: mpsc::Sender<Result<ThreadUpdate, AgentError>>) {
        tokio::spawn(async move {
            self.ptys.set_watched(&id, true);
            let mut found = self.find_transcript(&id);
            let mut missing = 0usize;
            while found.is_none() && missing < MISSING_POLLS {
                tokio::time::sleep(POLL_INTERVAL).await;
                if tx.is_closed() {
                    return;
                }
                missing = if self.ptys.contains(&id) { 0 } else { missing + 1 };
                found = self.find_transcript(&id);
            }
            let Some(path) = found else {
                let _ = tx.send(Err(AgentError::ThreadNotFound(id))).await;
                return;
            };
            let (mut transcript, mut offset) = match ClaudeTranscript::load(&path, WATCH_TAIL) {
                Ok(loaded) => loaded,
                Err(error) => {
                    let _ = tx.send(Err(AgentError::ActionFailed(error.to_string()))).await;
                    return;
                }
            };
            let held = self.ptys.pids();
            let sessions = self.live_sessions();
            let requests = self.open_requests(&sessions).await;
            let summary = ThreadSummary::from_transcript(&transcript);
            let mtime = modified_secs(&path);
            let mut thread =
                self.build_thread(id.clone(), mtime, &summary, &sessions, &held, &requests, &self.queue.prompts());
            let snapshot_items = transcript.snapshot();
            transcript.clear_changed();
            if tx
                .send(Ok(ThreadUpdate { thread: thread.clone(), reset: true, items: snapshot_items }))
                .await
                .is_err()
            {
                return;
            }

            while !tx.is_closed() {
                tokio::time::sleep(POLL_INTERVAL).await;
                let meta = std::fs::metadata(&path).ok();
                let mtime = meta
                    .as_ref()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(thread.updated_at, |d| d.as_secs() as i64);
                if meta.is_some_and(|m| m.len() > offset) {
                    match transcript::read_records(&path, offset, None, false) {
                        Ok((records, next_offset)) => {
                            for record in records {
                                transcript.absorb(&record);
                            }
                            offset = next_offset;
                        }
                        Err(error) => {
                            let _ = tx.send(Err(AgentError::ActionFailed(error.to_string()))).await;
                            return;
                        }
                    }
                }
                let held = self.ptys.pids();
                let sessions = self.live_sessions();
                let requests = self.open_requests(&sessions).await;
                let summary = ThreadSummary::from_transcript(&transcript);
                let next_thread =
                    self.build_thread(id.clone(), mtime, &summary, &sessions, &held, &requests, &self.queue.prompts());
                let items = transcript.take_changed();
                if next_thread == thread && items.is_empty() {
                    continue;
                }
                thread = next_thread;
                if tx
                    .send(Ok(ThreadUpdate { thread: thread.clone(), reset: false, items }))
                    .await
                    .is_err()
                {
                    return;
                }
            }
        });
    }
}

fn claude_capabilities() -> Vec<AgentCapability> {
    vec![AgentCapability::TakeOver, AgentCapability::Unqueue]
}

fn claude_config_options() -> Vec<AgentConfigOption> {
    vec![AgentConfigOption {
        id: PERMISSION_MODE_KEY.into(),
        role: AgentOptionRole::Permissions,
        label: None,
        choices: vec![
            AgentOptionChoice { id: "manual".into(), name: "Manual".into(), detail: None },
            AgentOptionChoice { id: "acceptEdits".into(), name: "Accept edits".into(), detail: None },
            AgentOptionChoice { id: "plan".into(), name: "Plan".into(), detail: None },
            AgentOptionChoice { id: "auto".into(), name: "Auto".into(), detail: None },
        ],
        default_value: None,
    }]
}

#[async_trait]
impl AgentPlugin for ClaudePlugin {
    fn provider(&self) -> &str {
        "claude"
    }

    fn is_installed(&self) -> bool {
        self.projects_dir().is_some_and(|dir| dir.exists())
    }

    fn capabilities(&self) -> Vec<AgentCapability> {
        claude_capabilities()
    }

    fn config_options(&self) -> Vec<AgentConfigOption> {
        claude_config_options()
    }

    async fn threads(&self) -> Result<Vec<AgentThread>, AgentError> {
        let sessions = self.live_sessions();
        let held = self.ptys.pids();
        let requests = self.open_requests(&sessions).await;
        let queued = self.queue.prompts();
        let mut files = self.all_transcripts();
        files.sort_unstable_by(|a, b| b.0.cmp(&a.0));

        let mut active_paths = HashSet::with_capacity(LIST_LIMIT);
        let mut threads = Vec::with_capacity(files.len().min(LIST_LIMIT));
        for (mtime, size, path) in files.into_iter().take(LIST_LIMIT) {
            let stamp = (mtime, size);
            let cached = locked(&self.summaries)
                .get(&path)
                .filter(|c| c.stamp == stamp)
                .map(|c| c.summary.clone());
            let summary = match cached {
                Some(hit) => hit,
                None => {
                    let Ok((transcript, _)) = ClaudeTranscript::load(&path, LIST_TAIL) else { continue };
                    let fresh = ThreadSummary::from_transcript(&transcript);
                    locked(&self.summaries)
                        .insert(path.clone(), CachedSummary { stamp, summary: fresh.clone() });
                    fresh
                }
            };
            let id = path.file_stem().and_then(|s| s.to_str()).unwrap_or_default().to_owned();
            active_paths.insert(path);
            threads.push(self.build_thread(id, mtime, &summary, &sessions, &held, &requests, &queued));
        }
        locked(&self.summaries).retain(|path, _| active_paths.contains(path));
        Ok(threads)
    }

    fn watch(&self, id: String) -> mpsc::Receiver<Result<ThreadUpdate, AgentError>> {
        let (tx, rx) = mpsc::channel(32);
        self.arc().spawn_follow(id, tx);
        rx
    }

    async fn image(&self, id: &str, path: &str) -> Result<Vec<u8>, AgentError> {
        let not_found = || AgentError::ActionFailed("That image isn't in the thread".into());
        let (msg_uuid, index_str) = path.split_once('#').ok_or_else(not_found)?;
        let index: usize = index_str.parse().map_err(|_| not_found())?;
        let file = File::open(self.find_transcript(id).ok_or_else(|| AgentError::ThreadNotFound(id.to_owned()))?)
            .map_err(|error| AgentError::ActionFailed(error.to_string()))?;
        let needle = format!("\"uuid\":\"{msg_uuid}\"");
        let record: Value = BufReader::new(file)
            .lines()
            .map_while(Result::ok)
            .find(|line| line.contains(&needle))
            .and_then(|line| serde_json::from_str(&line).ok())
            .ok_or_else(not_found)?;
        let blocks = record.get("message").and_then(|m| m.arr("content")).ok_or_else(not_found)?;
        let pics = transcript::pictures(msg_uuid, blocks);
        let (_, image) = pics.get(index).ok_or_else(not_found)?;
        let encoded = image.get("source").and_then(|s| s.str("data")).ok_or_else(not_found)?;
        BASE64.decode(encoded).map_err(|_| not_found())
    }

    async fn start(&self, cwd: Option<String>) -> Result<AgentThread, AgentError> {
        let id = random_uuid();
        let folder = cwd
            .or_else(|| home_dir().map(|home| home.to_string_lossy().into_owned()))
            .ok_or_else(|| AgentError::ActionFailed("No working directory available".into()))?;
        self.launch(&id, &folder, None, vec!["--session-id".into(), id.clone()])
            .await?;
        Ok(AgentThread {
            provider: "claude".into(),
            id,
            title: String::new(),
            cwd: Some(folder),
            updated_at: now_secs(),
            app_path: None,
            read_only: false,
            settings: AgentSettings::default(),
            status: AgentStatus {
                state: ThreadState::Idle,
                current: None,
                text: None,
                requests: Vec::new(),
                usage: None,
                goal: None,
                elsewhere: false,
                queued: Vec::new(),
            },
            in_terminal: false,
            capabilities: claude_capabilities(),
            config_options: claude_config_options(),
        })
    }

    async fn send(&self, id: &str, text: &str, images: Vec<Vec<u8>>, settings: AgentSettings) -> Result<(), AgentError> {
        if !images.is_empty() {
            return Err(AgentError::ActionFailed("Claude can't take pictures from Pinnace yet".into()));
        }
        let others = self.others(id);
        if !others.iter().all(|e| e.desktop) {
            return Err(AgentError::ReadOnly);
        }
        let requested_mode = settings
            .options
            .iter()
            .find(|item| item.key == PERMISSION_MODE_KEY)
            .and_then(|item| normalize_permission_mode(&item.value));
        if !others.iter().all(LiveSession::releasable) || self.queue.has(id) {
            if self.queue.add(text.to_owned(), requested_mode.map(ToOwned::to_owned), id) {
                let plugin = self.arc();
                let session_id = id.to_owned();
                tokio::spawn(async move {
                    plugin.deliver(session_id).await;
                });
            }
            return Ok(());
        }
        self.hold(id, requested_mode).await?;
        self.ptys.write(id, &format!("\u{1b}[200~{text}\u{1b}[201~\r"))
    }

    async fn unqueue(&self, id: &str, prompt: &str) -> Result<(), AgentError> {
        self.queue.remove(&[prompt.to_owned()], id);
        Ok(())
    }

    async fn take_over(&self, id: &str) -> Result<(), AgentError> {
        let others = self.others(id);
        if !others.iter().all(|e| e.idle() || e.asks_on_desktop()) {
            return Err(AgentError::ReadOnly);
        }
        let targets: Vec<LiveSession> = others.into_iter().filter(|e| e.terminal || e.asks_on_desktop()).collect();
        self.end_sessions(&targets).await
    }

    async fn interrupt(&self, id: &str) -> Result<(), AgentError> {
        if self.ptys.contains(id) {
            self.ptys.write(id, "\u{1b}")?;
        }
        Ok(())
    }

    async fn answer(
        &self,
        id: &str,
        request: &str,
        decision: Decision,
        text: Option<String>,
        answers: Vec<Vec<String>>,
    ) -> Result<(), AgentError> {
        self.hooks.answer(id, request, decision, text.as_deref(), &answers).await
    }

    async fn did_finish_watching(&self, id: &str) {
        self.ptys.set_watched(id, false);
    }
}

#[derive(Clone)]
struct LiveSession {
    session: String,
    pid: u32,
    state: ThreadState,
    text: Option<String>,
    ready: bool,
    in_background: bool,
    desktop: bool,
    terminal: bool,
    started_at_secs: i64,
}

impl LiveSession {
    fn parse(entry: &Value) -> Option<Self> {
        let session = entry.string("sessionId")?;
        let pid = entry.u64("pid")? as u32;
        let started_at_secs = entry.i64("startedAt")? / 1000;
        let waiting = entry.str("waitingFor");
        let status = entry.str("status");
        let entrypoint = entry.str("entrypoint");
        Some(LiveSession {
            session,
            pid,
            state: if waiting.is_some() {
                ThreadState::Waiting
            } else if status == Some("busy") {
                ThreadState::Running
            } else {
                ThreadState::Done
            },
            text: waiting.map(ToOwned::to_owned),
            ready: status.is_some(),
            in_background: status == Some("shell"),
            desktop: entrypoint.is_some_and(|ep| ep.starts_with("claude-desktop")),
            terminal: entrypoint == Some("cli") && entry.str("kind") == Some("interactive"),
            started_at_secs,
        })
    }

    fn idle(&self) -> bool {
        self.ready && self.state == ThreadState::Done && !self.in_background
    }

    fn releasable(&self) -> bool {
        self.desktop && self.idle()
    }

    fn asks_on_desktop(&self) -> bool {
        self.desktop && self.state == ThreadState::Waiting
    }
}

fn resumption_args(id: &str, effort: Option<&str>) -> Vec<String> {
    let mut args = vec!["--resume".into(), id.to_owned()];
    if let Some(effort) = effort {
        args.extend(["--effort".into(), effort.to_owned()]);
    }
    args
}

fn modified_secs(path: &Path) -> i64 {
    path.metadata()
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs() as i64)
}

#[derive(Default)]
struct QueueEntry {
    prompts: Vec<QueuedPrompt>,
    mode: Option<String>,
    delivering: bool,
}

#[derive(Default)]
struct ClaudeQueue {
    queues: Mutex<HashMap<String, QueueEntry>>,
}

impl ClaudeQueue {
    fn prompts(&self) -> HashMap<String, Vec<QueuedPrompt>> {
        locked(&self.queues).iter().map(|(id, q)| (id.clone(), q.prompts.clone())).collect()
    }

    fn has(&self, id: &str) -> bool {
        locked(&self.queues).contains_key(id)
    }

    fn add(&self, text: String, mode: Option<String>, id: &str) -> bool {
        let mut queues = locked(&self.queues);
        let queue = queues.entry(id.to_owned()).or_default();
        let starts_delivery = !queue.delivering;
        for prompt in &mut queue.prompts {
            prompt.failure = None;
        }
        queue.prompts.push(QueuedPrompt { id: random_uuid(), text, failure: None });
        if mode.is_some() {
            queue.mode = mode;
        }
        queue.delivering = true;
        starts_delivery
    }

    fn waiting(&self, id: &str) -> Vec<QueuedPrompt> {
        let mut queues = locked(&self.queues);
        let prompts = queues.get(id).map(|q| q.prompts.clone()).unwrap_or_default();
        if prompts.is_empty() {
            queues.remove(id);
        }
        prompts
    }

    fn mode(&self, id: &str) -> Option<String> {
        locked(&self.queues).get(id).and_then(|q| q.mode.clone())
    }

    fn remove(&self, ids: &[String], session_id: &str) {
        let mut queues = locked(&self.queues);
        let Some(queue) = queues.get_mut(session_id) else { return };
        queue.prompts.retain(|p| !ids.contains(&p.id));
        if queue.prompts.is_empty() && !queue.delivering {
            queues.remove(session_id);
        }
    }

    fn fail(&self, session_id: &str, failure: Failure) {
        let mut queues = locked(&self.queues);
        let Some(queue) = queues.get_mut(session_id) else { return };
        queue.delivering = false;
        if queue.prompts.is_empty() {
            queues.remove(session_id);
            return;
        }
        for prompt in &mut queue.prompts {
            prompt.failure = Some(failure.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_prompts_go_out_in_order() {
        let queue = ClaudeQueue::default();
        assert!(queue.add("first".into(), Some("plan".into()), "a"));
        assert!(!queue.add("second".into(), Some("acceptEdits".into()), "a"));
        assert!(!queue.add("third".into(), None, "a"));
        assert_eq!(queue.mode("a").as_deref(), Some("acceptEdits"));
        let sent = queue.waiting("a");
        assert_eq!(sent.iter().map(|p| p.text.as_str()).collect::<Vec<_>>(), vec!["first", "second", "third"]);
        queue.add("during".into(), None, "a");
        let ids: Vec<_> = sent.into_iter().map(|p| p.id).collect();
        queue.remove(&ids, "a");
        assert_eq!(queue.waiting("a").iter().map(|p| p.text.as_str()).collect::<Vec<_>>(), vec!["during"]);
        let ids: Vec<_> = queue.waiting("a").into_iter().map(|p| p.id).collect();
        queue.remove(&ids, "a");
        assert!(queue.waiting("a").is_empty());
        assert!(queue.add("later".into(), None, "a"));
    }

    #[test]
    fn unqueued_prompt_is_not_sent() {
        let queue = ClaudeQueue::default();
        queue.add("first".into(), None, "a");
        queue.add("second".into(), None, "a");
        let first_id = queue.prompts()["a"][0].id.clone();
        queue.remove(&[first_id], "a");
        assert_eq!(queue.waiting("a").iter().map(|p| p.text.as_str()).collect::<Vec<_>>(), vec!["second"]);
    }

    #[test]
    fn failed_prompts_wait_for_the_next() {
        let queue = ClaudeQueue::default();
        queue.add("first".into(), None, "a");
        queue.fail("a", Failure::ReadOnly {});
        assert_eq!(
            queue.prompts()["a"].iter().map(|p| p.failure.clone()).collect::<Vec<_>>(),
            vec![Some(Failure::ReadOnly {})]
        );
        assert!(queue.add("second".into(), None, "a"));
        let list = &queue.prompts()["a"];
        assert_eq!(list.iter().map(|p| p.text.as_str()).collect::<Vec<_>>(), vec!["first", "second"]);
        assert!(list.iter().all(|p| p.failure.is_none()));
        queue.fail("a", Failure::ReadOnly {});
        let ids: Vec<_> = queue.prompts()["a"].iter().map(|p| p.id.clone()).collect();
        queue.remove(&ids, "a");
        assert!(queue.prompts().is_empty());
    }
}
