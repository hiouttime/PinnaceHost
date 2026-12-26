//! Cross-platform coding-agent hub and official-client adapters (`Host/Protocol/v1.md`, section 5.3).
//!
//! Pure protocol orchestration, JSON-RPC / WebSocket / stdio framing, transcript parsing, hook servers, and queues live
//! here so macOS, Windows, Linux, and Android hosts share one implementation. Narrow OS-specific integration (desktop
//! app UI handoff, PTY hosting, PID start-time checks, and idle-sleep assertions) is injected via [`AgentPlatform`] and
//! [`TerminalHost`], decoupled from individual agent implementations.

pub mod claude;
pub mod codex;
pub mod items;
pub mod jsonrpc;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use pinnace_protocol::codec::{
    AgentCapability, AgentConfigOption, AgentItem, AgentModel, AgentReviewTarget, AgentSettings, AgentThread, Blob,
    ControlResponse, Decision, Failure, ThreadAction, ThreadState,
};
use rand::RngCore;
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;

pub use items::clipped_output;

pub fn random_uuid() -> String {
    let mut bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut bytes);
    bytes[6] = (bytes[6] & 0x0F) | 0x40;
    bytes[8] = (bytes[8] & 0x3F) | 0x80;
    format!(
        "{}-{}-{}-{}-{}",
        hex::encode(&bytes[0..4]),
        hex::encode(&bytes[4..6]),
        hex::encode(&bytes[6..8]),
        hex::encode(&bytes[8..10]),
        hex::encode(&bytes[10..16]),
    )
}

pub fn first_line(text: &str) -> String {
    text.split(['\n', '\r']).next().unwrap_or_default().to_owned()
}

pub fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

fn thread_key(provider: &str, id: &str) -> String {
    format!("{provider}:{id}")
}

/// What changed in a watched thread: its state now, and the items that changed (all of them when `reset`).
#[derive(Debug, Clone, PartialEq)]
pub struct ThreadUpdate {
    pub thread: AgentThread,
    pub reset: bool,
    pub items: Vec<AgentItem>,
}

/// Provider metadata returned by [`AgentPlugin::models`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProviderModels {
    pub models: Vec<AgentModel>,
    pub capabilities: Vec<AgentCapability>,
    pub config_options: Vec<AgentConfigOption>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AgentError {
    #[error("No plugin for {0}")]
    PluginNotFound(String),
    #[error("No thread {0}")]
    ThreadNotFound(String),
    #[error("Not trusted for Accessibility")]
    AccessibilityRequired,
    #[error("{0} isn't installed")]
    AppNotInstalled(String),
    #[error("The thread is read-only")]
    ReadOnly,
    #[error("The request is no longer waiting")]
    RequestGone,
    #[error("{0}")]
    ActionFailed(String),
}

impl AgentError {
    pub fn to_failure(&self) -> Failure {
        match self {
            AgentError::PluginNotFound(provider) => Failure::UnknownProvider { provider: provider.clone() },
            AgentError::ThreadNotFound(_) => Failure::ThreadNotFound {},
            AgentError::AccessibilityRequired => Failure::Accessibility {},
            AgentError::AppNotInstalled(app) => Failure::AppNotInstalled { app: app.clone() },
            AgentError::ReadOnly => Failure::ReadOnly {},
            AgentError::RequestGone => Failure::RequestGone {},
            AgentError::ActionFailed(detail) => Failure::Other { detail: detail.clone() },
        }
    }
}

/// Provider-agnostic OS hooks supplied by the host application.
#[async_trait]
pub trait AgentPlatform: Send + Sync {
    fn home_dir(&self) -> Option<PathBuf> {
        std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
    }

    /// Filesystem path of an installed desktop app by platform identifier (e.g. macOS bundle ID), for app icons.
    fn app_path(&self, _app_id: &str) -> Option<String> {
        None
    }

    /// Whether the desktop app `app_id` is currently running.
    fn app_running(&self, _app_id: &str) -> bool {
        false
    }

    /// Asks a running desktop app for `provider` to release its writer lock on thread `id`.
    async fn release_desktop_thread(&self, _provider: &str, _id: &str, _title: &str) -> Result<(), AgentError> {
        Err(AgentError::ReadOnly)
    }

