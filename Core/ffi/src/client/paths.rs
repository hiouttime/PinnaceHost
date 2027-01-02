//! This device's ways to one host, which every session, status check and agent connects over: the host's saved addresses,
//! the Tailnet, and ways from afar that the mailboxes lead to. The core confirms each way by a handshake of its own, sends over
//! the best one confirmed, and moves the connections along when a better one is confirmed or the one in use stops answering
//! (`Host/Protocol/v1.md`, section 9). A connection never ends because the way to the host changed.
//!
//! What is here is the looking. The saved addresses and the Tailnet are looked at for every connection. Ways from afar are
//! looked for only while a connection asks, only after a quarter second, and only while nothing as good as a punched hole
//! has answered. For as long as that look goes on, the saved addresses and the Tailnet are looked at again and again, so
//! whichever finds the host first carries the connection.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use pinnace_core::transport::PORT;
use tokio::task::{JoinHandle, JoinSet};

use super::afar::{self, OnStage};
use super::mailbox::Mailbox;
use super::{AfarStage, ClientError, PathChoice, Route, rank};
use crate::{
    ActivePath, Connection, Identity, PathGroup, PathKind, RUNTIME, SavedAddress, Tailnet, UpdateStage, UpdateStream,
    on_runtime,
};

/// A look from afar waits this long first: a way nearby that answers in the meantime makes it unneeded.
const AFAR_AFTER: Duration = Duration::from_millis(250);
/// How long after a look at the saved addresses or on the Tailnet that found nothing the next one begins, while the look
/// from afar goes on.
const LOOK_AGAIN: Duration = Duration::from_secs(2);
/// How long a connection goes by a way worse than a punched hole before it looks for a better one, twice as long after
/// each look that found none, and at most this long.
const IMPROVE_AFTER: Duration = Duration::from_secs(10);
const IMPROVE_EVERY: Duration = Duration::from_secs(300);
/// How often a wait checks whether the looks it waits on are still under way.
const POLL: Duration = Duration::from_millis(200);

/// This device's ways to one host, and the looks that find them.
#[derive(uniffi::Object)]
pub struct HostPaths(Arc<Inner>);

/// Where a host is looked for.
#[derive(Clone, uniffi::Record)]
pub struct PathSources {
    #[uniffi(default = [])]
    pub addresses: Vec<SavedAddress>,
    #[uniffi(default = None)]
    pub tailscale: Option<TailscaleSource>,
    /// The mailboxes ICE offers go through, to a host known by the host key.
    #[uniffi(default = [])]
    pub mailboxes: Vec<Arc<Mailbox>>,
    /// Automatic tries every way. Punched and relayed try only from afar, with that kind of candidate. Tailnet tries only the Tailnet.
    pub choice: PathChoice,
}

#[derive(Clone, uniffi::Record)]
pub struct TailscaleSource {
    pub node: Arc<Tailnet>,
    /// The host's address on the tailnet, where one is saved.
    pub ip: Option<String>,
}

#[uniffi::export]
impl Tailnet {
    /// Whether `address` is a peer's on this tailnet, which the system's own sockets can't reach.
    pub fn owns_address(&self, address: SavedAddress) -> bool {
        address.port == PORT && self.node.has_peer_ip(&address.host)
    }

    /// This node as a way to a host, by its tailnet address where `addresses` has one, else by its key. `None` when there
    /// is neither a key nor an address to find it by.
    pub fn way_to(self: Arc<Self>, host_key: Option<String>, addresses: Vec<SavedAddress>) -> Option<TailscaleSource> {
        // Before it is connected the node knows no peers, so any of Tailscale's addresses may be one's.
        let connected = self.node.status().connected;
        let is_peer = |address: &SavedAddress| {
            if connected { self.owns_address(address.clone()) } else { address.is_on_tailnet() }
        };
        let ip = addresses.into_iter().find(is_peer).map(|address| address.host);
        (host_key.is_some() || ip.is_some()).then_some(TailscaleSource { node: self, ip })
    }
}

