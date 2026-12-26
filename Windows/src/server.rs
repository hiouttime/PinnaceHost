//! The host's port 5988: each connection into a session of its own, counted against the limits (section 6, Limits) by
//! the shared host, and the update requests that arrive beside them.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use pinnace_core::wire::{Channel, UpdateStage};
use pinnace_ffi::{Connection, Frame, Listener, PinnaceError, UpdateRequest};
use pinnace_host_common::agents::{AgentEventSink, AgentHub, DefaultAgentPlatform};
use pinnace_host_common::{Connections, Trust};
use pinnace_protocol::codec::ControlResponse;
use tokio::sync::mpsc;

use crate::hub::Hub;
use crate::session;
use crate::updater::Updater;

struct BroadcastSink(Weak<Host>);

impl AgentEventSink for BroadcastSink {
    fn send(&self, response: ControlResponse) {
        if let Some(host) = self.0.upgrade() {
            host.broadcast_control(response);
        }
    }
}

pub struct Host {
    /// This PC's key, which the check of a pairing code is bound to.
    pub key: String,
    pub trust: Arc<Trust>,
    pub computer_name: String,
    pub user_name: String,
    /// The stage every session shows, and who operates the PC.
    pub hub: Arc<Hub>,
    /// Shared cross-platform coding-agent hub (Codex, Claude Code).
    pub agents: Arc<AgentHub>,
    pub updater: Arc<Updater>,
    pub connections: Arc<Connections>,
    admitted: Mutex<HashMap<u64, mpsc::UnboundedSender<Frame>>>,
}

impl Host {
    pub fn new(key: String, trust: Arc<Trust>, computer_name: String, user_name: String) -> Arc<Self> {
        let hub = Hub::new();
        let agents = AgentHub::new(Arc::new(DefaultAgentPlatform));
        let host = Arc::new(Host {
            updater: Updater::new(Arc::clone(&hub), Arc::clone(&trust)),
            key,
            trust,
            computer_name,
            user_name,
            hub,
            agents,
            connections: Arc::new(Connections::new()),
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

    /// Takes clients from `listener` until it closes, each into a session of its own, and answers the update requests
    /// that arrive on it.
    pub async fn serve(self: Arc<Self>, listener: Arc<Listener>) -> Result<(), PinnaceError> {
        let updates = tokio::spawn({
            let (host, listener) = (Arc::clone(&self), Arc::clone(&listener));
            async move {
                while let Ok(request) = listener.next_update().await {
                    tokio::spawn(Arc::clone(&host).update(request));
                }
            }
        });
        let accepted = async {
            loop {
                let connection = listener.accept().await?;
                self.welcome(connection);
            }
        }
        .await;
        updates.abort();
        accepted
    }

    /// A phone asks this host to update itself (section 3, update stream), hearing each stage as it comes. A device not
    /// approved is refused, as on a Mac.
    async fn update(self: Arc<Self>, request: Arc<UpdateRequest>) {
        let key = request.peer_key();
        if !self.trust.is_approved(&key) {
            log::info!("Refused an update request from a device not approved");
            let _ = request.send(UpdateStage::Refused).await;
            return;
        }
        let (tell, mut stages) = tokio::sync::mpsc::unbounded_channel();
        let updating = tokio::task::spawn_blocking(move || {
            self.updater.install_for(&key, |stage| {
                let _ = tell.send(stage);
            })
        });
        while let Some(stage) = stages.recv().await {
            let _ = request.send(stage).await;
        }
        let _ = updating.await;
    }

    fn welcome(self: &Arc<Self>, connection: Arc<Connection>) {
        let (id, killed) = self.connections.welcome(connection.peer_ip());
        tokio::spawn(session::run(Arc::clone(self), connection, id, killed));
    }
}