    /// Hands thread `id` back to `provider`'s desktop app.
    async fn restore_desktop_thread(&self, _provider: &str, _id: &str, _title: &str) -> Result<(), AgentError> {
        Err(AgentError::ActionFailed("Desktop handoff isn't supported on this host".into()))
    }

    /// Opens a deep link without bringing the target app to the front.
    async fn open_url(&self, _url: &str) -> Result<(), AgentError> {
        Err(AgentError::ActionFailed("Opening URLs isn't supported on this host".into()))
    }

    /// Whether process `pid` is alive and started at or before `started_at_secs` (guarding against PID reuse).
    fn process_matches(&self, _pid: u32, _started_at_secs: i64) -> bool {
        false
    }

    /// Signals process `pid` to exit (`interrupt` sends SIGINT rather than SIGTERM).
    fn signal_process(&self, _pid: u32, _interrupt: bool) -> Result<(), AgentError> {
        Err(AgentError::ReadOnly)
    }

    /// Updates idle-sleep prevention while any watched thread is actively running or waiting.
    fn set_keep_awake(&self, _awake: bool) {}
}

/// Default cross-platform [`AgentPlatform`] for hosts without desktop GUI automation.
#[derive(Debug, Default)]
pub struct DefaultAgentPlatform;

#[async_trait]
impl AgentPlatform for DefaultAgentPlatform {
    fn process_matches(&self, pid: u32, _started_at_secs: i64) -> bool {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            return std::path::Path::new(&format!("/proc/{pid}")).exists();
        }
        #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
        {
            return std::process::Command::new("kill")
                .args(["-0", &pid.to_string()])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
        }
        #[cfg(not(unix))]
        {
            let _ = pid;
            false
        }
    }

    fn signal_process(&self, pid: u32, interrupt: bool) -> Result<(), AgentError> {
        #[cfg(unix)]
        {
            let sig = if interrupt { "-INT" } else { "-TERM" };
            let ok = std::process::Command::new("kill")
                .args([sig, &pid.to_string()])
                .status()
                .map_err(|error| AgentError::ActionFailed(error.to_string()))?
                .success();
            return if ok {
                Ok(())
            } else {
                Err(AgentError::ActionFailed(format!("Couldn't signal process {pid}")))
            };
        }
        #[cfg(not(unix))]
        {
            let _ = (pid, interrupt);
            Err(AgentError::ReadOnly)
        }
    }
}

/// Narrow host-supplied interactive PTY host for CLI-driven agents such as Claude Code.
#[async_trait]
pub trait TerminalHost: Send + Sync {
    async fn pids(&self) -> HashMap<String, u32>;
    async fn launch_info(&self, id: &str) -> Option<(String, Option<String>)>;
    async fn spawn(&self, id: &str, folder: &str, mode: Option<String>, args: Vec<String>) -> Result<u32, AgentError>;
    async fn set_watched(&self, id: &str, watched: bool);
    async fn is_watched(&self, id: &str) -> bool;
    async fn write(&self, id: &str, text: &str) -> Result<(), AgentError>;
    async fn stop(&self, id: &str);
}

#[derive(Debug, Default)]
pub struct NullTerminalHost;

#[async_trait]
impl TerminalHost for NullTerminalHost {
    async fn pids(&self) -> HashMap<String, u32> {
        HashMap::new()
    }
    async fn launch_info(&self, _id: &str) -> Option<(String, Option<String>)> {
        None
    }
    async fn spawn(&self, _id: &str, _folder: &str, _mode: Option<String>, _args: Vec<String>) -> Result<u32, AgentError> {
        Err(AgentError::ReadOnly)
    }
    async fn set_watched(&self, _id: &str, _watched: bool) {}
    async fn is_watched(&self, _id: &str) -> bool {
        false
    }
    async fn write(&self, _id: &str, _text: &str) -> Result<(), AgentError> {
        Err(AgentError::ReadOnly)
    }
    async fn stop(&self, _id: &str) {}
}

/// An adapter for an official coding-agent client (`codex`, `claude`, etc.).
#[async_trait]
pub trait AgentPlugin: Send + Sync {
    fn provider(&self) -> &str;
    fn is_installed(&self) -> bool;
    fn capabilities(&self) -> Vec<AgentCapability> {
        Vec::new()
    }
    fn config_options(&self) -> Vec<AgentConfigOption> {
        Vec::new()
    }
    fn subscribe_list_changes(&self) -> Option<broadcast::Receiver<()>> {
        None
    }