/// How far the look from afar has come, and through which channels: the mailboxes it uses, or the one that answered
/// once it is checking paths.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AfarProgress {
    pub stage: AfarStage,
    pub channels: Vec<String>,
}

struct Inner {
    group: Arc<PathGroup>,
    client_key: String,
    /// The key the host has to present; `None` while pairing, when any host will do.
    host_key: Option<String>,
    /// The start of the host's key, which tells one host's lines in the log from another's.
    name: String,
    state: Mutex<State>,
}

struct State {
    sources: PathSources,
    /// The last look at the saved addresses.
    near: Option<JoinHandle<()>>,
    /// The last look on the Tailnet.
    tailnet: Option<JoinHandle<()>>,
    /// The last look from afar.
    afar: Option<JoinHandle<()>>,
    /// The connections that want ways from afar looked for.
    holders: u32,
    stage: Option<(AfarStage, Vec<String>)>,
    /// How far each attempt of the last look from afar came.
    reached: HashMap<PathChoice, AfarStage>,
    /// The last look from afar found no mailbox that knows the host.
    unknown_afar: bool,
}

/// How a remote self-update of an approved host over the `v0` bootstrap stream ended.
#[derive(Debug, Clone, uniffi::Enum)]
pub enum HostUpdateOutcome {
    /// The host replaced its bundle, relaunched, and answered again (or stayed silent for ~15 s).
    Restarted,
    /// The host is already running the latest release.
    UpToDate,
    /// The host hasn't approved this device's key yet.
    Refused,
    /// Another device is using the host, so it won't restart now.
    Busy,
    /// Checking, downloading, verifying, or reaching the host failed.
    Failed { error: Option<ClientError> },
}

struct CloseUpdateOnDrop(Arc<UpdateStream>);

impl Drop for CloseUpdateOnDrop {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// Holds a look from afar for as long as it lives, so the connections waiting for one keep it going.
pub struct AfarHold(Arc<Inner>);

impl Drop for AfarHold {
    fn drop(&mut self) {
        self.0.release_afar();
    }
}

#[uniffi::export]
impl HostPaths {
    #[uniffi::constructor]
    pub fn new(identity: Arc<Identity>, host_key: Option<String>, sources: PathSources) -> Result<Arc<Self>, ClientError> {
        let group = PathGroup::new(identity.clone(), host_key.clone().map(|key| vec![key]))?;
        let name = host_key.as_deref().map_or_else(|| "pairing".to_owned(), |key| key.chars().take(6).collect());
        Ok(Arc::new(Self(Arc::new(Inner {
            group,
            client_key: identity.key(),
            host_key,
            name,
            state: Mutex::new(State {
                sources,
                near: None,
                tailnet: None,
                afar: None,
                holders: 0,
                stage: None,
                reached: HashMap::new(),
                unknown_afar: false,
            }),
        }))))
    }

    /// The key this device presents to hosts.
    pub fn client_key(&self) -> String {
        self.0.client_key.clone()
    }

    /// Where the host is looked for from the next look on.
    pub fn sources(&self) -> PathSources {
        self.0.state().sources.clone()
    }

    pub fn set_sources(&self, sources: PathSources) {
        self.0.state().sources = sources;
    }

    /// The way the connections go by now; a way to a saved address is named for its host, any other for the channel that
    /// found it. `None` before the host answered over any way.
    pub fn route(&self) -> Option<Route> {
        let label = self.0.group.active()?.label;
        let saved = self.0.state().sources.addresses.iter().find(|address| address.host == label).cloned();
        Some(match saved {
            Some(address) => Route::Address { address },
            None => Route::Channel { label },
        })
    }

