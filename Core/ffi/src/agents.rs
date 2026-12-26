//! Thin UniFFI facade over `pinnace_host_common::agents`, entering the shared Tokio runtime for calls from foreign
//! executors.

use std::sync::Arc;

use pinnace_host_common::agents as host_agents;
use pinnace_protocol::codec::{Blob, ControlResponse, ThreadAction};

use crate::{RUNTIME, on_runtime};

/// Errors thrown by host-supplied `AgentPlatform` hooks.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, uniffi::Error)]
pub enum AgentError {
    #[error("No plugin for {provider}")]
    PluginNotFound { provider: String },
    #[error("No thread {id}")]
    ThreadNotFound { id: String },
    #[error("Not trusted for Accessibility")]
    AccessibilityRequired,
    #[error("{app} isn't installed")]
    AppNotInstalled { app: String },
    #[error("The thread is read-only")]
    ReadOnly,
    #[error("The request is no longer waiting")]
    RequestGone,
    #[error("{detail}")]
    ActionFailed { detail: String },
}

impl From<AgentError> for host_agents::AgentError {
    fn from(error: AgentError) -> Self {
        match error {
            AgentError::PluginNotFound { provider } => Self::PluginNotFound(provider),
            AgentError::ThreadNotFound { id } => Self::ThreadNotFound(id),
            AgentError::AccessibilityRequired => Self::AccessibilityRequired,
            AgentError::AppNotInstalled { app } => Self::AppNotInstalled(app),
            AgentError::ReadOnly => Self::ReadOnly,
            AgentError::RequestGone => Self::RequestGone,
            AgentError::ActionFailed { detail } => Self::ActionFailed(detail),
        }
    }
}

impl From<uniffi::UnexpectedUniFFICallbackError> for AgentError {
    fn from(error: uniffi::UnexpectedUniFFICallbackError) -> Self {
        AgentError::ActionFailed { detail: error.reason }
    }
}

/// Narrow desktop GUI & power hooks supplied by the host application.
#[uniffi::export(with_foreign)]
#[async_trait::async_trait]
pub trait AgentPlatform: Send + Sync {
    fn app_path(&self, app_id: String) -> Option<String>;
    fn app_running(&self, app_id: String) -> bool;
    async fn release_desktop_thread(&self, provider: String, id: String, title: String) -> Result<(), AgentError>;
    async fn restore_desktop_thread(&self, provider: String, id: String, title: String) -> Result<(), AgentError>;
    async fn open_url(&self, url: String) -> Result<(), AgentError>;
    fn set_keep_awake(&self, awake: bool);
}

struct ForeignPlatform(Arc<dyn AgentPlatform>);

#[async_trait::async_trait]
impl host_agents::AgentPlatform for ForeignPlatform {
    fn app_path(&self, app_id: &str) -> Option<String> {
        self.0.app_path(app_id.to_owned())
    }
    fn app_running(&self, app_id: &str) -> bool {
        self.0.app_running(app_id.to_owned())
    }
    async fn release_desktop_thread(&self, provider: &str, id: &str, title: &str) -> Result<(), host_agents::AgentError> {
        self.0
            .release_desktop_thread(provider.to_owned(), id.to_owned(), title.to_owned())
            .await
            .map_err(Into::into)
    }
    async fn restore_desktop_thread(&self, provider: &str, id: &str, title: &str) -> Result<(), host_agents::AgentError> {
        self.0
            .restore_desktop_thread(provider.to_owned(), id.to_owned(), title.to_owned())
            .await
            .map_err(Into::into)
    }
    async fn open_url(&self, url: &str) -> Result<(), host_agents::AgentError> {
        self.0.open_url(url.to_owned()).await.map_err(Into::into)
    }
    fn set_keep_awake(&self, awake: bool) {
        self.0.set_keep_awake(awake);
    }
}

/// Broadcasts unsolicited control responses (such as refreshed `Threads` lists) to all admitted sessions.
#[uniffi::export(with_foreign)]
pub trait AgentEventSink: Send + Sync {
    fn send(&self, response: ControlResponse);
}

struct ForeignEventSink(Arc<dyn AgentEventSink>);

impl host_agents::AgentEventSink for ForeignEventSink {
    fn send(&self, response: ControlResponse) {
        self.0.send(response);
    }
}

/// Sends control responses and binary blobs back to one client session.
#[uniffi::export(with_foreign)]
pub trait AgentReplySink: Send + Sync {
    fn control(&self, response: ControlResponse);
    fn blob(&self, blob: Blob);
}

struct ForeignReplySink(Arc<dyn AgentReplySink>);

impl host_agents::AgentReplySink for ForeignReplySink {
    fn control(&self, response: ControlResponse) {
        self.0.control(response);
    }
    fn blob(&self, blob: Blob) {
        self.0.blob(blob);
    }
}

/// UniFFI facade over `pinnace_host_common::agents::AgentHub`.
#[derive(uniffi::Object)]
pub struct AgentHub(Arc<host_agents::AgentHub>);

#[uniffi::export]
impl AgentHub {
    #[uniffi::constructor]
    pub fn new(platform: Arc<dyn AgentPlatform>) -> Arc<Self> {
        let _entered = RUNTIME.enter();
        Arc::new(AgentHub(host_agents::AgentHub::new(Arc::new(ForeignPlatform(platform)))))
    }

    pub fn set_sender(&self, sink: Arc<dyn AgentEventSink>) {
        self.0.set_sender(Arc::new(ForeignEventSink(sink)));
    }

    pub fn installed_providers(&self) -> Vec<String> {
        self.0.installed_providers()
    }

    pub fn watching_sessions(&self) -> Vec<String> {
        self.0.watching_sessions().into_iter().collect()
    }

    pub async fn fetch_threads(&self, provider: Option<String>, reply: Arc<dyn AgentReplySink>) -> Vec<String> {
        let sink = ForeignReplySink(reply);
        on_runtime(self.0.fetch_threads(provider.as_deref(), &sink)).await
    }

    pub async fn start_thread(&self, provider: String, cwd: Option<String>, reply: Arc<dyn AgentReplySink>) {
        let sink = ForeignReplySink(reply);
        on_runtime(self.0.start_thread(&provider, cwd, &sink)).await;
    }

    pub async fn fetch_models(&self, provider: String, reply: Arc<dyn AgentReplySink>) {
        let sink = ForeignReplySink(reply);
        on_runtime(self.0.fetch_models(&provider, &sink)).await;
    }

    pub async fn thread_action(
        &self,
        session_id: String,
        provider: String,
        id: String,
        action: ThreadAction,
        reply: Arc<dyn AgentReplySink>,
    ) {
        let sink: Arc<dyn host_agents::AgentReplySink> = Arc::new(ForeignReplySink(reply));
        on_runtime(self.0.thread_action(&session_id, &provider, &id, action, sink)).await;
    }

    pub async fn end_session(&self, session_id: String) {
        on_runtime(self.0.end_session(&session_id)).await;
    }
}