    async fn threads(&self) -> Result<Vec<AgentThread>, AgentError>;
    async fn models(&self) -> Result<ProviderModels, AgentError> {
        Ok(ProviderModels {
            models: Vec::new(),
            capabilities: self.capabilities(),
            config_options: self.config_options(),
        })
    }

    fn watch(&self, id: String) -> mpsc::Receiver<Result<ThreadUpdate, AgentError>>;

    async fn image(&self, _id: &str, _path: &str) -> Result<Vec<u8>, AgentError> {
        Err(AgentError::ReadOnly)
    }
    async fn start(&self, _cwd: Option<String>) -> Result<AgentThread, AgentError> {
        Err(AgentError::ReadOnly)
    }
    async fn send(&self, _id: &str, _text: &str, _images: Vec<Vec<u8>>, _settings: AgentSettings) -> Result<(), AgentError> {
        Err(AgentError::ReadOnly)
    }
    async fn answer(
        &self,
        _id: &str,
        _request: &str,
        _decision: Decision,
        _text: Option<String>,
        _answers: Vec<Vec<String>>,
    ) -> Result<(), AgentError> {
        Err(AgentError::ReadOnly)
    }
    async fn unqueue(&self, _id: &str, _prompt: &str) -> Result<(), AgentError> {
        Err(AgentError::ReadOnly)
    }
    async fn take_over(&self, _id: &str) -> Result<(), AgentError> {
        Err(AgentError::ReadOnly)
    }
    async fn interrupt(&self, _id: &str) -> Result<(), AgentError> {
        Err(AgentError::ReadOnly)
    }
    async fn rename(&self, _id: &str, _title: &str) -> Result<(), AgentError> {
        Err(AgentError::ReadOnly)
    }
    async fn fork(&self, _id: &str) -> Result<AgentThread, AgentError> {
        Err(AgentError::ReadOnly)
    }
    async fn revert(&self, _id: &str, _before_item: &str) -> Result<(), AgentError> {
        Err(AgentError::ReadOnly)
    }
    async fn compact(&self, _id: &str) -> Result<(), AgentError> {
        Err(AgentError::ReadOnly)
    }
    async fn review(&self, _id: &str, _target: AgentReviewTarget) -> Result<AgentThread, AgentError> {
        Err(AgentError::ReadOnly)
    }
    async fn input(&self, _id: &str, _item: &str, _text: &str) -> Result<(), AgentError> {
        Err(AgentError::ReadOnly)
    }
    async fn did_finish_watching(&self, _id: &str) {}
}

/// Sends control responses and binary blobs back to one client session.
pub trait AgentReplySink: Send + Sync {
    fn control(&self, response: ControlResponse);
    fn blob(&self, blob: Blob);
}

/// Broadcasts unsolicited control responses (such as refreshed `Threads` lists) to all admitted sessions.
pub trait AgentEventSink: Send + Sync {
    fn send(&self, response: ControlResponse);
}

struct WatchEntry {
    provider: String,
    id: String,
    task: JoinHandle<()>,
}

struct HubState {
    watches: HashMap<String, HashMap<String, WatchEntry>>,
    live: HashMap<String, AgentThread>,
    broadcast_task: Option<JoinHandle<()>>,
    sender: Option<Arc<dyn AgentEventSink>>,
    keeping_awake: bool,
}

/// Multiplexes official coding-agent plugins and handles wire requests across connected client sessions.
pub struct AgentHub {
    plugins: HashMap<String, Arc<dyn AgentPlugin>>,
    ordered_providers: Vec<String>,
    platform: Arc<dyn AgentPlatform>,
    state: Mutex<HubState>,
}

impl AgentHub {
    pub fn new(platform: Arc<dyn AgentPlatform>, terminals: Option<Arc<dyn TerminalHost>>) -> Arc<Self> {
        let terminals = terminals.unwrap_or_else(|| Arc::new(NullTerminalHost));
        let codex = codex::CodexPlugin::new(Arc::clone(&platform));
        let claude = claude::ClaudePlugin::new(Arc::clone(&platform), terminals);
        Self::with_plugins(vec![codex, claude], platform)
    }