    /// Looks for the host from afar as well, for up to `within_ms`, and gives the best kind of way it answered over; `None`
    /// when it answered over none. For testing whether a host can be reached, without a connection.
    pub async fn reach(&self, within_ms: u32) -> Option<PathKind> {
        on_runtime(async {
            let _hold = self.0.hold_afar();
            self.0.search(true);
            let deadline = Instant::now() + Duration::from_millis(u64::from(within_ms));
            while self.0.is_searching() && Instant::now() < deadline {
                tokio::time::sleep(POLL).await;
            }
            self.0.group.best()
        })
        .await
    }

    /// A connection to the host, once it answers over a way: the first found carries it, and it moves to better ones from
    /// there. Fails once every look has ended without one.
    pub async fn connect(&self, finds_afar: bool) -> Result<Arc<Connection>, ClientError> {
        on_runtime(async {
            let start = Instant::now();
            self.0.await_way(finds_afar).await?;
            let connection = self.0.group.connect().await.inspect_err(|error| {
                log::error!("{}: connecting failed in {} ms: {error}", self.0.name, start.elapsed().as_millis());
            })?;
            log::info!("{}: connected in {} ms", self.0.name, start.elapsed().as_millis());
            Ok(connection)
        })
        .await
    }

    /// Opens a `version = 0` bootstrap update stream to the host over the best confirmed way.
    pub async fn update(&self) -> Result<Arc<UpdateStream>, ClientError> {
        on_runtime(async {
            self.0.await_way(true).await?;
            Ok(self.0.group.update().await?)
        })
        .await
    }
}

/// What sessions, the relay and the diagnosis read of the paths, and the looks they ask for.
impl HostPaths {
    /// How far the look from afar has come, while one is under way.
    pub(super) fn afar_stage(&self) -> Option<AfarProgress> {
        self.0.state().stage.clone().map(|(stage, channels)| AfarProgress { stage, channels })
    }

    /// Updates an approved host over the `v0` bootstrap stream, telling `on_stage` each stage, and once it restarts,
    /// waits for it to answer again on the relay port.
    pub(super) async fn update_and_wait(&self, on_stage: impl Fn(UpdateStage) + Send + Sync) -> HostUpdateOutcome {
        on_runtime(async {
            let _hold = self.0.hold_afar();
            let stream = match self.0.await_way(true).await {
                Ok(()) => match self.0.group.update().await {
                    Ok(stream) => stream,
                    Err(error) => return HostUpdateOutcome::Failed { error: Some(ClientError::from(error)) },
                },
                Err(error) => return HostUpdateOutcome::Failed { error: Some(error) },
            };
            let guard = CloseUpdateOnDrop(Arc::clone(&stream));
            let mut saw_installing = false;
            let outcome = loop {
                match stream.next().await {
                    Ok(Some(stage)) => {
                        on_stage(stage);
                        match stage {
                            UpdateStage::Checking => {}
                            UpdateStage::Installing => saw_installing = true,
                            UpdateStage::Restarting => break HostUpdateOutcome::Restarted,
                            UpdateStage::UpToDate => break HostUpdateOutcome::UpToDate,
                            UpdateStage::Refused => break HostUpdateOutcome::Refused,
                            UpdateStage::Busy => break HostUpdateOutcome::Busy,
                            UpdateStage::Failed => break HostUpdateOutcome::Failed { error: None },
                        }
                    }
                    Ok(None) => {
                        break if saw_installing {
                            HostUpdateOutcome::Restarted
                        } else {
                            HostUpdateOutcome::Failed { error: None }
                        };
                    }
                    Err(error) => {
                        break if saw_installing {
                            HostUpdateOutcome::Restarted
                        } else {
                            HostUpdateOutcome::Failed { error: Some(ClientError::from(error)) }
                        };
                    }
                }
            };
            drop(guard);
            if !matches!(outcome, HostUpdateOutcome::Restarted) {
                return outcome;
            }
            on_stage(UpdateStage::Restarting);
            tokio::time::sleep(Duration::from_millis(1600)).await;
            for _ in 0..5 {
                self.0.look_anew();
                if self.reach(2000).await.is_some() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(600)).await;
            }
            outcome
        })
        .await
    }

