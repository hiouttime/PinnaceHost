//! The conversations on a person's saved devices: a connection to each device that serves them, which never begins a
//! session, so no display appears there, and what those devices say, kept in the order it came. The apps show it, and
//! say how to reach a device.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use pinnace_protocol::codec::{
    AgentCapability, AgentCommand, AgentConfigOption, AgentEvent, AgentItem, AgentModel, AgentStatus, AgentThread, Blob,
    ClientInfo, ControlRequest, ControlResponse, Failure, HostInfo, HostUser, ThreadAction, UnlockMethod,
};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use super::relay::RelayClient;
use super::session::{Admitter, PairingAnswer, PairingPrompt};
use super::{ClientError, Route};
use crate::RUNTIME;

/// How long a lost device is left before it is tried again: twice as long each time, up to the last.
const FIRST_PAUSE: Duration = Duration::from_secs(3);
const LONGEST_PAUSE: Duration = Duration::from_secs(45);

/// A saved device, and the agents it said it has: `None` for one not asked yet.
#[derive(Debug, Clone, uniffi::Record)]
pub struct AgentDevice {
    pub id: String,
    pub providers: Option<Vec<String>>,
}

/// A connection to a device under way, with what lets this one in.
#[derive(uniffi::Record)]
pub struct AgentDial {
    pub relay: Arc<RelayClient>,
    /// The keys the device may present.
    pub known_keys: Vec<String>,
    /// Its login password, once the person gave it.
    pub password: Option<String>,
}

/// The app's saved devices.
#[uniffi::export(with_foreign)]
#[async_trait::async_trait]
pub trait AgentDevices: Send + Sync {
    /// Dials a device; `None` when this one has no key to connect with.
    async fn dial(&self, device: String) -> Option<AgentDial>;
    /// The device with `key` let this one in, saying `host` of itself.
    async fn admitted(&self, device: String, host: HostInfo, key: String);
    /// The device turned `password` down, as after it changed there. Kept, every connection would give it again, and
    /// each time it would count toward locking the device's password checks.
    async fn forget_password(&self, device: String, password: String);
}

/// How the conversations of a device are reached.
#[derive(Debug, Clone, uniffi::Enum)]
pub enum AgentLink {
    Connecting,
    Connected { locked: bool },
    NeedsPassword { user: HostUser },
    /// It knows this device no longer, or never did.
    NotPaired,
    Offline { error: ClientError },
}

/// Why something asked of a conversation wasn't done.
#[derive(Debug, Clone, PartialEq, thiserror::Error, uniffi::Error)]
pub enum AgentRefusal {
    #[error("the device isn't connected")]
    NotConnected,
    /// It is starting another conversation still.
    #[error("the device is busy")]
    Busy,
    #[error("{failure:?}")]
    Failed { failure: Failure },
}

/// What changed. A thread's `key` is `<provider>:<id>`.
#[derive(Debug, Clone, uniffi::Enum)]
pub enum AgentChange {
    /// The device is gone from the list, and everything of it.
    Forgotten { device: String },
    /// `None` for a device with no conversations to reach.
    Link { device: String, link: Option<AgentLink> },
    Threads { device: String, threads: Vec<AgentThread> },
    /// The thread at `index` of the device's; one past the last for a new one.
    Thread { device: String, index: u32, thread: AgentThread },
    /// A thread's items from `from` on.
    Items { device: String, key: String, from: u32, items: Vec<AgentItem> },
    /// A thread turned to another state. `first_listing` when it is what was there already, as the device first listed it.
    State { device: String, thread: AgentThread, previous: Option<AgentStatus>, first_listing: bool },
    /// What last failed in a thread, or on the device outside any; `None` once it no longer counts.
    Refusal { device: String, key: Option<String>, refusal: Option<AgentRefusal> },
    /// What an agent offers, for a conversation not started yet.
    Models {
        device: String,
        provider: String,
        models: Vec<AgentModel>,
        capabilities: Vec<AgentCapability>,
        config_options: Vec<AgentConfigOption>,
    },
    /// A picture in a conversation.
    Image { device: String, path: String, data: Vec<u8> },
}