    pub fn with_plugins(plugins: Vec<Arc<dyn AgentPlugin>>, platform: Arc<dyn AgentPlatform>) -> Arc<Self> {
        let mut map = HashMap::new();
        let mut ordered_providers = Vec::new();
        for plugin in &plugins {
            let name = plugin.provider().to_owned();
            ordered_providers.push(name.clone());
            map.insert(name, Arc::clone(plugin));
        }
        let hub = Arc::new(AgentHub {
            plugins: map,
            ordered_providers,
            platform,
            state: Mutex::new(HubState {
                watches: HashMap::new(),
                live: HashMap::new(),
                broadcast_task: None,
                sender: None,
                keeping_awake: false,
            }),
        });
        for plugin in plugins {
            if let Some(mut rx) = plugin.subscribe_list_changes() {
                let weak = Arc::downgrade(&hub);
                tokio::spawn(async move {
                    while !matches!(rx.recv().await, Err(broadcast::error::RecvError::Closed)) {
                        let Some(hub) = weak.upgrade() else { break };
                        hub.schedule_broadcast();
                    }
                });
            }
        }
        hub
    }

    pub fn set_sender(&self, sender: Arc<dyn AgentEventSink>) {
        locked(&self.state).sender = Some(sender);
    }

    pub fn installed_providers(&self) -> Vec<String> {
        self.ordered_providers
            .iter()
            .filter(|name| self.plugins.get(*name).is_some_and(|p| p.is_installed()))
            .cloned()
            .collect()
    }

    pub fn plugin(&self, provider: &str) -> Result<Arc<dyn AgentPlugin>, AgentError> {
        self.plugins.get(provider).cloned().ok_or_else(|| AgentError::PluginNotFound(provider.to_owned()))
    }

    pub fn watching_sessions(&self) -> HashSet<String> {
        locked(&self.state)
            .watches
            .iter()
            .filter(|(_, entries)| !entries.is_empty())
            .map(|(session_id, _)| session_id.clone())
            .collect()
    }

    pub async fn threads(&self, provider: Option<&str>) -> (Vec<AgentThread>, HashMap<String, Failure>) {
        let targets: Vec<Arc<dyn AgentPlugin>> = match provider {
            Some(name) => self.plugins.get(name).cloned().into_iter().collect(),
            None => self.ordered_providers.iter().filter_map(|n| self.plugins.get(n).cloned()).collect(),
        };
        let mut listed = Vec::new();
        let mut failures = HashMap::new();
        for plugin in targets {
            if !plugin.is_installed() {
                continue;
            }
            match plugin.threads().await {
                Ok(mut threads) => listed.append(&mut threads),
                Err(error) => {
                    failures.insert(plugin.provider().to_owned(), error.to_failure());
                }
            }
        }
        let live = locked(&self.state).live.clone();
        let mut seen = HashSet::with_capacity(listed.len());
        let mut combined: Vec<AgentThread> = listed
            .into_iter()
            .map(|thread| {
                let key = thread_key(&thread.provider, &thread.id);
                seen.insert(key.clone());
                live.get(&key).cloned().unwrap_or(thread)
            })
            .collect();
        for (key, thread) in live {
            if !seen.contains(&key) {
                combined.push(thread);
            }
        }
        if let Some(filter) = provider {
            combined.retain(|thread| thread.provider == filter);
        }
        combined.sort_by(|lhs, rhs| rhs.updated_at.cmp(&lhs.updated_at));
        (combined, failures)
    }

    /// Lists threads for `provider` (or all installed providers), sends `Threads` and any `ThreadError`s to `reply`,
    /// and returns unique `app_path`s for hosts that attach app icons.
    pub async fn fetch_threads(&self, provider: Option<&str>, reply: &dyn AgentReplySink) -> Vec<String> {
        let (threads, failures) = self.threads(provider).await;
        let mut icons = Vec::new();
        let mut seen = HashSet::new();
        for path in threads.iter().filter_map(|t| t.app_path.as_ref()) {
            if seen.insert(path.clone()) {
                icons.push(path.clone());
            }
        }
        reply.control(ControlResponse::Threads { threads });
        for (failed_provider, failure) in failures {
            reply.control(ControlResponse::ThreadError { provider: failed_provider, id: None, failure });
        }
        icons
    }

