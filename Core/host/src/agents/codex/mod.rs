//! Codex adapter talking to the official Codex app-server (Unix WebSocket daemon or stdio JSON-RPC).

pub mod requests;
pub mod watch;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use pinnace_protocol::codec::{
    AgentCapability, AgentConfigOption, AgentModel, AgentOptionChoice, AgentOptionRole, AgentReviewTarget,
    AgentSettingValue, AgentSettings, AgentStatus, AgentThread, Decision, ReviewKind, ThreadState,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use tokio::process::Command;
use tokio::sync::{Mutex, broadcast, mpsc};

use crate::agents::items::ValueExt;
use crate::agents::jsonrpc::{Incoming, JsonRpcPeer, discover_cli};
use crate::agents::{
    AgentError, AgentPlatform, AgentPlugin, ProviderModels, ThreadUpdate, first_line, home_dir, now_ms, random_uuid,
};
use watch::{CodexStatus, ThreadWatch, Turn};

const HISTORY_TURNS: i64 = 40;
const LIST_PAGES: usize = 2;
pub const CODEX_BUNDLE_ID: &str = "com.openai.codex";
pub const APPROVAL_KEY: &str = "approval";
pub const TIER_KEY: &str = "tier";

const LIST_EVENTS: &[&str] = &[
    "thread/started",
    "thread/archived",
    "thread/unarchived",
    "thread/deleted",
    "thread/closed",
    "thread/name/updated",
];

struct CodexState {
    watches: HashMap<String, ThreadWatch>,
    written: HashSet<String>,
    taken: HashSet<String>,
}

pub struct CodexPlugin {
    me: Weak<Self>,
    platform: Arc<dyn AgentPlatform>,
    socket: Option<PathBuf>,
    rpc: Arc<JsonRpcPeer>,
    state: Mutex<CodexState>,
    next_watcher: AtomicU64,
    list_tx: broadcast::Sender<()>,
}

impl CodexPlugin {
    pub fn new(platform: Arc<dyn AgentPlatform>) -> Arc<Self> {
        let socket = home_dir().map(|home| home.join(".codex/app-server-control/app-server-control.sock"));
        let (rpc, mut incoming_rx) = JsonRpcPeer::new("Codex app-server");
        let (list_tx, _) = broadcast::channel(16);
        let plugin = Arc::new_cyclic(|me| CodexPlugin {
            me: me.clone(),
            platform,
            socket,
            rpc,
            state: Mutex::new(CodexState {
                watches: HashMap::new(),
                written: HashSet::new(),
                taken: HashSet::new(),
            }),
            next_watcher: AtomicU64::new(1),
            list_tx,
        });
        let weak = Arc::downgrade(&plugin);
        tokio::spawn(async move {
            while let Some(incoming) = incoming_rx.recv().await {
                let Some(plugin) = weak.upgrade() else { break };
                plugin.handle_incoming(incoming).await;
            }
        });
        plugin
    }

    fn arc(&self) -> Arc<Self> {
        self.me.upgrade().expect("CodexPlugin alive")
    }

    fn cli_path(&self) -> Option<PathBuf> {
        let mut candidates = Vec::new();
        if let Some(home) = home_dir() {
            let bin = if cfg!(windows) { "codex.exe" } else { "codex" };
            candidates.push(home.join(".codex/packages/standalone/current/bin").join(bin));
            candidates.push(home.join(".local/bin").join(bin));
        }
        #[cfg(target_os = "macos")]
        candidates.push(PathBuf::from(
            "/Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex",
        ));
        discover_cli("codex", candidates)
    }