/// Every device's conversations.
#[derive(uniffi::Object)]
pub struct AgentConnections {
    core: Arc<Core>,
    changes: tokio::sync::Mutex<UnboundedReceiver<AgentChange>>,
}

struct Core {
    app: Arc<dyn AgentDevices>,
    client: ClientInfo,
    devices: Mutex<BTreeMap<String, Device>>,
    changes: UnboundedSender<AgentChange>,
}

#[derive(Default)]
struct Device {
    /// Keeps the connection up, until it is dropped or has nothing left to try.
    keeping: Option<Keeping>,
    /// Once it let this one in.
    relay: Option<Arc<RelayClient>>,
    /// `None` until it listed them.
    threads: Option<Vec<AgentThread>>,
    items: HashMap<String, Vec<AgentItem>>,
    /// The provider and id of the thread that is open.
    watched: Option<(String, String)>,
    /// At most one: a second start's reply couldn't be told from the first's.
    start: Option<Start>,
}

/// A request that a thread answers: a new one's, or a fork's or review's.
struct Start {
    /// The key of the thread it starts from; `None` for a new one.
    source: Option<String>,
    started: oneshot::Sender<Result<AgentThread, AgentRefusal>>,
}

struct Keeping(JoinHandle<()>);

impl Drop for Keeping {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Closes the connection however its end comes, as the app may hold it too.
struct Dialed(AgentDial);

impl Drop for Dialed {
    fn drop(&mut self) {
        self.0.relay.close();
    }
}

fn key(provider: &str, id: &str) -> String {
    format!("{provider}:{id}")
}

fn thread_action(provider: &str, id: &str, action: ThreadAction) -> ControlRequest {
    ControlRequest::Agent(AgentCommand::Thread { provider: provider.into(), id: id.into(), action })
}

#[uniffi::export]
impl AgentConnections {
    /// `client` is how this device introduces itself.
    #[uniffi::constructor]
    pub fn new(client: ClientInfo, devices: Arc<dyn AgentDevices>) -> Arc<Self> {
        let (changes, inbox) = mpsc::unbounded_channel();
        let core = Core { app: devices, client, devices: Mutex::default(), changes };
        Arc::new(AgentConnections { core: Arc::new(core), changes: tokio::sync::Mutex::new(inbox) })
    }

    /// The next change, in the order they came.
    pub async fn next_change(&self) -> Option<AgentChange> {
        self.changes.lock().await.recv().await
    }

    /// Connects to the devices with agents and those not asked yet, or to every one again when `reprobe`; drops the rest.
    pub fn sync(&self, devices: Vec<AgentDevice>, reprobe: bool) {
        let wanted: Vec<_> = devices
            .into_iter()
            .filter(|device| reprobe || device.providers.as_ref().is_none_or(|providers| !providers.is_empty()))
            .map(|device| device.id)
            .collect();
        let mut known = self.core.devices();
        known.retain(|id, _| {
            let stays = wanted.contains(id);
            if !stays {
                self.core.tell(AgentChange::Forgotten { device: id.clone() });
            }
            stays
        });
        for id in wanted {
            let device = known.entry(id.clone()).or_default();
            if reprobe || device.keeping.as_ref().is_none_or(|keeping| keeping.0.is_finished()) {
                self.core.connect(id, device);
            }
        }
    }

    /// Tries the devices out of reach again now, and asks the others for their threads.
    pub fn refresh(&self) {
        for (id, device) in self.core.devices().iter_mut() {
            match &device.relay {
                Some(relay) => relay.send_request(ControlRequest::Agent(AgentCommand::Threads { provider: None })),
                None => self.core.connect(id.clone(), device),
            }
        }
    }

    /// Connects to a device afresh, as once its password was given.
    pub fn reconnect(&self, device: String) {
        if let Some(known) = self.core.devices().get_mut(&device) {
            self.core.connect(device, known);
        }
    }

