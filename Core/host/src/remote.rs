//! Reaching a host from afar (section 11), over Tailscale or through the person's own Cloudflare account. Tailscale is the
//! core's own userspace node, which takes no VPN slot: signed in once in the browser, resumed at every start. What a
//! phone on the same tailnet sends to port 5988 reaches the listener like any other datagram, and is let in as on the
//! network. The node's state and machine key, and the Cloudflare sign-in, are kept in the host's `Vault`.
//!
//! No browser is opened here. The address of a sign-in page is there to read for as long as the person is to sign in at
//! it, and the host's panel or app shows it.
//!
//! The Vault has no delete, so forgetting a saved file writes it empty, and an empty file reads as nothing saved.

use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use pinnace_core::cloudflare::{RedirectPage, Responder};
use pinnace_core::tailnet::{self, LoginSession, Problem, TailnetNode, TailnetStatus};
use pinnace_core::transport::Answerer;
use pinnace_protocol::cloudflare::{
    CloudflareError, CloudflareRemote, CloudflareUsage, RemoteAccessHost, RemoteListing, RemotePhase,
};
use tokio::task::AbortHandle;

use crate::{Common, Connections, Service, Trust, Vault};

const TAILNET_STATE_FILE: &str = "tailnet.bin";
const MACHINE_FILE: &str = "tailnet-machine.bin";
const CLOUDFLARE_FILE: &str = "cloudflare.bin";

/// How long what the account used of its plan stands before it is read again: Cloudflare's counts run minutes behind.
const USAGE_AGE: Duration = Duration::from_secs(60);

/// What a host brings to its remote access, the parts that differ by platform.
pub trait Surroundings: Send + Sync {
    /// The computer's name: the Tailscale node's hostname, and what the Cloudflare mailbox lists the host as.
    fn name(&self) -> String;
    /// The kind of host, for the name of its Cloudflare TURN key: "Mac", "PC" or "Android".
    fn kind(&self) -> &'static str;
    /// Where phones on the host's own network reach it, the most preferred first.
    fn addresses(&self) -> Vec<String>;
    /// Called when a browser sign-in page is ready; desktop hosts open it directly, while mobile hosts show the URL.
    fn open_page(&self, _url: &str) {}
}

/// Where Tailscale stands, for the host's panel.
#[derive(Clone, Debug)]
pub enum TailnetPhase {
    /// Signed out, with what went wrong if the person didn't ask for it.
    Off { problem: Option<Problem> },
    /// Signing in. `page` is where the person does so: none until the server gave it, and none again once they did.
    SigningIn { page: Option<String> },
    On(TailnetStatus),
}

pub struct TailnetAccess {
    state: Mutex<TailnetState>,
    answerer: Option<Answerer>,
    surroundings: Arc<dyn Surroundings>,
    vault: Arc<dyn Vault>,
}

struct TailnetState {
    phase: TailnetPhase,
    node: Option<Arc<TailnetNode>>,
    /// The task that signs in or resumes, then follows the node. Only its word counts: one stopped or replaced runs on
    /// until it next waits.
    task: Option<AbortHandle>,
}

impl TailnetAccess {
    /// Attaches to `answerer`, when the host listens, and resumes the node signed in before, if any.
    pub fn start(
        answerer: Option<Answerer>,
        surroundings: Arc<dyn Surroundings>,
        vault: Arc<dyn Vault>,
    ) -> Arc<Self> {
        let off = TailnetPhase::Off { problem: None };
        let saved = vault.read(TAILNET_STATE_FILE).and_then(|bytes| String::from_utf8(bytes).ok());
        let state = Mutex::new(TailnetState { phase: off.clone(), node: None, task: None });
        let access = Arc::new(TailnetAccess { state, answerer, surroundings, vault });
        if let Some(saved) = saved.filter(|saved| !saved.is_empty()) {
            let resuming = Arc::clone(&access);
            access.begin(off, async move { resuming.run(saved).await });
        }
        access
    }

    pub fn phase(&self) -> TailnetPhase {
        locked(&self.state).phase.clone()
    }