    /// The phone's network changed: no way is known to reach the host from here, so it is looked for anew.
    pub(super) fn network_changed(&self) {
        pinnace_core::transport::network_changed();
        self.0.look_anew();
    }

    /// A connection ended because the host stopped answering: what was known of the ways is of before, so each is
    /// confirmed anew before another connection goes by it.
    pub(super) fn connection_dropped(&self) {
        self.0.group.reconfirm();
    }

    /// How far each attempt of the last look from afar came. One that isn't there wasn't made: no mailbox knew the host,
    /// or none gave servers of its kind.
    pub(super) fn afar_reached(&self) -> HashMap<PathChoice, AfarStage> {
        self.0.state().reached.clone()
    }

    pub(super) fn name(&self) -> &str {
        &self.0.name
    }

    pub(super) fn best(&self) -> Option<PathKind> {
        self.0.group.best()
    }

    pub(super) fn active(&self) -> Option<ActivePath> {
        self.0.group.active()
    }

    pub(super) fn search(&self, from_afar: bool) {
        self.0.search(from_afar);
    }

    /// `Inner::improve`, for as long as it is polled.
    pub(super) fn improve(&self, connection: Arc<Mailbox>) -> impl Future<Output = ()> + use<> {
        self.0.clone().improve(connection)
    }

    pub(super) fn hold_afar(&self) -> AfarHold {
        self.0.hold_afar()
    }
}

impl Inner {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Counts a connection that wants ways from afar looked for, until the returned hold is dropped.
    fn hold_afar(self: &Arc<Self>) -> AfarHold {
        self.state().holders += 1;
        AfarHold(self.clone())
    }

    /// A look from afar stops with the last connection that wanted it: left running, it would go on polling the mailboxes
    /// and punching for up to a minute after nobody waits for it.
    fn release_afar(&self) {
        let mut state = self.state();
        state.holders -= 1;
        if state.holders > 0 {
            return;
        }
        if let Some(afar) = state.afar.take() {
            afar.abort();
        }
        state.stage = None;
    }

    fn is_searching(&self) -> bool {
        let state = self.state();
        [&state.near, &state.tailnet, &state.afar].into_iter().any(under_way)
    }

    /// Whether a look at the saved addresses or on the Tailnet that found nothing is made again, answered when the next
    /// is due: `LOOK_AGAIN` later, for as long as the look from afar goes on without a way as good as a punched hole. A
    /// connection that waits keeps that look going, and the host may come into reach nearby before it is found from
    /// afar. Once that look has ended the answer is no at once, so none outlasts it by a pause.
    async fn looks_again(&self) -> bool {
        let wanted = || rank(self.group.best()) > rank(Some(PathKind::Punched)) && under_way(&self.state().afar);
        let due = Instant::now() + LOOK_AGAIN;
        while wanted() && Instant::now() < due {
            tokio::time::sleep(POLL).await;
        }
        wanted()
    }

    /// Looks for the host at its addresses and on the Tailnet, and from afar too when `from_afar`. A look already under way is
    /// left to finish. The Tailnet's is one of its own: an app's first look at the addresses begins before its node is up,
    /// and may go on for seconds after.
    fn search(self: &Arc<Self>, from_afar: bool) {
        self.look(&mut self.state(), from_afar);
    }