    async fn open_transport(&self) -> Result<mpsc::UnboundedSender<String>, AgentError> {
        let tx = 'connect: {
            #[cfg(unix)]
            if let Some(socket) = self.socket.as_deref() {
                if let Ok(tx) = self.rpc.connect_unix_websocket(socket, "/rpc").await {
                    break 'connect tx;
                }
                if let Some(cli) = self.cli_path() {
                    let _ = Command::new(&cli)
                        .args(["app-server", "daemon", "start"])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status()
                        .await;
                    if let Ok(tx) = self.rpc.connect_unix_websocket(socket, "/rpc").await {
                        break 'connect tx;
                    }
                }
            }
            let cli = self.cli_path().ok_or_else(|| AgentError::AppNotInstalled("Codex".into()))?;
            self.rpc.connect_stdio(&cli, &["app-server"]).await?
        };
        let _ = self
            .rpc
            .send_request(
                &tx,
                "initialize",
                json!({
                    "clientInfo": { "name": "pinnace", "version": "1" },
                    "capabilities": { "experimentalApi": true },
                }),
            )
            .await?;
        tx.send(json!({ "method": "initialized" }).to_string())
            .map_err(|_| AgentError::ActionFailed("Codex app-server closed the connection".into()))?;
        Ok(tx)
    }

    async fn call(&self, method: &str, params: Value) -> Result<Value, AgentError> {
        self.rpc.call_with(method, params, || self.open_transport()).await
    }

    async fn call_as<R: DeserializeOwned>(&self, method: &str, params: Value) -> Result<R, AgentError> {
        self.rpc.call_as_with(method, params, || self.open_transport()).await
    }

    fn make_thread(&self, thread: CodexThread, settings: AgentSettings) -> AgentThread {
        let title = first_line(&thread.title());
        AgentThread {
            provider: "codex".into(),
            id: thread.id,
            title,
            cwd: Some(thread.cwd),
            updated_at: thread.updated_at,
            app_path: self.platform.app_path(CODEX_BUNDLE_ID),
            read_only: false,
            settings,
            status: AgentStatus {
                state: thread.status.thread_state(),
                current: None,
                text: None,
                requests: Vec::new(),
                usage: None,
                goal: None,
                elsewhere: false,
                queued: Vec::new(),
            },
            in_terminal: false,
            capabilities: codex_capabilities(),
            config_options: codex_config_options(),
        }
    }

