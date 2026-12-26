use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use pinnace_core::wire::{Channel, UpdateStage};
use pinnace_ffi::{Frame, Listener, UpdateRequest};
use pinnace_host_common::agents::{AgentEventSink, AgentHub, DefaultAgentPlatform};
use pinnace_host_common::{Connections, Trust};
use pinnace_protocol::codec::ControlResponse;
use tokio::sync::mpsc;

use crate::platform::Platform;
use crate::remote::Reach;
use crate::session;
use crate::stage::Stage;

struct BroadcastSink(Weak<Host>);

impl AgentEventSink for BroadcastSink {
    fn send(&self, response: ControlResponse) {
        if let Some(host) = self.0.upgrade() {
            host.broadcast_control(response);
        }
    }
}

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
    admitted: Mutex<HashMap<u64, mpsc::UnboundedSender<Frame>>>,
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
        let agents = AgentHub::new(Arc::new(DefaultAgentPlatform), None);
        let host = Arc::new(Host {
            key,
            computer_name,
            via,
            trust,
            platform,
            connections,
            reach,
            stage,
            agents,
            admitted: Mutex::new(HashMap::new()),
        });
        host.agents.set_sender(Arc::new(BroadcastSink(Arc::downgrade(&host))));
        host
    }

    pub fn register_session(&self, id: u64, tx: mpsc::UnboundedSender<Frame>) {
        self.admitted.lock().unwrap_or_else(PoisonError::into_inner).insert(id, tx);
    }

    pub fn unregister_session(&self, id: u64) {
        self.admitted.lock().unwrap_or_else(PoisonError::into_inner).remove(&id);
    }

    pub fn broadcast_control(&self, response: ControlResponse) {
        let frame = Frame { channel: Channel::Control, payload: response.encode(), took_us: 0, lost: 0 };
        let senders: Vec<_> = self.admitted.lock().unwrap_or_else(PoisonError::into_inner).values().cloned().collect();
        for tx in senders {
            let _ = tx.send(frame.clone());
        }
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