    pub fn disconnect_all(&self) {
        self.core.devices().values_mut().for_each(Device::disconnect);
    }

    /// Which way a device is reached, once connected.
    pub fn route(&self, device: String) -> Option<Route> {
        self.core.relay(&device)?.route()
    }

    /// Follows a thread from the whole of it on, now or as soon as the device is connected.
    pub fn watch(&self, device: String, provider: String, id: String) {
        if let Some(known) = self.core.devices().get_mut(&device) {
            known.send(thread_action(&provider, &id, ThreadAction::Watch {}));
            known.watched = Some((provider, id));
        }
    }

    pub fn unwatch(&self, device: String, provider: String, id: String) {
        if let Some(known) = self.core.devices().get_mut(&device) {
            known.send(thread_action(&provider, &id, ThreadAction::Unwatch {}));
            known.watched.take_if(|watched| *watched == (provider, id));
        }
    }

    pub fn fetch_models(&self, device: String, provider: String) {
        if let Some(relay) = self.core.relay(&device) {
            relay.send_request(ControlRequest::Agent(AgentCommand::Models { provider }));
        }
    }

    /// Does `action` on a thread, whose last failure no longer counts.
    pub fn act(&self, device: String, provider: String, id: String, action: ThreadAction) {
        let relay = self.core.relay(&device);
        let refusal = relay.is_none().then_some(AgentRefusal::NotConnected);
        self.core.tell(AgentChange::Refusal { device, key: Some(key(&provider, &id)), refusal });
        if let Some(relay) = relay {
            relay.send_request(thread_action(&provider, &id, action));
        }
    }

    /// Sends a command a new thread answers: a `start`, or a thread's `fork` or `review`.
    pub async fn start(&self, device: String, command: AgentCommand) -> Result<AgentThread, AgentRefusal> {
        let started = {
            let mut devices = self.core.devices();
            let known = devices.get_mut(&device).ok_or(AgentRefusal::NotConnected)?;
            let relay = known.relay.as_ref().ok_or(AgentRefusal::NotConnected)?;
            if known.start.is_some() {
                return Err(AgentRefusal::Busy);
            }
            let source = match &command {
                AgentCommand::Thread { provider, id, .. } => Some(key(provider, id)),
                _ => None,
            };
            let (started, answer) = oneshot::channel();
            relay.send_request(ControlRequest::Agent(command));
            known.start = Some(Start { source, started });
            answer
        };
        // Dropped with the connection.
        started.await.unwrap_or(Err(AgentRefusal::NotConnected))
    }
}

impl Drop for AgentConnections {
    fn drop(&mut self) {
        self.disconnect_all();
    }
}

impl Device {
    fn send(&self, request: ControlRequest) {
        if let Some(relay) = &self.relay {
            relay.send_request(request);
        }
    }

    fn disconnect(&mut self) {
        self.keeping = None;
        self.relay = None;
        self.start = None;
    }
}

impl Core {
    fn devices(&self) -> MutexGuard<'_, BTreeMap<String, Device>> {
        self.devices.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn relay(&self, device: &str) -> Option<Arc<RelayClient>> {
        self.devices().get(device)?.relay.clone()
    }

    fn tell(&self, change: AgentChange) {
        let _ = self.changes.send(change);
    }

    fn link(&self, device: &str, link: Option<AgentLink>) {
        self.tell(AgentChange::Link { device: device.into(), link });
    }

    fn connect(self: &Arc<Self>, id: String, device: &mut Device) {
        device.disconnect();
        self.link(&id, Some(AgentLink::Connecting));
        device.keeping = Some(Keeping(RUNTIME.spawn(Arc::clone(self).keep(id))));
    }