    async fn all_threads(&self) -> Result<Vec<CodexThread>, AgentError> {
        let mut latest: HashMap<String, CodexThread> = HashMap::new();
        let mut cursor: Option<String> = None;
        for _ in 0..LIST_PAGES {
            let page: Page<CodexThread> = self
                .call_as("thread/list", json!({ "limit": 60, "sortKey": "updated_at", "cursor": cursor }))
                .await?;
            for thread in page.data {
                if latest.get(&thread.id).is_none_or(|prev| prev.updated_at <= thread.updated_at) {
                    latest.insert(thread.id.clone(), thread);
                }
            }
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        let mut out: Vec<CodexThread> = latest.into_values().collect();
        out.sort_unstable_by(|a, b| b.updated_at.cmp(&a.updated_at));
        Ok(out)
    }

    async fn turns(&self, id: &str) -> Result<Vec<Turn>, AgentError> {
        let page: Page<Turn> = self
            .call_as(
                "thread/turns/list",
                json!({ "threadId": id, "itemsView": "full", "limit": HISTORY_TURNS, "sortDirection": "desc" }),
            )
            .await?;
        Ok(page.data)
    }

    async fn resume(&self, id: &str) -> Result<ThreadSession, AgentError> {
        self.call_as(
            "thread/resume",
            json!({ "threadId": id, "excludeTurns": true, "config": { "thread_unload_delay_secs": 0 } }),
        )
        .await
    }

    async fn load(&self, id: String) {
        let (session, rollout_path) = match self.resume(&id).await {
            Ok(resumed) => (resumed, None),
            Err(_) => match self.call_as::<ThreadSession>("thread/read", json!({ "threadId": id })).await {
                Ok(read) => {
                    let rollout = read.thread.path.clone();
                    (read, rollout)
                }
                Err(error) => {
                    self.fail(&id, error).await;
                    return;
                }
            },
        };
        let history = match self.turns(&id).await {
            Ok(turns) => turns,
            Err(error) => {
                self.fail(&id, error).await;
                return;
            }
        };
        let daemon = session.thread.status.to_codex_status();
        let settings = session.settings();
        let thread = self.make_thread(session.thread, settings);
        let follower_task = rollout_path.as_deref().map(|path| self.spawn_rollout_follower(id.clone(), path));

        let (snapshot, senders) = {
            let mut state = self.state.lock().await;
            let Some(watch) = state.watches.get_mut(&id) else {
                if let Some(task) = follower_task {
                    task.abort();
                }
                return;
            };
            watch.thread = thread;
            watch.daemon = daemon;
            watch.rollout_path = rollout_path;
            watch.follower_task = follower_task;
            watch.load(history);
            watch.senders.retain(|_, tx| !tx.is_closed());
            (watch.snapshot(), watch.senders.values().cloned().collect::<Vec<_>>())
        };
        deliver_update(snapshot, senders).await;
    }

    fn spawn_rollout_follower(&self, id: String, path: &str) -> tokio::task::JoinHandle<()> {
        let plugin = self.arc();
        let path = PathBuf::from(path);
        tokio::spawn(async move {
            let mut last = file_stamp(&path);
            loop {
                tokio::time::sleep(Duration::from_millis(250)).await;
                let current = file_stamp(&path);
                if current != last {
                    last = current;
                    plugin.schedule_refresh(id.clone()).await;
                }
            }
        })
    }

    async fn schedule_refresh(&self, id: String) {
        let mut state = self.state.lock().await;
        let Some(watch) = state.watches.get_mut(&id) else { return };
        if watch.refreshing_task.is_some() {
            return;
        }
        let plugin = self.arc();
        watch.refreshing_task = Some(tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            plugin.refresh(&id).await;
        }));
    }

    async fn refresh(&self, id: &str) {
        let is_loaded = {
            let mut state = self.state.lock().await;
            let Some(watch) = state.watches.get_mut(id) else { return };
            watch.refreshing_task = None;
            watch.is_loaded
        };
        if !is_loaded {
            return;
        }
        let Ok(history) = self.turns(id).await else { return };
        if let Some(watch) = self.state.lock().await.watches.get_mut(id) {
            watch.absorb(history);
        }
        self.schedule_flush(id.to_owned()).await;
    }

    async fn schedule_flush(&self, id: String) {
        let mut state = self.state.lock().await;
        let Some(watch) = state.watches.get_mut(&id) else { return };
        if !watch.is_loaded || watch.flushing_task.is_some() {
            return;
        }
        let plugin = self.arc();
        watch.flushing_task = Some(tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            plugin.flush(&id).await;
        }));
    }

    async fn flush(&self, id: &str) {
        let (update, senders) = {
            let mut state = self.state.lock().await;
            let Some(watch) = state.watches.get_mut(id) else { return };
            watch.flushing_task = None;
            watch.senders.retain(|_, tx| !tx.is_closed());
            let Some(update) = watch.take_update() else { return };
            (update, watch.senders.values().cloned().collect::<Vec<_>>())
        };
        deliver_update(update, senders).await;
    }

    async fn reload(&self, id: String) {
        if let Some(watch) = self.state.lock().await.watches.get_mut(&id) {
            watch.stop();
            watch.reset();
        } else {
            return;
        }
        let plugin = self.arc();
        tokio::spawn(async move {
            plugin.load(id).await;
        });
    }

    async fn fail(&self, id: &str, error: AgentError) {
        let senders = {
            let mut state = self.state.lock().await;
            let Some(mut watch) = state.watches.remove(id) else { return };
            watch.stop();
            watch.reset();
            watch.senders.into_values().collect::<Vec<_>>()
        };
        for tx in senders {
            let _ = tx.send(Err(error.clone())).await;
        }
    }

    async fn handle_incoming(&self, incoming: Incoming) {
        match incoming {
            Incoming::Dropped => {
                let ids: Vec<String> = self.state.lock().await.watches.keys().cloned().collect();
                for id in ids {
                    self.reload(id).await;
                }
            }
            Incoming::Notification { method, params } => {
                if LIST_EVENTS.contains(&method.as_str()) {
                    let _ = self.list_tx.send(());
                }
                let Some(thread_id) = params.str("threadId") else { return };
                if method == "thread/reverted" {
                    self.reload(thread_id.to_owned()).await;
                    return;
                }
                let applied = {
                    let mut state = self.state.lock().await;
                    state.watches.get_mut(thread_id).map(|w| w.apply(&method, &params)).is_some()
                };
                if applied {
                    self.schedule_flush(thread_id.to_owned()).await;
                }
            }
            Incoming::Request { id, method, params } => match method.as_str() {
                "item/tool/call" => {
                    let _ = self
                        .rpc
                        .respond(
                            &id,
                            json!({ "success": false, "contentItems": [{ "type": "inputText", "text": "Pinnace has no such tool." }] }),
                        )
                        .await;
                }
                "account/chatgptAuthTokens/refresh" | "attestation/generate" => {
                    let _ = self.rpc.reject(&id, -32603, "Pinnace can't provide this").await;
                }
                _ => self.hold(id, &method, &params).await,
            },
        }
    }

    async fn hold(&self, daemon_id: Value, method: &str, params: &Value) {
        let mut state = self.state.lock().await;
        let held = requests::held_request(daemon_id.clone(), method, params, random_uuid(), |tid, iid| {
            state.watches.get(tid).map(|w| w.files_of(iid)).unwrap_or_default()
        });
        let Some(held) = held else {
            drop(state);
            let _ = self.rpc.reject(&daemon_id, -32603, "Pinnace can't answer this request").await;
            return;
        };
        let thread_id = held.thread_id.clone();
        let request_id = held.request.id.clone();
        let deadline = held.request.deadline;
        let Some(watch) = state.watches.get_mut(&thread_id) else {
            drop(state);
            let _ = self.rpc.reject(&daemon_id, -32603, "Pinnace can't answer this request").await;
            return;
        };
        watch.hold(held);
        if let Some(deadline_ms) = deadline {
            let wait_ms = (deadline_ms - now_ms()).max(0) as u64;
            let plugin = self.arc();
            let (tid, rid) = (thread_id.clone(), request_id.clone());
            watch.expiries.insert(
                request_id,
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                    if let Some(w) = plugin.state.lock().await.watches.get_mut(&tid) {
                        w.drop_request(&rid);
                    }
                    plugin.schedule_flush(tid).await;
                }),
            );
        }
        drop(state);
        self.schedule_flush(thread_id).await;
    }

    async fn claim(&self, id: &str) -> Result<(), AgentError> {
        if self
            .state
            .lock()
            .await
            .watches
            .get(id)
            .is_some_and(|w| w.is_loaded && w.rollout_path.is_none())
        {
            return Ok(());
        }
        if self.resume(id).await.is_err() {
            if self.platform.app_running(CODEX_BUNDLE_ID) {
                self.take_from_desktop(id).await?;
            } else {
                self.resume(id).await?;
            }
        }
        if let Some(watch) = self.state.lock().await.watches.get_mut(id) {
            if let Some(task) = watch.follower_task.take() {
                task.abort();
            }
            watch.rollout_path = None;
        }
        Ok(())
    }

    async fn take_from_desktop(&self, id: &str) -> Result<(), AgentError> {
        if self.state.lock().await.watches.get(id).is_some_and(|w| w.turn_id.is_some()) {
            return Err(AgentError::ActionFailed("The ChatGPT app is still working in this thread".into()));
        }
        let title = self
            .call_as::<ThreadSession>("thread/read", json!({ "threadId": id }))
            .await?
            .thread
            .title();
        self.platform.release_desktop_thread("codex", id, &title).await?;
        self.state.lock().await.taken.insert(id.to_owned());
        for _ in 0..25 {
            tokio::time::sleep(Duration::from_millis(200)).await;
            let _ = self.call("thread/unarchive", json!({ "threadId": id })).await;
            if self.resume(id).await.is_ok() {
                return Ok(());
            }
        }
        Err(AgentError::ActionFailed("The ChatGPT app didn't let go of the thread".into()))
    }

    async fn steer(&self, id: &str, turn_id: &str, input: Value) -> Result<(), AgentError> {
        let _ = self
            .call("turn/steer", json!({ "threadId": id, "expectedTurnId": turn_id, "input": input }))
            .await?;
        Ok(())
    }

    async fn hand_back(&self, id: &str, was_taken: bool) {
        tokio::time::sleep(Duration::from_secs(1)).await;
        if self.state.lock().await.watches.contains_key(id) {
            return;
        }
        if was_taken {
            let Ok(session) = self.call_as::<ThreadSession>("thread/read", json!({ "threadId": id })).await else {
                return;
            };
            let title = session.thread.title();
            let _ = self.call("thread/archive", json!({ "threadId": id })).await;
            let _ = self.platform.restore_desktop_thread("codex", id, &title).await;
        } else {
            let _ = self.platform.open_url(&format!("codex://threads/{id}")).await;
        }
    }
}