    pub async fn start_thread(&self, provider: &str, cwd: Option<String>, reply: &dyn AgentReplySink) {
        let response = match self.plugin(provider) {
            Ok(plugin) => match plugin.start(cwd).await {
                Ok(thread) => ControlResponse::ThreadStarted { thread },
                Err(err) => ControlResponse::ThreadError { provider: provider.into(), id: None, failure: err.to_failure() },
            },
            Err(err) => ControlResponse::ThreadError { provider: provider.into(), id: None, failure: err.to_failure() },
        };
        reply.control(response);
    }

    pub async fn fetch_models(&self, provider: &str, reply: &dyn AgentReplySink) {
        let response = match self.plugin(provider) {
            Ok(plugin) => match plugin.models().await {
                Ok(res) => ControlResponse::Models {
                    provider: provider.into(),
                    models: res.models,
                    capabilities: res.capabilities,
                    config_options: res.config_options,
                },
                Err(err) => ControlResponse::ThreadError { provider: provider.into(), id: None, failure: err.to_failure() },
            },
            Err(err) => ControlResponse::ThreadError { provider: provider.into(), id: None, failure: err.to_failure() },
        };
        reply.control(response);
    }

    /// Registers a live subscription synchronously so subsequent actions on the same session never race ahead of it.
    pub fn watch(self: &Arc<Self>, session_id: String, provider: String, id: String, reply: Arc<dyn AgentReplySink>) {
        let Ok(plugin) = self.plugin(&provider) else {
            reply.control(ControlResponse::ThreadError {
                provider: provider.clone(),
                id: Some(id),
                failure: Failure::UnknownProvider { provider },
            });
            return;
        };
        let key = thread_key(&provider, &id);
        let mut rx = plugin.watch(id.clone());
        let weak = Arc::downgrade(self);
        let (task_provider, task_id, task_key) = (provider.clone(), id.clone(), key.clone());
        let task = tokio::spawn(async move {
            while let Some(item) = rx.recv().await {
                match item {
                    Ok(update) => {
                        let thread = update.thread.clone();
                        reply.control(ControlResponse::ThreadUpdate {
                            thread: update.thread,
                            reset: update.reset,
                            items: update.items,
                        });
                        let Some(hub) = weak.upgrade() else { break };
                        hub.note_thread(thread, &task_key);
                    }
                    Err(error) => {
                        reply.control(ControlResponse::ThreadError {
                            provider: task_provider.clone(),
                            id: Some(task_id.clone()),
                            failure: error.to_failure(),
                        });
                    }
                }
            }
        });
        let mut state = locked(&self.state);
        if let Some(prev) = state.watches.entry(session_id).or_default().insert(key, WatchEntry { provider, id, task }) {
            prev.task.abort();
        }
    }

    pub async fn unwatch(&self, session_id: &str, provider: &str, id: &str) {
        let key = thread_key(provider, id);
        let removed = locked(&self.state).watches.get_mut(session_id).and_then(|map| map.remove(&key));
        if let Some(entry) = removed {
            entry.task.abort();
        }
        self.finish_if_unwatched(&key, provider, id).await;
    }