    /// Connects to a device again and again, until it needs the person or has no conversations.
    async fn keep(self: Arc<Self>, id: String) {
        let mut pause = FIRST_PAUSE;
        loop {
            let Some(dial) = self.app.dial(id.clone()).await else {
                return self.link(&id, Some(AgentLink::Offline { error: ClientError::NoDeviceKey }));
            };
            let mut admitted = false;
            let link = self.follow(&id, &Dialed(dial), &mut admitted).await;
            if let Some(device) = self.devices().get_mut(&id) {
                (device.relay, device.start) = (None, None);
            }
            let again = matches!(link, Some(AgentLink::Offline { .. }));
            self.link(&id, link);
            if !again {
                return;
            }
            if admitted {
                pause = FIRST_PAUSE;
            }
            tokio::time::sleep(pause).await;
            pause = (pause * 2).min(LONGEST_PAUSE);
        }
    }

    /// Runs one connection to its end, and says what the device's link is then.
    async fn follow(&self, id: &str, Dialed(dial): &Dialed, admitted: &mut bool) -> Option<AgentLink> {
        let AgentDial { relay, known_keys, password } = dial;
        let admitter = Arc::new(Known { keys: known_keys.clone(), asked: Mutex::default() });
        let host = match relay.admit(self.client.clone(), password.clone(), false, admitter.clone()).await {
            Ok(admission) => admission.host,
            Err(error) => {
                let asked = admitter.asked.lock().unwrap_or_else(PoisonError::into_inner).take();
                return match (asked, error) {
                    (Some(user), _) => {
                        if let Some(password) = password {
                            self.app.forget_password(id.into(), password.clone()).await;
                        }
                        // Only an Android device takes a pattern, and it has no conversations to ask for one over.
                        (user.method == UnlockMethod::Password).then_some(AgentLink::NeedsPassword { user })
                    }
                    (None, ClientError::PairingUnverified) => Some(AgentLink::NotPaired),
                    (None, error) => Some(AgentLink::Offline { error }),
                };
            }
        };
        *admitted = true;
        let (serves, locked) = (!host.agent_providers.is_empty(), host.locked.is_some());
        self.app.admitted(id.into(), host, relay.host_key().unwrap_or_default()).await;
        if !serves {
            return None;
        }
        relay.send_request(ControlRequest::Agent(AgentCommand::Threads { provider: None }));
        if let Some(device) = self.devices().get_mut(id) {
            device.relay = Some(relay.clone());
            if let Some((provider, thread)) = &device.watched {
                relay.send_request(thread_action(provider, thread, ThreadAction::Watch {}));
            }
            self.link(id, Some(AgentLink::Connected { locked }));
        }
        loop {
            tokio::select! {
                response = relay.receive_control() => match response {
                    Ok(ControlResponse::Agent(event)) => {
                        if let Some(device) = self.devices().get_mut(id) {
                            device.take(id, event, &|change| self.tell(change));
                        }
                    }
                    Ok(_) => {}
                    Err(error) => return Some(AgentLink::Offline { error }),
                },
                Some(blob) = relay.next_blob() => {
                    if let Blob::AgentImage { path, data } = blob {
                        self.tell(AgentChange::Image { device: id.into(), path, data });
                    }
                }
            }
        }
    }
}

impl Device {
    fn take(&mut self, id: &str, event: AgentEvent, tell: &dyn Fn(AgentChange)) {
        let device = || id.to_owned();
        match event {
            AgentEvent::Threads { threads } => {
                let previous = self.threads.replace(threads.clone());
                for thread in &threads {
                    let known = previous.iter().flatten().find(|known| known.provider == thread.provider && known.id == thread.id);
                    turned(id, thread, known.map(|known| &known.status), previous.is_none(), tell);
                }
                tell(AgentChange::Refusal { device: device(), key: None, refusal: None });
                if previous.as_ref() != Some(&threads) {
                    tell(AgentChange::Threads { device: device(), threads });
                }
            }
            AgentEvent::ThreadUpdate { thread, reset, items } => {
                let key = key(&thread.provider, &thread.id);
                self.put(id, thread, tell);
                let list = self.items.entry(key.clone()).or_default();
                if reset {
                    list.clear();
                }
                let mut from = list.len();
                for item in items {
                    // Items that change are almost always the last few, so a search from the end finds them at once.
                    match list.iter().rposition(|known| known.id == item.id) {
                        Some(index) => {
                            list[index] = item;
                            from = from.min(index);
                        }
                        None => list.push(item),
                    }
                }
                tell(AgentChange::Items { device: device(), key, from: from as u32, items: list[from..].to_vec() });
            }
            AgentEvent::ThreadStarted { thread } => {
                self.put(id, thread.clone(), tell);
                if let Some(start) = self.start.take() {
                    let _ = start.started.send(Ok(thread));
                }
            }
            AgentEvent::Models { provider, models, capabilities, config_options } => {
                tell(AgentChange::Models { device: device(), provider, models, capabilities, config_options });
            }
            AgentEvent::Error { provider, id: thread, failure } => {
                let source = thread.map(|thread| key(&provider, &thread));
                let refusal = AgentRefusal::Failed { failure };
                let start = self.start.take_if(|start| start.source == source);
                if source.is_some() || start.is_none() {
                    tell(AgentChange::Refusal { device: device(), key: source, refusal: Some(refusal.clone()) });
                }
                if let Some(start) = start {
                    let _ = start.started.send(Err(refusal));
                }
            }
        }
    }