/// Sends `update` to all open watcher channels, avoiding any clone in the common single-watcher case.
async fn deliver_update(update: ThreadUpdate, mut senders: Vec<mpsc::Sender<Result<ThreadUpdate, AgentError>>>) {
    if let Some(last) = senders.pop() {
        for tx in senders {
            let _ = tx.send(Ok(update.clone())).await;
        }
        let _ = last.send(Ok(update)).await;
    }
}

fn codex_capabilities() -> Vec<AgentCapability> {
    vec![
        AgentCapability::Rename,
        AgentCapability::Fork,
        AgentCapability::Compact,
        AgentCapability::Review,
        AgentCapability::Revert,
        AgentCapability::Images,
    ]
}

fn codex_config_options() -> Vec<AgentConfigOption> {
    vec![AgentConfigOption {
        id: APPROVAL_KEY.into(),
        role: AgentOptionRole::Approval,
        label: None,
        choices: vec![
            AgentOptionChoice { id: "untrusted".into(), name: "Untrusted".into(), detail: None },
            AgentOptionChoice { id: "on-request".into(), name: "On request".into(), detail: None },
            AgentOptionChoice { id: "never".into(), name: "Never".into(), detail: None },
        ],
        default_value: Some("on-request".into()),
    }]
}

#[async_trait]
impl AgentPlugin for CodexPlugin {
    fn provider(&self) -> &str {
        "codex"
    }