    fn look(self: &Arc<Self>, state: &mut State, from_afar: bool) {
        let _entered = RUNTIME.enter();
        let sources = state.sources.clone();
        if !under_way(&state.near) {
            log::info!("{}: looking nearby at {} addresses", self.name, sources.addresses.len());
            // `refresh` lets a way that carried nothing lately count again once the host answers over it.
            self.group.refresh();
            state.near = Some(tokio::spawn(look_near(self.clone())));
        }
        if let Some(tailscale) = sources.tailscale.clone()
            && sources.choice.includes(PathChoice::Tailnet)
            && !under_way(&state.tailnet)
        {
            log::info!("{}: looking on the Tailnet", self.name);
            state.tailnet = Some(tokio::spawn(look_on_tailnet(self.clone(), tailscale)));
        }
        if !from_afar || under_way(&state.afar) {
            return;
        }
        log::info!("{}: looking from afar", self.name);
        state.reached.clear();
        state.afar = Some(tokio::spawn(look_afar(self.clone(), sources)));
    }

    /// Takes out every way there is and looks for the host again. The looks begun before get nowhere, so they stop.
    fn look_anew(self: &Arc<Self>) {
        let mut state = self.state();
        [&state.near, &state.tailnet, &state.afar].into_iter().flatten().for_each(JoinHandle::abort);
        (state.near, state.tailnet, state.afar, state.stage) = (None, None, None, None);
        self.group.clear();
        let from_afar = state.holders > 0;
        self.look(&mut state, from_afar);
    }

    /// Waits until a way answers, or fails once every look has ended without one. Asked in half-second turns, so the end
    /// of the looks is noticed between them.
    async fn await_way(self: &Arc<Self>, finds_afar: bool) -> Result<(), ClientError> {
        let sources = self.state().sources.clone();
        if sources.addresses.is_empty()
            && sources.tailscale.is_none()
            && (self.host_key.is_none() || sources.mailboxes.is_empty())
        {
            return Err(ClientError::NoAddresses);
        }
        self.search(finds_afar);
        while !self.group.confirmed(500).await {
            if self.is_searching() || self.group.best().is_some() {
                continue;
            }
            log::error!("{}: no way answered", self.name);
            if self.group.refused_key() {
                return Err(ClientError::HostKeyChanged);
            }
            return Err(if self.state().unknown_afar { ClientError::NoRemoteAccess } else { ClientError::Unreachable });
        }
        Ok(())
    }

    /// Tries now and then for a way at least as good as a punched hole, by offers through `connection`, for as long as
    /// the one it goes by is worse. What kept a hole from being punched, a carrier's limits or a mailbox too slow for
    /// the NAT, may be gone by then; and the connection carries the answer in one round trip.
    async fn improve(self: Arc<Self>, connection: Arc<Mailbox>) {
        let mut wait = IMPROVE_AFTER;
        let mut looked = tokio::time::Instant::now();
        loop {
            tokio::time::sleep(IMPROVE_AFTER).await;
            if rank(self.group.best()) <= rank(Some(PathKind::Punched)) {
                // Once this way is lost, the next round looks, and the waits begin anew.
                wait = IMPROVE_AFTER;
                continue;
            }
            let choice = self.state().sources.choice;
            if looked.elapsed() < wait || under_way(&self.state().afar) || !choice.includes(PathChoice::Punched) {
                continue;
            }
            let Some(host_key) = &self.host_key else { return };
            log::info!("{}: looking for a better way through the connection", self.name);
            let mailboxes = [connection.clone()];
            afar::join(self.group.clone(), host_key, &self.client_key, &mailboxes, &[choice], Arc::new(|_, _, _| {})).await;
            looked = tokio::time::Instant::now();
            wait = (wait * 2).min(IMPROVE_EVERY);
        }
    }

    fn record_stage(&self, attempt: PathChoice, stage: AfarStage, channels: Vec<String>) {
        let mut state = self.state();
        state.reached.insert(attempt, stage);
        // Two attempts tell their stages at once; the card says the furthest.
        if state.stage.as_ref().is_none_or(|(current, _)| stage >= *current) {
            state.stage = Some((stage, channels));
        }
    }
}

fn under_way(look: &Option<JoinHandle<()>>) -> bool {
    look.as_ref().is_some_and(|look| !look.is_finished())
}

