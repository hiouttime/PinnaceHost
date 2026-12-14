//! The host's port 5988 and the connections on it: which are still being let in, and making room when too many are
//! (section 6, Limits).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use pinnace_core::wire::UpdateStage;
use pinnace_ffi::{Connection, Listener, PinnaceError, UpdateRequest};
use tokio::sync::watch;

use crate::hub::Hub;
use crate::session;
use crate::trust::{Standing, Trust};
use crate::updater::Updater;

/// How many connections a host keeps that it hasn't let in, in all and from one address; the oldest makes room.
const MAX_UNADMITTED: usize = 32;
const MAX_UNADMITTED_PER_SOURCE: usize = 4;

struct Entry {
    source: String,
    began: Instant,
    /// The device's key once it is let in; until then it counts toward the limits.
    admitted: Option<String>,
    /// Set to close the connection, as when a newer one needs its place.
    kill: watch::Sender<bool>,
    killed: bool,
}

/// One connected device, as the console lists it.
pub struct Connected {
    pub id: u64,
    pub source: String,
    pub key: Option<String>,
    pub since: Instant,
}

pub struct Host {
    /// This PC's key, which goes into the pairing commitments.
    pub key: String,
    pub trust: Arc<Trust>,
    pub computer_name: String,
    pub user_name: String,
    /// The stage every session shows, and who operates the PC.
    pub hub: Arc<Hub>,
    pub updater: Arc<Updater>,
    connections: Mutex<HashMap<u64, Entry>>,
    next_id: AtomicU64,
}

impl Host {
    pub fn new(key: String, trust: Arc<Trust>, computer_name: String, user_name: String) -> Arc<Self> {
        let hub = Hub::new();
        Arc::new(Host {
            updater: Updater::new(Arc::clone(&hub), Arc::clone(&trust)),
            key,
            trust,
            computer_name,
            user_name,
            hub,
            connections: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
        })
    }

    fn connections(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Entry>> {
        self.connections.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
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
        if self.trust.standing(&key) == Standing::Unknown {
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
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let source = connection.peer_ip();
        let (kill, killed) = watch::channel(false);
        {
            let mut connections = self.connections();
            make_room(&mut connections, &source);
            connections.insert(id, Entry { source, began: Instant::now(), admitted: None, kill, killed: false });
        }
        tokio::spawn(session::run(Arc::clone(self), connection, id, killed));
    }

    /// The client was let in: it no longer counts toward the limits.
    pub fn admitted(&self, id: u64, key: &str) {
        if let Some(entry) = self.connections().get_mut(&id) {
            entry.admitted = Some(key.to_owned());
        }
    }

    pub fn finished(&self, id: u64) {
        self.connections().remove(&id);
    }

    pub fn connected(&self) -> Vec<Connected> {
        let mut list: Vec<_> = self
            .connections()
            .iter()
            .map(|(id, entry)| Connected {
                id: *id,
                source: entry.source.clone(),
                key: entry.admitted.clone(),
                since: entry.began,
            })
            .collect();
        list.sort_by_key(|connected| connected.id);
        list
    }
}

/// Closes the oldest connections not yet let in, from `source` and in all, so a new one from `source` fits.
fn make_room(connections: &mut HashMap<u64, Entry>, source: &str) {
    let oldest_waiting = |connections: &HashMap<u64, Entry>, from: Option<&str>| {
        let waiting: Vec<_> = connections
            .iter()
            .filter(|(_, entry)| entry.admitted.is_none() && !entry.killed)
            .filter(|(_, entry)| from.is_none_or(|from| entry.source == from))
            .map(|(id, entry)| (*id, entry.began))
            .collect();
        (waiting.len(), waiting.into_iter().min_by_key(|(_, began)| *began).map(|(id, _)| id))
    };
    for (limit, from) in [(MAX_UNADMITTED_PER_SOURCE, Some(source)), (MAX_UNADMITTED, None)] {
        loop {
            let (count, oldest) = oldest_waiting(connections, from);
            let (true, Some(oldest)) = (count >= limit, oldest) else { break };
            let entry = connections.get_mut(&oldest).expect("listed just now");
            entry.killed = true;
            entry.kill.send_replace(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn entry(source: &str, began: Instant) -> Entry {
        Entry { source: source.into(), began, admitted: None, kill: watch::channel(false).0, killed: false }
    }

    #[test]
    fn the_oldest_from_an_address_makes_room() {
        let start = Instant::now();
        let mut connections = HashMap::new();
        for id in 0..4u64 {
            connections.insert(id, entry("10.0.0.2", start + Duration::from_secs(id)));
        }
        connections.insert(9, entry("10.0.0.3", start));
        make_room(&mut connections, "10.0.0.2");
        let killed: Vec<_> = connections.iter().filter(|(_, entry)| entry.killed).map(|(id, _)| *id).collect();
        assert_eq!(killed, vec![0]);
    }

    #[test]
    fn admitted_ones_never_count() {
        let start = Instant::now();
        let mut connections = HashMap::new();
        for id in 0..40u64 {
            let mut admitted = entry(&format!("10.0.1.{id}"), start);
            admitted.admitted = Some("key".into());
            connections.insert(id, admitted);
        }
        make_room(&mut connections, "10.0.1.1");
        assert!(connections.values().all(|entry| !entry.killed));
    }
}