    fn is_installed(&self) -> bool {
        self.cli_path().is_some()
    }

    fn capabilities(&self) -> Vec<AgentCapability> {
        codex_capabilities()
    }

    fn config_options(&self) -> Vec<AgentConfigOption> {
        codex_config_options()
    }

    fn subscribe_list_changes(&self) -> Option<broadcast::Receiver<()>> {
        Some(self.list_tx.subscribe())
    }

    async fn threads(&self) -> Result<Vec<AgentThread>, AgentError> {
        let raw = self.all_threads().await?;
        Ok(raw
            .into_iter()
            .map(|thread| {
                let settings = AgentSettings {
                    model: thread.model.clone(),
                    effort: thread.reasoning_effort.clone(),
                    options: Vec::new(),
                };
                self.make_thread(thread, settings)
            })
            .collect())
    }

    async fn models(&self) -> Result<ProviderModels, AgentError> {
        let page: Page<CodexModel> = self.call_as("model/list", json!({ "limit": 100 })).await?;
        let models = page
            .data
            .into_iter()
            .filter(|m| !m.hidden)
            .map(|model| {
                let options = model
                    .service_tiers
                    .filter(|tiers| !tiers.is_empty())
                    .into_iter()
                    .map(|tiers| AgentConfigOption {
                        id: TIER_KEY.into(),
                        role: AgentOptionRole::Speed,
                        label: None,
                        choices: tiers
                            .into_iter()
                            .map(|t| AgentOptionChoice {
                                id: t.id,
                                name: t.name,
                                detail: (!t.description.is_empty()).then_some(t.description),
                            })
                            .collect(),
                        default_value: model.default_service_tier.clone(),
                    })
                    .collect();
                AgentModel {
                    id: model.model,
                    name: model.display_name,
                    detail: (!model.description.is_empty()).then_some(model.description),
                    is_default: model.is_default,
                    efforts: model.supported_reasoning_efforts.into_iter().map(|e| e.reasoning_effort).collect(),
                    default_effort: Some(model.default_reasoning_effort),
                    options,
                }
            })
            .collect();
        Ok(ProviderModels { models, capabilities: codex_capabilities(), config_options: codex_config_options() })
    }

