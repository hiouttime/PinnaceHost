//! The connections on a host's port and which are still being let in, making room when too many are (section 6,
//! Limits); and what a host tells every device it let in.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use pinnace_protocol::codec::ControlResponse;
use tokio::sync::watch;

use crate::agents::{AgentEventSink, AgentReplySink};

/// How many connections a host keeps that it hasn't let in, in all and from one address; the oldest makes room.
const MAX_UNADMITTED: usize = 32;
const MAX_UNADMITTED_PER_SOURCE: usize = 4;

struct Entry {
    source: String,
    began: Instant,
    /// The device once it is let in; until then it counts toward the limits.
    admitted: Option<Admitted>,
    /// Set to close the connection, as when a newer one needs its place.
    kill: watch::Sender<bool>,
    killed: bool,
}

struct Admitted {
    key: String,
    session: Box<dyn AgentReplySink>,
}

/// One connected device, as the host lists it.
pub struct Connected {
    pub id: u64,
    pub source: String,
    pub key: Option<String>,
    pub since: Instant,
}

pub struct Connections {
    entries: Mutex<HashMap<u64, Entry>>,
    next_id: AtomicU64,
}

impl Connections {
    pub fn new() -> Self {
        Connections { entries: Mutex::new(HashMap::new()), next_id: AtomicU64::new(1) }
    }

    fn entries(&self) -> MutexGuard<'_, HashMap<u64, Entry>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Counts a new connection from `source`, closing older ones not let in yet if it doesn't fit. Returns its number,
    /// and what turns true when it has to close.
    pub fn welcome(&self, source: String) -> (u64, watch::Receiver<bool>) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (kill, killed) = watch::channel(false);
        let mut entries = self.entries();
        make_room(&mut entries, &source);
        entries.insert(id, Entry { source, began: Instant::now(), admitted: None, kill, killed: false });
        (id, killed)
    }

    /// The client was let in: it no longer counts toward the limits, and hears by `session` what the host tells everyone.
    pub fn admitted(&self, id: u64, key: &str, session: impl AgentReplySink + 'static) {
        if let Some(entry) = self.entries().get_mut(&id) {
            entry.admitted = Some(Admitted { key: key.to_owned(), session: Box::new(session) });
        }
    }

    pub fn finished(&self, id: u64) {
        self.entries().remove(&id);
    }

    pub fn connected(&self) -> Vec<Connected> {
        let mut list: Vec<_> = self
            .entries()
            .iter()
            .map(|(id, entry)| Connected {
                id: *id,
                source: entry.source.clone(),
                key: entry.admitted.as_ref().map(|admitted| admitted.key.clone()),
                since: entry.began,
            })
            .collect();
        list.sort_by_key(|connected| connected.id);
        list
    }

    /// The keys of the devices let in now.
    pub fn keys(&self) -> BTreeSet<String> {
        self.entries().values().filter_map(|entry| Some(entry.admitted.as_ref()?.key.clone())).collect()
    }

    /// Whether a phone is let in, so remote access checks its mailbox less often.
    pub fn in_session(&self) -> bool {
        self.entries().values().any(|entry| entry.admitted.is_some())
    }
}

/// The coding agents' news goes to every device let in.
impl AgentEventSink for Connections {
    fn send(&self, response: ControlResponse) {
        for admitted in self.entries().values().filter_map(|entry| entry.admitted.as_ref()) {
            admitted.session.control(response.clone());
        }
    }
}

/// Closes the oldest connections not yet let in, from `source` and in all, so a new one from `source` fits.
fn make_room(entries: &mut HashMap<u64, Entry>, source: &str) {
    let oldest_waiting = |entries: &HashMap<u64, Entry>, from: Option<&str>| {
        let waiting: Vec<_> = entries
            .iter()
            .filter(|(_, entry)| entry.admitted.is_none() && !entry.killed)
            .filter(|(_, entry)| from.is_none_or(|from| entry.source == from))
            .map(|(id, entry)| (*id, entry.began))
            .collect();
        (waiting.len(), waiting.into_iter().min_by_key(|(_, began)| *began).map(|(id, _)| id))
    };
    for (limit, from) in [(MAX_UNADMITTED_PER_SOURCE, Some(source)), (MAX_UNADMITTED, None)] {
        loop {
            let (count, oldest) = oldest_waiting(entries, from);
            let (true, Some(oldest)) = (count >= limit, oldest) else { break };
            let entry = entries.get_mut(&oldest).expect("listed just now");
            entry.killed = true;
            entry.kill.send_replace(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use pinnace_protocol::codec::{Blob, Failure};

    use super::*;

    struct Device(std::sync::mpsc::Sender<ControlResponse>);

    impl AgentReplySink for Device {
        fn control(&self, response: ControlResponse) {
            self.0.send(response).unwrap();
        }
        fn blob(&self, _: Blob) {}
    }

    fn entry(source: &str, began: Instant) -> Entry {
        Entry { source: source.into(), began, admitted: None, kill: watch::channel(false).0, killed: false }
    }

    #[test]
    fn the_oldest_from_an_address_makes_room() {
        let start = Instant::now();
        let mut entries = HashMap::new();
        for id in 0..4u64 {
            entries.insert(id, entry("10.0.0.2", start + Duration::from_secs(id)));
        }
        entries.insert(9, entry("10.0.0.3", start));
        make_room(&mut entries, "10.0.0.2");
        let killed: Vec<_> = entries.iter().filter(|(_, entry)| entry.killed).map(|(id, _)| *id).collect();
        assert_eq!(killed, vec![0]);
    }

    #[test]
    fn admitted_ones_never_count() {
        let start = Instant::now();
        let mut entries = HashMap::new();
        for id in 0..40u64 {
            let mut admitted = entry(&format!("10.0.1.{id}"), start);
            let session = Box::new(Device(std::sync::mpsc::channel().0));
            admitted.admitted = Some(Admitted { key: "key".into(), session });
            entries.insert(id, admitted);
        }
        make_room(&mut entries, "10.0.1.1");
        assert!(entries.values().all(|entry| !entry.killed));
    }

    #[test]
    fn what_the_host_tells_everyone_reaches_only_those_let_in() {
        let connections = Connections::new();
        let (tells, heard) = std::sync::mpsc::channel();
        let (id, _) = connections.welcome("10.0.0.2".into());
        connections.welcome("10.0.0.3".into());
        connections.admitted(id, "key", Device(tells));
        connections.send(ControlResponse::SessionFailed { failure: Failure::ScreenLocked {} });
        assert_eq!(heard.try_iter().count(), 1);
        connections.finished(id);
        connections.send(ControlResponse::SessionFailed { failure: Failure::ScreenLocked {} });
        assert_eq!(heard.try_iter().count(), 0);
    }
}