/// Looks at the host's saved addresses (for the automatic choice), then settles, and again while `looks_again`. One look
/// isn't enough: a way's handshake gives up after 8 seconds, and a host that was asleep, restarting or off the network
/// may answer only after that, while the look from afar waits up to a minute for a mailbox's answer.
async fn look_near(inner: Arc<Inner>) {
    loop {
        // As they are saved now: the app may have learnt where the host is since the last look.
        let sources = inner.state().sources.clone();
        // Drops the ways to addresses no longer saved.
        inner.group.keep_addresses(sources.addresses.clone());
        let mut looks = JoinSet::new();
        if sources.choice == PathChoice::Automatic {
            for address in sources.addresses {
                let group = inner.group.clone();
                looks.spawn(async move {
                    let _ = group.add_address(address.host, address.port).await;
                });
            }
        }
        looks.join_all().await;
        inner.group.settled().await;
        if !inner.looks_again().await {
            return;
        }
    }
}

/// Looks for the host on the Tailnet, and again while `looks_again`. One look isn't enough: an app that comes back after
/// a while finds the node's connections dead, and that look may end just before the node is connected again.
async fn look_on_tailnet(inner: Arc<Inner>, tailscale: TailscaleSource) {
    let look = || {
        let (group, host_key) = (inner.group.clone(), inner.host_key.clone());
        tailscale.node.join(group, host_key, tailscale.ip.clone(), "Tailscale".to_owned())
    };
    while !look().await && inner.looks_again().await {}
}

/// Looks for the host from afar: the mailboxes are asked for its ways in, and the first answer's path is joined.
async fn look_afar(inner: Arc<Inner>, sources: PathSources) {
    tokio::time::sleep(AFAR_AFTER).await;
    let best = rank(inner.group.best());
    // A hole is punched until something as good as one answers; a relay is asked for only while nothing answers at all.
    let punch = (sources.choice.includes(PathChoice::Punched) && best > rank(Some(PathKind::Punched)))
        .then_some(sources.choice);
    let relay = (sources.choice.includes(PathChoice::Relayed) && best == u8::MAX).then_some(PathChoice::Relayed);
    let attempts: Vec<PathChoice> = [punch, relay].into_iter().flatten().collect();
    let host_key = inner.host_key.as_ref().filter(|_| !attempts.is_empty() && !sources.mailboxes.is_empty());
    if let Some(host_key) = host_key {
        let stage_inner = inner.clone();
        let on_stage: OnStage =
            Arc::new(move |attempt, stage, channels| stage_inner.record_stage(attempt, stage, channels));
        let known =
            afar::join(inner.group.clone(), host_key, &inner.client_key, &sources.mailboxes, &attempts, on_stage).await;
        inner.state().unknown_afar = !known;
    }
    inner.state().stage = None;
}

#[cfg(test)]
mod tests {
    use super::super::mailbox::Exchange;
    use super::*;