    /// Signs in to Tailscale, or at the control server given, with `auth_key` or else at the page the phase then has,
    /// and starts the node. Does nothing unless signed out.
    pub fn sign_in(self: &Arc<Self>, server: Option<String>, auth_key: Option<String>) {
        if !matches!(self.phase(), TailnetPhase::Off { .. }) {
            return;
        }
        let access = Arc::clone(self);
        self.begin(TailnetPhase::SigningIn { page: None }, async move {
            let authorized = access.authorize(server, auth_key).await?;
            access.update(|state| {
                state.phase = TailnetPhase::SigningIn { page: None };
                access.save(&authorized);
            });
            access.run(authorized).await
        });
    }

    /// Stops a sign-in under way, or signs the node out of the tailnet and forgets it.
    pub fn sign_out(&self) {
        let mut state = locked(&self.state);
        if let Some(task) = state.task.take() {
            task.abort();
        }
        state.phase = TailnetPhase::Off { problem: None };
        self.save("");
        if let Some(node) = state.node.take() {
            tokio::spawn(async move {
                node.logout().await;
                node.close();
            });
            log::info!("Signed out of Tailscale");
        }
    }

    /// Does `work` from here on, in place of what ran before. When it fails, Tailscale is off, and `phase` says why.
    fn begin(
        self: &Arc<Self>,
        phase: TailnetPhase,
        work: impl Future<Output = Result<(), tailnet::Error>> + Send + 'static,
    ) {
        let access = Arc::clone(self);
        // Held until the task is in its place, so its first word counts too.
        let mut state = locked(&self.state);
        let task = tokio::spawn(async move {
            let Err(error) = work.await else { return };
            log::warn!("Tailscale is off: {error}");
            access.update(|state| {
                state.phase = TailnetPhase::Off { problem: Some(access.off_for(error)) };
            });
        });
        if let Some(previous) = state.task.replace(task.abort_handle()) {
            previous.abort();
        }
        state.phase = phase;
    }

    /// Tailscale's own problem with this node, which leaves nothing to resume, or any other error as the core words it.
    fn off_for(&self, error: tailnet::Error) -> Problem {
        let problem = match error {
            tailnet::Error::Auth(problem) => problem,
            tailnet::Error::State(detail) => Problem::BadState { detail },
            other => return Problem::Other { detail: other.to_string() },
        };
        self.save("");
        problem
    }

    /// Changes the state for the task that runs this, if it is still the one there.
    fn update(&self, change: impl FnOnce(&mut TailnetState)) {
        let mut state = locked(&self.state);
        if state.task.as_ref().is_some_and(|task| task.id() == tokio::task::id()) {
            change(&mut state);
        }
    }

    /// The state to start the node from, once the server let it in.
    async fn authorize(&self, server: Option<String>, auth_key: Option<String>) -> Result<String, tailnet::Error> {
        let name = self.surroundings.name();
        let machine_key = self.machine_key();
        if let Some(auth_key) = auth_key {
            return tailnet::login_with_auth_key(server.as_deref(), &name, &auth_key, &machine_key).await;
        }
        let login = LoginSession::start(server.as_deref(), &name, &machine_key).await?;
        let page = login.auth_url().to_owned();
        // A server that knows the node may let it in without a page.
        if !page.is_empty() {
            // The host opens what it is given, so only a web page goes on to it. A server of one's own may be on http.
            if !page.starts_with("https://") && !page.starts_with("http://") {
                return Err(tailnet::Error::Auth(Problem::NoLoginLink));
            }
            self.surroundings.open_page(&page);
            self.update(|state| state.phase = TailnetPhase::SigningIn { page: Some(page) });
        }
        login.wait_authorized().await
    }

    /// Starts the node from `saved`, attaches it to the listener and follows its status until it closes, saving its
    /// state again whenever that changes.
    async fn run(&self, mut saved: String) -> Result<(), tailnet::Error> {
        let node = TailnetNode::resume(&saved).await?;
        if let Some(answerer) = &self.answerer {
            node.attach_listener(answerer);
        }
        let mut status_rx = node.subscribe_status();
        let mut closed = node.subscribe_closed();
        self.update(|state| {
            state.phase = TailnetPhase::On(node.status());
            state.node = Some(Arc::clone(&node));
        });
        log::info!("On Tailscale as {}", node.status().ipv4);
        loop {
            let status = tokio::select! {
                res = status_rx.changed() => match res {
                    Ok(()) => status_rx.borrow_and_update().clone(),
                    Err(_) => break,
                },
                _ = closed.wait_for(|c| *c) => break,
            };
            let snapshot = node.state_json();
            self.update(|state| {
                state.phase = TailnetPhase::On(status);
                if !snapshot.is_empty() && snapshot != saved {
                    self.save(&snapshot);
                    saved = snapshot;
                }
            });
        }
        Ok(())
    }

