use std::sync::Arc;

use pinnace_core::wire::UpdateStage;
use pinnace_ffi::{Listener, UpdateRequest};
use pinnace_host_common::{Connections, Trust};

use crate::platform::Platform;
use crate::session;
use crate::stage::Stage;

pub struct Host {
    pub key: String,
    pub computer_name: String,
    pub trust: Arc<Trust>,
    pub platform: Arc<Platform>,
    pub connections: Connections,
    pub stage: Arc<Stage>,
}

impl Host {
    pub fn new(key: String, computer_name: String, trust: Arc<Trust>, platform: Arc<Platform>) -> Arc<Self> {
        let stage = Stage::new(Arc::clone(&platform));
        Arc::new(Host { key, computer_name, trust, platform, connections: Connections::new(), stage })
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