    /// Puts `thread` where the one it replaces was, or at the end.
    fn put(&mut self, id: &str, thread: AgentThread, tell: &dyn Fn(AgentChange)) {
        let threads = self.threads.get_or_insert_default();
        let index = threads.iter().position(|known| known.provider == thread.provider && known.id == thread.id);
        turned(id, &thread, index.map(|index| &threads[index].status), false, tell);
        let index = index.unwrap_or(threads.len());
        threads.splice(index..threads.len().min(index + 1), [thread.clone()]);
        tell(AgentChange::Thread { device: id.into(), index: index as u32, thread });
    }
}

/// Tells of a thread that turned to another state.
fn turned(id: &str, thread: &AgentThread, previous: Option<&AgentStatus>, first_listing: bool, tell: &dyn Fn(AgentChange)) {
    if previous.is_none_or(|previous| previous.state != thread.status.state) {
        let (thread, previous) = (thread.clone(), previous.cloned());
        tell(AgentChange::State { device: id.into(), thread, previous, first_listing });
    }
}

/// Lets this device in to one it knows, and never pairs: nobody is looking at a prompt, so a password the device asks
/// for ends the connection.
struct Known {
    keys: Vec<String>,
    asked: Mutex<Option<HostUser>>,
}

#[async_trait::async_trait]
impl Admitter for Known {
    fn knows_host(&self, key: String) -> bool {
        self.keys.contains(&key)
    }