    fn watch(&self, id: String) -> mpsc::Receiver<Result<ThreadUpdate, AgentError>> {
        let (tx, rx) = mpsc::channel(32);
        let token = self.next_watcher.fetch_add(1, Ordering::Relaxed);
        let plugin = self.arc();
        tokio::spawn(async move {
            let need_load = {
                let mut state = plugin.state.lock().await;
                if let Some(watch) = state.watches.get_mut(&id) {
                    let snap = watch.is_loaded.then(|| watch.snapshot());
                    watch.senders.insert(token, tx.clone());
                    drop(state);
                    if let Some(snap) = snap {
                        let _ = tx.send(Ok(snap)).await;
                    }
                    false
                } else {
                    let placeholder = AgentThread {
                        provider: "codex".into(),
                        id: id.clone(),
                        title: String::new(),
                        cwd: None,
                        updated_at: 0,
                        app_path: plugin.platform.app_path(CODEX_BUNDLE_ID),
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
                        capabilities: codex_capabilities(),
                        config_options: codex_config_options(),
                    };
                    let mut watch = ThreadWatch::new(placeholder);
                    watch.senders.insert(token, tx);
                    state.watches.insert(id.clone(), watch);
                    true
                }
            };
            if need_load {
                plugin.load(id).await;
            }
        });
        rx
    }

    async fn image(&self, id: &str, path: &str) -> Result<Vec<u8>, AgentError> {
        let allowed = self.state.lock().await.watches.get(id).is_some_and(|w| w.has_image(path));
        if !allowed {
            return Err(AgentError::ActionFailed("That image isn't in the thread".into()));
        }
        std::fs::read(path).map_err(|error| AgentError::ActionFailed(error.to_string()))
    }

    async fn start(&self, cwd: Option<String>) -> Result<AgentThread, AgentError> {
        let session: ThreadSession = self
            .call_as("thread/start", json!({ "cwd": cwd, "config": { "thread_unload_delay_secs": 0 } }))
            .await?;
        let settings = session.settings();
        Ok(self.make_thread(session.thread, settings))
    }

