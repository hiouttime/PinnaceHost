//! The device as others see it: what `hello` says of it, its preview and launcher. The connections themselves run in the
//! shared host (`pinnace_host_common`).

use std::sync::Arc;

use pinnace_core::wire::UpdateStage;
use pinnace_host_common::agents::AgentReplySink;
use pinnace_host_common::{Common, Link, Reply, Start, missing_icons};
use pinnace_protocol::codec::{
    Blob, ControlResponse, Failure, HostFeature, HostInfo, HostPlatform, HostUser, LauncherContents, SessionOptions,
    SessionRole,
};
use tokio::sync::mpsc;

use crate::platform::{Owner, Platform};
use crate::remote::Reach;
use crate::session::{Event, Session};
use crate::stage::Stage;

pub struct Host {
    pub common: Common,
    pub computer_name: String,
    /// What started this host, for the app to say.
    pub via: String,
    pub platform: Arc<Platform>,
    pub reach: Arc<Reach>,
    pub stage: Arc<Stage>,
}

impl Host {
    pub fn new(
        common: Common,
        computer_name: String,
        via: String,
        platform: Arc<Platform>,
        reach: Arc<Reach>,
    ) -> Arc<Self> {
        let stage = Stage::new(Arc::clone(&platform));
        Arc::new(Host { common, computer_name, via, platform, reach, stage })
    }

    /// Whose password unlocks the device, while it is locked.
    pub fn locked_user(&self) -> Option<HostUser> {
        self.platform.locked_by().map(|owner| self.host_user(owner))
    }

    fn host_user(&self, owner: Owner) -> HostUser {
        HostUser {
            name: owner.name,
            picture: None,
            computer_name: self.computer_name.clone(),
            method: owner.method,
            passwordless: owner.passwordless,
        }
    }
}

impl pinnace_host_common::Host for Host {
    type Session = Session;

    fn common(&self) -> &Common {
        &self.common
    }

    async fn describe(&self, key: &str) -> HostInfo {
        HostInfo {
            computer_name: self.computer_name.clone(),
            platform: HostPlatform::Android,
            version: env!("CARGO_PKG_VERSION").into(),
            features: vec![HostFeature::Launcher, HostFeature::TextInput, HostFeature::Unlock, HostFeature::Audio],
            agent_providers: self.common.agents.installed_providers(),
            controller: self.stage.operating_name(key),
            locked: self.locked_user(),
            update: None,
            portholes: vec![],
        }
    }

    async fn user(&self) -> HostUser {
        self.host_user(self.platform.owner().await)
    }

    async fn locked(&self) -> Option<HostUser> {
        self.locked_user()
    }

    async fn preview(&self) -> Vec<u8> {
        self.platform.preview().await
    }

    async fn launcher(&self, cached_icons: Vec<String>, reply: Reply) {
        let contents = self.platform.launcher().await.unwrap_or_else(|| LauncherContents {
            windows: Vec::new(),
            dock: Vec::new(),
            apps: Vec::new(),
            notice: Some(Failure::Other { detail: "the device's apps couldn't be read".into() }),
        });
        let missing = missing_icons(&contents, cached_icons);
        let windows: Vec<u32> = contents.windows.iter().map(|window| window.id).collect();
        reply.control(ControlResponse::Launcher(contents));
        for path in missing {
            if reply.is_gone() {
                return;
            }
            if let Some(png) = self.platform.icon(&path).await {
                reply.blob(Blob::AppIcon { path, png });
            }
        }
        for id in windows {
            if reply.is_gone() {
                return;
            }
            if let Some(jpeg) = self.platform.thumbnail(id).await {
                reply.blob(Blob::WindowThumbnail { id, jpeg });
            }
        }
    }

    async fn begin(
        self: Arc<Self>,
        link: Link<Event>,
        options: SessionOptions,
        role: SessionRole,
    ) -> Result<(Session, Start), Failure> {
        Session::begin(self, link, options, role)
    }

    /// It updates with its app, through the device's installer, so every request is refused.
    async fn update(&self, _key: String, stages: mpsc::UnboundedSender<UpdateStage>) {
        stages.send(UpdateStage::Refused).ok();
    }
}