    /// Keeps the node's state for the next start, or forgets it when empty.
    fn save(&self, node: &str) {
        if let Err(error) = self.vault.write(TAILNET_STATE_FILE, node.as_bytes()) {
            log::error!("Couldn't save the Tailscale node: {error}");
        }
    }

    /// This host's machine key on the tailnet, made the first time.
    fn machine_key(&self) -> String {
        let saved = self.vault.read(MACHINE_FILE).and_then(|bytes| String::from_utf8(bytes).ok());
        if let Some(key) = saved.filter(|key| !key.is_empty()) {
            return key;
        }
        let key = tailnet::generate_machine_key();
        if let Err(error) = self.vault.write(MACHINE_FILE, key.as_bytes()) {
            log::error!("Couldn't save the Tailscale machine key: {error}");
        }
        key
    }
}

/// The Cloudflare side of a host's remote access: the core's part, and what a host shows of a sign-in besides.
pub struct CloudflareAccess {
    pub remote: Arc<CloudflareRemote>,
    shown: Arc<Mutex<Shown>>,
}

/// What there is to show of one sign-in, from its page to what the account used.
#[derive(Default)]
struct Shown {
    page: Option<String>,
    usage: Option<Result<CloudflareUsage, CloudflareError>>,
    usage_asked: Option<Instant>,
}

impl CloudflareAccess {
    /// Signed in when a sign-in was saved before. None without a Cloudflare OAuth client of the build's own, as an
    /// open-source build has none, or without a listener to answer into.
    pub fn start(
        client_id: Option<String>,
        common: &Common,
        page: RedirectPage,
        answerer: Option<Answerer>,
        surroundings: Arc<dyn Surroundings>,
        vault: Arc<dyn Vault>,
    ) -> Option<Arc<Self>> {
        let client_id = client_id.map(|id| id.trim().to_owned()).filter(|id| !id.is_empty())?;
        let responder = Responder::new(answerer?);
        let saved = vault.read(CLOUDFLARE_FILE).filter(|bytes| !bytes.is_empty());
        let kind = surroundings.kind().to_owned();
        let shown = Arc::<Mutex<Shown>>::default();
        let host = Arc::new(HostSide {
            trust: Arc::clone(&common.trust),
            connections: Arc::clone(&common.connections),
            surroundings,
            vault,
            shown: Arc::clone(&shown),
        });
        let remote = CloudflareRemote::new(client_id, common.key.clone(), kind, page, responder, host, saved);
        Some(Arc::new(CloudflareAccess { remote, shown }))
    }

    /// Signs in at the `page` there then is, and sets remote access up in the account.
    pub fn turn_on(&self) {
        // Of a sign-in before this one nothing is left to show, least of all its page.
        if matches!(self.remote.phase(), RemotePhase::Off | RemotePhase::Confirming) {
            *locked(&self.shown) = Shown::default();
        }
        Arc::clone(&self.remote).turn_on();
    }

    /// Where the person signs in, for as long as that is waited for.
    pub fn page(&self) -> Option<String> {
        locked(&self.shown).page.clone().filter(|_| self.remote.phase() == RemotePhase::SigningIn)
    }

    /// What the account used of its plan, as last read: none before that.
    pub fn usage(&self) -> Option<Result<CloudflareUsage, CloudflareError>> {
        locked(&self.shown).usage.clone()
    }

    /// Reads what the account used of its plan while on, unless that was asked a moment ago.
    pub fn read_usage(self: &Arc<Self>) {
        let mut shown = locked(&self.shown);
        let fresh = shown.usage_asked.is_some_and(|asked| asked.elapsed() < USAGE_AGE);
        if fresh || !matches!(self.remote.phase(), RemotePhase::On { .. }) {
            return;
        }
        shown.usage_asked = Some(Instant::now());
        let access = Arc::clone(self);
        tokio::spawn(async move {
            let usage = access.remote.usage().await;
            locked(&access.shown).usage = Some(usage);
        });
    }
}