    async fn send(&self, id: &str, text: &str, images: Vec<Vec<u8>>, settings: AgentSettings) -> Result<(), AgentError> {
        self.claim(id).await?;
        let turn_id = {
            let mut state = self.state.lock().await;
            state.written.insert(id.to_owned());
            state.watches.get(id).and_then(|w| w.turn_id.clone())
        };
        let input = encode_input(text, &images);
        if let Some(turn_id) = turn_id {
            return self.steer(id, &turn_id, input).await;
        }
        let mut params = Map::new();
        if let Some(model) = settings.model {
            params.insert("model".into(), Value::String(model));
        }
        if let Some(effort) = settings.effort {
            params.insert("effort".into(), Value::String(effort));
        }
        for opt in settings.options {
            match opt.key.as_str() {
                TIER_KEY => {
                    params.insert("serviceTier".into(), Value::String(opt.value));
                }
                APPROVAL_KEY => {
                    params.insert("approvalPolicy".into(), Value::String(opt.value));
                }
                _ => {}
            }
        }
        params.insert("threadId".into(), Value::String(id.to_owned()));
        params.insert("input".into(), input);
        let _ = self.call("turn/start", Value::Object(params)).await?;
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
        let (daemon_id, ask, turn_id) = {
            let state = self.state.lock().await;
            let watch = state.watches.get(id).ok_or(AgentError::RequestGone)?;
            let held = watch.requests.iter().find(|e| e.request.id == request).ok_or(AgentError::RequestGone)?;
            (held.daemon_id.clone(), held.ask.clone(), watch.turn_id.clone())
        };
        let result = requests::response(&ask, decision, &answers)?;
        self.rpc.respond(&daemon_id, result).await?;
        if let Some(watch) = self.state.lock().await.watches.get_mut(id) {
            watch.drop_request(request);
        }
        self.schedule_flush(id.to_owned()).await;
        if let Some(text) = text.filter(|t| !t.is_empty()) {
            let turn_id = turn_id.ok_or_else(|| {
                AgentError::ActionFailed("The turn ended before the reply could reach it".into())
            })?;
            self.steer(id, &turn_id, encode_input(&text, &[])).await?;
        }
        Ok(())
    }

    async fn interrupt(&self, id: &str) -> Result<(), AgentError> {
        let turn_id = self.state.lock().await.watches.get(id).and_then(|w| w.turn_id.clone());
        if let Some(turn_id) = turn_id {
            let _ = self.call("turn/interrupt", json!({ "threadId": id, "turnId": turn_id })).await?;
        }
        Ok(())
    }

    async fn rename(&self, id: &str, title: &str) -> Result<(), AgentError> {
        let _ = self.call("thread/name/set", json!({ "threadId": id, "name": title })).await?;
        Ok(())
    }

    async fn fork(&self, id: &str) -> Result<AgentThread, AgentError> {
        let session: ThreadSession = self.call_as("thread/fork", json!({ "threadId": id })).await?;
        let settings = session.settings();
        Ok(self.make_thread(session.thread, settings))
    }

    async fn revert(&self, id: &str, before_item: &str) -> Result<(), AgentError> {
        let turn_id = self
            .state
            .lock()
            .await
            .watches
            .get(id)
            .and_then(|w| w.turn_of.get(before_item).cloned())
            .ok_or_else(|| AgentError::ActionFailed("That item isn't in the thread".into()))?;
        let _ = self.call("thread/revert", json!({ "threadId": id, "beforeTurnId": turn_id })).await?;
        Ok(())
    }

    async fn compact(&self, id: &str) -> Result<(), AgentError> {
        let _ = self.call("thread/compact/start", json!({ "threadId": id })).await?;
        Ok(())
    }

    async fn review(&self, id: &str, target: AgentReviewTarget) -> Result<AgentThread, AgentError> {
        let text = target.text.unwrap_or_default();
        let spec = match target.kind {
            ReviewKind::Uncommitted => json!({ "type": "uncommittedChanges" }),
            ReviewKind::Branch => json!({ "type": "baseBranch", "branch": text }),
            ReviewKind::Commit => json!({ "type": "commit", "sha": text }),
            ReviewKind::Custom => json!({ "type": "custom", "instructions": text }),
        };
        let started: ReviewStarted = self.call_as("review/start", json!({ "threadId": id, "target": spec })).await?;
        let session: ThreadSession = self
            .call_as("thread/read", json!({ "threadId": started.review_thread_id }))
            .await?;
        let settings = session.settings();
        Ok(self.make_thread(session.thread, settings))
    }