    /// A node that never gets its netmap, so a look on its Tailnet finds nothing.
    async fn unconnected_node() -> Arc<Tailnet> {
        let state = format!(
            r#"{{"control_url":"http://127.0.0.1:9","hostname":"phone","machine_key_hex":"{0}","node_key_hex":"{0}",
            "nl_pub_hex":"{0}","backend_log_id":"","login_name":"","tailnet_name":"","ipv4":null,"ipv6":null,"host_peers":{{}}}}"#,
            pinnace_core::tailnet::generate_machine_key(),
        );
        Tailnet::resume(state).await.unwrap()
    }

    #[tokio::test]
    async fn a_node_not_connected_yet_takes_a_tailscale_address_for_a_peers() {
        let node = unconnected_node().await;
        let way = |key: Option<&str>, hosts: &[&str]| {
            let addresses = hosts.iter().map(|&host| SavedAddress { host: host.into(), port: PORT }).collect();
            node.clone().way_to(key.map(Into::into), addresses).map(|way| way.ip)
        };
        assert_eq!(way(None, &["studio.local", "100.64.0.10"]), Some(Some("100.64.0.10".into())));
        assert_eq!(way(Some("key"), &["studio.local"]), Some(None));
        assert_eq!(way(None, &["studio.local", "100.128.0.1"]), None);
    }

    /// An app looks at the addresses as it launches, before its node is up, and silent ones keep that look going.
    #[tokio::test]
    async fn the_tailnet_is_looked_at_while_an_earlier_look_at_the_addresses_goes_on() {
        let node = unconnected_node().await;
        let sources = PathSources { addresses: vec![], tailscale: None, mailboxes: vec![], choice: PathChoice::Automatic };
        let paths = HostPaths::new(Identity::generate().unwrap(), Some("host-key".into()), sources.clone()).unwrap();
        paths.0.state().near = Some(tokio::spawn(std::future::pending()));

        paths.0.search(false);
        assert!(paths.0.state().tailnet.is_none());
        paths.set_sources(PathSources { tailscale: Some(TailscaleSource { node, ip: None }), ..sources });
        paths.0.search(false);
        assert!(under_way(&paths.0.state().tailnet));
    }

    #[tokio::test]
    async fn the_tailnet_is_looked_at_again_while_the_look_from_afar_goes_on() {
        let tailscale = Some(TailscaleSource { node: unconnected_node().await, ip: None });
        let sources = PathSources { addresses: vec![], tailscale, mailboxes: vec![], choice: PathChoice::Automatic };
        let [waiting, alone] = [(); 2]
            .map(|()| HostPaths::new(Identity::generate().unwrap(), Some("host-key".into()), sources.clone()).unwrap());
        waiting.0.state().afar = Some(tokio::spawn(std::future::pending()));
        waiting.0.search(false);
        alone.0.search(false);
        // A look gives up on the netmap after 6 seconds.
        tokio::time::sleep(Duration::from_secs(7)).await;
        assert!(under_way(&waiting.0.state().tailnet));
        assert!(!under_way(&alone.0.state().tailnet));
    }

    #[tokio::test]
    async fn the_addresses_are_looked_at_again_while_the_look_from_afar_goes_on() {
        // Nothing answers there.
        let addresses = vec![SavedAddress { host: "127.0.0.1".into(), port: 9 }];
        let sources = PathSources { addresses, tailscale: None, mailboxes: vec![], choice: PathChoice::Automatic };
        let [waiting, alone] = [(); 2]
            .map(|()| HostPaths::new(Identity::generate().unwrap(), Some("host-key".into()), sources.clone()).unwrap());
        waiting.0.state().afar = Some(tokio::spawn(std::future::pending()));
        waiting.0.search(false);
        alone.0.search(false);
        // A way's handshake gives up after 8 seconds, and the next look begins 2 seconds later: its handshake is under
        // way from the 10th second to the 18th.
        tokio::time::sleep(Duration::from_secs(12)).await;
        let soon = Duration::from_millis(100);
        assert!(tokio::time::timeout(soon, waiting.0.group.settled()).await.is_err());
        assert!(tokio::time::timeout(soon, alone.0.group.settled()).await.is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn rounds_that_look_for_nothing_do_not_put_off_the_next_look() {
        let sources = PathSources { addresses: vec![], tailscale: None, mailboxes: vec![], choice: PathChoice::Tailnet };
        let paths = HostPaths::new(Identity::generate().unwrap(), None, sources.clone()).unwrap();
        // Without the host's key it ends where it would look.
        let improving = tokio::spawn(paths.0.clone().improve(Mailbox::connection(Exchange::new(|_| {}))));
        tokio::time::sleep(10 * IMPROVE_EVERY).await;
        assert!(!improving.is_finished());
        paths.set_sources(PathSources { choice: PathChoice::Automatic, ..sources });
        tokio::time::timeout(IMPROVE_AFTER + Duration::from_secs(1), improving).await.unwrap().unwrap();
    }
}
