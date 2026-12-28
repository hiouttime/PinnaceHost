use std::sync::Arc;

use pinnace_core::wire::UpdateStage;
use pinnace_ffi::{Listener, UpdateRequest};
use pinnace_host_common::agents::{AgentHub, DefaultAgentPlatform};
use pinnace_host_common::{Connections, Trust};
use pinnace_protocol::codec::HostUser;

use crate::platform::{Owner, Platform};
use crate::remote::Reach;
use crate::session;
use crate::stage::Stage;

pub struct Host {
    pub key: String,
    pub computer_name: String,
    /// What started this host, for the app to say.
    pub via: String,
    pub trust: Arc<Trust>,
    pub platform: Arc<Platform>,
    pub connections: Arc<Connections>,
    pub reach: Arc<Reach>,
    pub stage: Arc<Stage>,
    pub agents: Arc<AgentHub>,
}

impl Host {
    pub fn new(
        key: String,
        computer_name: String,
        via: String,
        trust: Arc<Trust>,
        platform: Arc<Platform>,
        connections: Arc<Connections>,
        reach: Arc<Reach>,
    ) -> Arc<Self> {
        let stage = Stage::new(Arc::clone(&platform));
        let agents = AgentHub::new(Arc::new(DefaultAgentPlatform));
        agents.set_sender(connections.clone());
        Arc::new(Host {
            key,
            computer_name,
            via,
            trust,
            platform,
            connections,
            reach,
            stage,
            agents,
        })
    }

    /// Whose password a client is asked for, as it is told.
    pub fn user(&self, owner: Owner) -> HostUser {
        HostUser { name: owner.name, picture: None, computer_name: self.computer_name.clone(), pattern: owner.pattern }
    }

    pub async fn serve(self: Arc<Self>, listener: Arc<Listener>) -> anyhow::Result<()> {
        let updates = tokio::spawn({
            let listener = Arc::clone(&listener);
            async move {
                while let Ok(request) = listener.next_update().await {
                    tokio::spawn(refuse_update(request));
                }
            }
        });
        let accepted = async {
            loop {
                let connection = listener.accept().await?;
                let (id, kill) = self.connections.welcome(connection.peer_ip());
                tokio::spawn(session::run(Arc::clone(&self), connection, id, kill));
            }
        }
        .await;
        updates.abort();
        accepted
    }
}

/// A phone asks this host to update itself (section 3, update stream). It updates with its app, through the device's
/// installer, so every request is refused.
async fn refuse_update(request: Arc<UpdateRequest>) {
    log::info!("Refused an update request: this host updates with its app");
    request.send(UpdateStage::Refused).await.ok();
}