    async fn input(&self, id: &str, item: &str, text: &str) -> Result<(), AgentError> {
        let process_id = self
            .state
            .lock()
            .await
            .watches
            .get(id)
            .and_then(|w| w.processes.get(item).cloned())
            .ok_or_else(|| AgentError::ActionFailed("That command isn't running".into()))?;
        let _ = self
            .call(
                "command/exec/write",
                json!({ "processId": process_id, "deltaBase64": BASE64.encode(text.as_bytes()) }),
            )
            .await?;
        Ok(())
    }

    async fn did_finish_watching(&self, id: &str) {
        let (followed, was_taken, was_written) = {
            let mut state = self.state.lock().await;
            let Some(mut watch) = state.watches.remove(id) else { return };
            let followed = watch.rollout_path.is_some();
            watch.stop();
            (followed, state.taken.remove(id), state.written.remove(id))
        };
        if followed {
            return;
        }
        let _ = self.call("thread/unsubscribe", json!({ "threadId": id })).await;
        if (was_written || was_taken) && self.platform.app_running(CODEX_BUNDLE_ID) {
            let plugin = self.arc();
            let thread_id = id.to_owned();
            tokio::spawn(async move {
                plugin.hand_back(&thread_id, was_taken).await;
            });
        }
    }
}

fn encode_input(text: &str, images: &[Vec<u8>]) -> Value {
    let mut parts = Vec::new();
    if !text.is_empty() {
        parts.push(json!({ "type": "text", "text": text }));
    }
    for image in images {
        parts.push(json!({ "type": "image", "url": format!("data:image/jpeg;base64,{}", BASE64.encode(image)) }));
    }
    Value::Array(parts)
}

fn file_stamp(path: &PathBuf) -> Option<(SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireStatus {
    #[serde(rename = "type")]
    kind: String,
    active_flags: Option<Vec<String>>,
}

impl WireStatus {
    fn to_codex_status(&self) -> CodexStatus {
        CodexStatus { kind: self.kind.clone(), active_flags: self.active_flags.clone().unwrap_or_default() }
    }

    fn thread_state(&self) -> ThreadState {
        self.to_codex_status().thread_state()
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodexThread {
    id: String,
    name: Option<String>,
    #[serde(default)]
    preview: String,
    cwd: String,
    updated_at: i64,
    status: WireStatus,
    path: Option<String>,
    model: Option<String>,
    reasoning_effort: Option<String>,
}

impl CodexThread {
    fn title(&self) -> String {
        self.name.clone().unwrap_or_else(|| self.preview.clone())
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ThreadSession {
    thread: CodexThread,
    model: Option<String>,
    reasoning_effort: Option<String>,
    service_tier: Option<String>,
    approval_policy: Option<Value>,
}

impl ThreadSession {
    fn settings(&self) -> AgentSettings {
        let mut options = Vec::new();
        if let Some(tier) = &self.service_tier {
            options.push(AgentSettingValue { key: TIER_KEY.into(), value: tier.clone() });
        }
        if let Some(policy) = self.approval_policy.as_ref().and_then(Value::as_str) {
            options.push(AgentSettingValue { key: APPROVAL_KEY.into(), value: policy.to_owned() });
        }
        AgentSettings {
            model: self.model.clone().or_else(|| self.thread.model.clone()),
            effort: self.reasoning_effort.clone().or_else(|| self.thread.reasoning_effort.clone()),
            options,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page<T> {
    data: Vec<T>,
    next_cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodexModel {
    model: String,
    display_name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    hidden: bool,
    #[serde(default)]
    is_default: bool,
    default_reasoning_effort: String,
    #[serde(default)]
    supported_reasoning_efforts: Vec<Effort>,
    service_tiers: Option<Vec<Tier>>,
    default_service_tier: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Effort {
    reasoning_effort: String,
}

#[derive(Debug, Deserialize)]
struct Tier {
    id: String,
    name: String,
    #[serde(default)]
    description: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReviewStarted {
    review_thread_id: String,
}
