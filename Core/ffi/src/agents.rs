//! The desktop hooks the coding agents (`pinnace_host_common::agents`) need from a host written in Swift or Kotlin.

use std::sync::Arc;

use pinnace_host_common::agents as host_agents;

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

pub(crate) struct ForeignPlatform(pub(crate) Arc<dyn AgentPlatform>);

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