    /// Executes any [`ThreadAction`], routing replies, blobs, and errors through `reply`.
    pub async fn thread_action(
        self: &Arc<Self>,
        session_id: &str,
        provider: &str,
        id: &str,
        action: ThreadAction,
        reply: Arc<dyn AgentReplySink>,
    ) {
        match action {
            ThreadAction::Watch {} => {
                self.watch(session_id.to_owned(), provider.to_owned(), id.to_owned(), reply);
                return;
            }
            ThreadAction::Unwatch {} => {
                self.unwatch(session_id, provider, id).await;
                return;
            }
            _ => {}
        }
        let plugin = match self.plugin(provider) {
            Ok(plugin) => plugin,
            Err(err) => {
                reply.control(ControlResponse::ThreadError {
                    provider: provider.into(),
                    id: Some(id.into()),
                    failure: err.to_failure(),
                });
                return;
            }
        };
        let result = match action {
            ThreadAction::Watch {} | ThreadAction::Unwatch {} => Ok(()),
            ThreadAction::Prompt { text, images, settings } => plugin.send(id, &text, images, settings).await,
            ThreadAction::Answer { request, decision, text, answers } => {
                plugin.answer(id, &request, decision, text, answers).await
            }
            ThreadAction::Interrupt {} => plugin.interrupt(id).await,
            ThreadAction::Rename { title } => plugin.rename(id, &title).await,
            ThreadAction::Fork {} => plugin.fork(id).await.map(|thread| {
                reply.control(ControlResponse::ThreadStarted { thread });
            }),
            ThreadAction::Revert { before_item } => plugin.revert(id, &before_item).await,
            ThreadAction::Compact {} => plugin.compact(id).await,
            ThreadAction::Review { target } => plugin.review(id, target).await.map(|thread| {
                reply.control(ControlResponse::ThreadStarted { thread });
            }),
            ThreadAction::FetchImage { path } => plugin.image(id, &path).await.map(|data| {
                reply.blob(Blob::AgentImage { path, data });
            }),
            ThreadAction::TerminalInput { item, text } => plugin.input(id, &item, &text).await,
            ThreadAction::Unqueue { prompt } => plugin.unqueue(id, &prompt).await,
            ThreadAction::TakeOver {} => plugin.take_over(id).await,
        };
        if let Err(err) = result {
            reply.control(ControlResponse::ThreadError {
                provider: provider.into(),
                id: Some(id.into()),
                failure: err.to_failure(),
            });
        }
    }

    pub async fn end_session(&self, session_id: &str) {
        let removed: Vec<(String, WatchEntry)> = locked(&self.state)
            .watches
            .remove(session_id)
            .map(|map| map.into_iter().collect())
            .unwrap_or_default();
        for (key, entry) in removed {
            entry.task.abort();
            self.finish_if_unwatched(&key, &entry.provider, &entry.id).await;
        }
    }

    fn note_thread(self: &Arc<Self>, thread: AgentThread, key: &str) {
        let (changed, keep_awake_change) = {
            let mut state = locked(&self.state);
            let changed = !lists_alike(state.live.get(key), &thread);
            state.live.insert(key.to_owned(), thread);
            let awake_change = self.compute_keep_awake(&mut state);
            (changed, awake_change)
        };
        if let Some(awake) = keep_awake_change {
            self.platform.set_keep_awake(awake);
        }
        if changed {
            self.schedule_broadcast();
        }
    }

    fn schedule_broadcast(self: &Arc<Self>) {
        let mut state = locked(&self.state);
        if state.broadcast_task.is_some() {
            return;
        }
        let weak = Arc::downgrade(self);
        state.broadcast_task = Some(tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            let Some(hub) = weak.upgrade() else { return };
            let sender = {
                let mut state = locked(&hub.state);
                state.broadcast_task = None;
                state.sender.clone()
            };
            if let Some(sender) = sender {
                let (threads, _) = hub.threads(None).await;
                sender.send(ControlResponse::Threads { threads });
            }
        }));
    }

    async fn finish_if_unwatched(&self, key: &str, provider: &str, id: &str) {
        let keep_awake_change = {
            let mut state = locked(&self.state);
            if state.watches.values().any(|map| map.contains_key(key)) {
                return;
            }
            state.live.remove(key);
            self.compute_keep_awake(&mut state)
        };
        if let Some(awake) = keep_awake_change {
            self.platform.set_keep_awake(awake);
        }
        if let Some(plugin) = self.plugins.get(provider) {
            plugin.did_finish_watching(id).await;
        }
    }

    fn compute_keep_awake(&self, state: &mut HubState) -> Option<bool> {
        let needs_awake = state
            .live
            .values()
            .any(|t| matches!(t.status.state, ThreadState::Running | ThreadState::Waiting));
        (needs_awake != state.keeping_awake).then(|| {
            state.keeping_awake = needs_awake;
            needs_awake
        })
    }
}

fn lists_alike(previous: Option<&AgentThread>, thread: &AgentThread) -> bool {
    let Some(previous) = previous else { return false };
    previous.title == thread.title
        && previous.status.state == thread.status.state
        && previous.status.text == thread.status.text
        && previous.status.requests.len() == thread.status.requests.len()
        && previous
            .status
            .requests
            .iter()
            .zip(&thread.status.requests)
            .all(|(lhs, rhs)| lhs.id == rhs.id)
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