    async fn ask(&self, prompt: PairingPrompt) -> PairingAnswer {
        if let PairingPrompt::Password { user, .. } = prompt {
            *self.asked.lock().unwrap_or_else(PoisonError::into_inner) = Some(user);
        }
        PairingAnswer::Cancel
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use pinnace_protocol::codec::{AgentSettings, ItemKind, ItemState, ThreadState};

    use super::*;

    fn thread(id: &str, state: ThreadState) -> AgentThread {
        AgentThread {
            provider: "codex".into(),
            id: id.into(),
            title: id.into(),
            cwd: None,
            updated_at: 1,
            app_path: None,
            read_only: false,
            settings: AgentSettings::default(),
            status: AgentStatus {
                state,
                current: None,
                text: None,
                requests: vec![],
                usage: None,
                goal: None,
                elsewhere: false,
                queued: vec![],
            },
            in_terminal: false,
            capabilities: vec![],
            config_options: vec![],
        }
    }

    fn item(id: &str, text: &str) -> AgentItem {
        AgentItem {
            id: id.into(),
            kind: ItemKind::Assistant,
            state: ItemState::Done,
            text: text.into(),
            detail: None,
            output: None,
            files: vec![],
            images: vec![],
            exit_code: None,
            todos: vec![],
        }
    }

    fn changes(device: &mut Device, event: AgentEvent) -> Vec<AgentChange> {
        let told = RefCell::default();
        device.take("mac", event, &|change| Vec::push(&mut told.borrow_mut(), change));
        told.into_inner()
    }

    fn update(reset: bool, items: Vec<AgentItem>) -> AgentEvent {
        AgentEvent::ThreadUpdate { thread: thread("a", ThreadState::Running), reset, items }
    }

    fn failed(id: Option<&str>) -> AgentEvent {
        AgentEvent::Error { provider: "codex".into(), id: id.map(Into::into), failure: Failure::Other { detail: "no".into() } }
    }

    #[test]
    fn a_first_listing_is_told_from_what_changes_after() {
        let mut device = Device::default();
        let listed = |state| AgentEvent::Threads { threads: vec![thread("a", state)] };
        let first = changes(&mut device, listed(ThreadState::Idle));
        assert!(matches!(&first[0], AgentChange::State { previous: None, first_listing: true, .. }));
        assert!(matches!(first.last(), Some(AgentChange::Threads { .. })));

        assert!(matches!(changes(&mut device, listed(ThreadState::Idle))[..], [AgentChange::Refusal { refusal: None, .. }]));

        let next = changes(&mut device, listed(ThreadState::Waiting));
        let AgentChange::State { previous: Some(previous), first_listing: false, .. } = &next[0] else { panic!("{next:?}") };
        assert_eq!(previous.state, ThreadState::Idle);
    }

    #[test]
    fn items_are_told_from_the_first_that_changed() {
        let mut device = Device::default();
        let told = |device: &mut Device, event| match changes(device, event).pop() {
            Some(AgentChange::Items { from, items, .. }) => (from, items.into_iter().map(|item| item.text).collect::<Vec<_>>()),
            other => panic!("{other:?}"),
        };
        assert_eq!(told(&mut device, update(true, vec![item("1", "one"), item("2", "two")])).0, 0);
        let changed = told(&mut device, update(false, vec![item("2", "TWO"), item("3", "three")]));
        assert_eq!(changed, (1, vec!["TWO".into(), "three".into()]));
        assert_eq!(told(&mut device, update(true, vec![])), (0, vec![]));
    }

    #[test]
    fn a_new_thread_goes_last_and_a_known_one_stays_in_place() {
        let mut device = Device::default();
        changes(&mut device, AgentEvent::Threads { threads: vec![thread("a", ThreadState::Idle), thread("b", ThreadState::Idle)] });
        for (id, wanted) in [("a", 0), ("c", 2)] {
            let told = changes(&mut device, AgentEvent::ThreadStarted { thread: thread(id, ThreadState::Running) });
            assert!(matches!(told.last(), Some(AgentChange::Thread { index, .. }) if *index == wanted));
        }
        assert_eq!(device.threads.unwrap().len(), 3);
    }

    #[test]
    fn a_failure_answers_only_the_start_it_is_about() {
        let mut device = Device::default();
        let start = |device: &mut Device, source: Option<&str>| {
            let (started, answer) = oneshot::channel();
            device.start = Some(Start { source: source.map(Into::into), started });
            answer
        };

        let mut forked = start(&mut device, Some("codex:a"));
        assert!(matches!(changes(&mut device, failed(None))[..], [AgentChange::Refusal { key: None, refusal: Some(_), .. }]));
        assert!(forked.try_recv().is_err());
        assert!(matches!(changes(&mut device, failed(Some("a")))[..], [AgentChange::Refusal { key: Some(_), .. }]));
        assert!(matches!(forked.try_recv(), Ok(Err(AgentRefusal::Failed { .. }))));

        // A new thread's failure is its caller's to show.
        let mut new = start(&mut device, None);
        assert!(changes(&mut device, failed(None)).is_empty());
        assert!(matches!(new.try_recv(), Ok(Err(AgentRefusal::Failed { .. }))));
    }
}