/// The host's side of its Cloudflare remote access: where the sign-in is kept and its page shown, what the host lists
/// itself as, and whether a phone is let in.
struct HostSide {
    trust: Arc<Trust>,
    connections: Arc<Connections>,
    surroundings: Arc<dyn Surroundings>,
    vault: Arc<dyn Vault>,
    shown: Arc<Mutex<Shown>>,
}

#[async_trait::async_trait]
impl RemoteAccessHost for HostSide {
    /// The panel looks again on its own while it shows.
    fn changed(&self) {}

    fn open_sign_in(&self, url: String) {
        if url.starts_with("https://") {
            self.surroundings.open_page(&url);
        }
        locked(&self.shown).page = Some(url);
    }

    /// Three of the host's addresses at most, as a phone keeps them.
    fn listing(&self) -> RemoteListing {
        let mut addresses = self.surroundings.addresses();
        addresses.truncate(3);
        RemoteListing { name: self.surroundings.name(), addresses }
    }

    async fn in_session(&self) -> bool {
        self.connections.in_session()
    }

    fn asked(&self, key: &str) {
        self.trust.seen_on(key, Service::Cloudflare);
    }

    fn save(&self, saved: Option<Vec<u8>>) {
        if let Err(error) = self.vault.write(CLOUDFLARE_FILE, &saved.unwrap_or_default()) {
            log::error!("Couldn't save the Cloudflare sign-in: {error}");
        }
    }
}

fn locked<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    /// Nothing listens there, so a sign-in fails as soon as it is tried.
    const NO_SERVER: &str = "http://127.0.0.1:1";

    #[derive(Default)]
    struct Memory(Mutex<HashMap<String, Vec<u8>>>);

    impl Vault for Memory {
        fn read(&self, name: &str) -> Option<Vec<u8>> {
            locked(&self.0).get(name).cloned()
        }

        fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
            locked(&self.0).insert(name.to_owned(), bytes.to_vec());
            Ok(())
        }
    }

    struct Nowhere;

    impl Surroundings for Nowhere {
        fn name(&self) -> String {
            "Host".into()
        }

        fn kind(&self) -> &'static str {
            "PC"
        }

        fn addresses(&self) -> Vec<String> {
            Vec::new()
        }
    }

    async fn once_settled(access: &TailnetAccess) -> TailnetPhase {
        while locked(&access.state).task.as_ref().is_some_and(|task| !task.is_finished()) {
            tokio::task::yield_now().await;
        }
        access.phase()
    }

    #[tokio::test]
    async fn a_sign_in_that_fails_says_why() {
        let access = TailnetAccess::start(None, Arc::new(Nowhere), Arc::new(Memory::default()));
        access.sign_in(Some(NO_SERVER.into()), None);
        assert!(matches!(access.phase(), TailnetPhase::SigningIn { page: None }));
        assert!(matches!(once_settled(&access).await, TailnetPhase::Off { problem: Some(Problem::Other { .. }) }));
    }

    #[tokio::test]
    async fn a_node_that_does_not_read_is_forgotten() {
        let vault = Arc::new(Memory::default());
        vault.write(TAILNET_STATE_FILE, b"{}").unwrap();
        let access = TailnetAccess::start(None, Arc::new(Nowhere), vault.clone());
        assert!(matches!(once_settled(&access).await, TailnetPhase::Off { problem: Some(Problem::BadState { .. }) }));
        assert_eq!(vault.read(TAILNET_STATE_FILE).unwrap(), b"");
    }

    /// A task runs on until it next waits, so one stopped may still fail, or sign in.
    #[tokio::test]
    async fn a_sign_in_that_was_stopped_has_no_say() {
        let access = TailnetAccess::start(None, Arc::new(Nowhere), Arc::new(Memory::default()));
        let (stopping, stopped) = (Arc::clone(&access), Arc::new(tokio::sync::Notify::new()));
        let done = Arc::clone(&stopped);
        access.begin(TailnetPhase::SigningIn { page: None }, async move {
            stopping.sign_out();
            stopping.update(|state| state.phase = TailnetPhase::SigningIn { page: Some("https://example.com".into()) });
            done.notify_one();
            Err(tailnet::Error::Closed)
        });
        stopped.notified().await;
        assert!(matches!(access.phase(), TailnetPhase::Off { problem: None }));
    }
}
