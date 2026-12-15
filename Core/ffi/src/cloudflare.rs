//! Connecting from afar through the person's own Cloudflare account (section 11), for the apps and the hosts written in
//! Rust: a host's remote access, run here from the sign-in to the answers (`CloudflareRemote`), the responder every
//! signaling channel answers offers through (`SignalResponder`), and a phone's sign-in and its side of the mailbox
//! (`CloudflareSession`). All of it is `pinnace_core::cloudflare`'s; this is what the apps see of it.

use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use pinnace_core::cloudflare::{
    self, AccountHost, Answering, Ice, IceServerEntry, Mailbox, OAuth, Outcome, PendingSignIn, RedirectPage, Remote,
    RemoteAccount, RemoteEvent, Responder, Session, SignalBody, SignalMapping, Tokens, Usage,
};
use pinnace_core::transport;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::{AnswerOutcome, IceAgent, Listener, PinnaceError, RUNTIME, on_runtime, spawn};

#[uniffi::remote(Record)]
pub struct IceServerEntry {
    pub urls: Vec<String>,
    pub username: Option<String>,
    pub credential: Option<String>,
}

#[uniffi::remote(Enum)]
pub enum SignalMapping {
    Independent,
    Dependent,
    Unknown,
}

#[uniffi::remote(Record)]
pub struct RedirectPage {
    pub language: String,
    pub signed_in_title: String,
    pub signed_in_detail: String,
    pub not_signed_in_title: String,
    pub not_signed_in_detail: String,
}

#[uniffi::remote(Record)]
pub struct Ice {
    pub attempt: String,
    pub ufrag: String,
    pub pwd: String,
    pub candidates: Vec<String>,
    pub nat: SignalMapping,
}

/// The public STUN servers as one entry, which every attempt maps the NAT with.
#[uniffi::export]
pub fn stun_entry() -> IceServerEntry {
    cloudflare::stun_entry()
}

/// `entries` with every STUN URL once, in one entry, then each TURN entry with its sign-in.
#[uniffi::export]
pub fn merged_ice_servers(entries: Vec<IceServerEntry>) -> Vec<IceServerEntry> {
    cloudflare::merged(&entries)
}

/// What went wrong with Cloudflare. The apps word it for the person; `reason` and `detail` are Cloudflare's own words
/// or the English of the log.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, uniffi::Error)]
pub enum CloudflareError {
    #[error("Cloudflare refused: {reason}")]
    Denied { reason: String },
    #[error("Unexpected reply from Cloudflare: {detail}")]
    Malformed { detail: String },
    #[error("Cloudflare gave no refresh token")]
    NoRefreshToken,
    /// The sign-in can't be refreshed any more, as once it was revoked: the person has to sign in again.
    #[error("The Cloudflare sign-in expired: {reason}")]
    SignInExpired { reason: String },
    #[error("The Cloudflare sign-in sees no account")]
    NoAccount,
    #[error("Couldn't reach Cloudflare: {detail}")]
    Network { detail: String },
}

impl From<cloudflare::Error> for CloudflareError {
    fn from(error: cloudflare::Error) -> Self {
        match error {
            cloudflare::Error::Denied(reason) => CloudflareError::Denied { reason },
            cloudflare::Error::Malformed(detail) => CloudflareError::Malformed { detail },
            cloudflare::Error::NoRefreshToken => CloudflareError::NoRefreshToken,
            cloudflare::Error::SignInExpired(reason) => CloudflareError::SignInExpired { reason },
            cloudflare::Error::NoAccount => CloudflareError::NoAccount,
            cloudflare::Error::Network(detail) => CloudflareError::Network { detail },
        }
    }
}

/// What the account used of what its plan includes: D1 rows today and this month, and the bytes TURN sent this month.
/// Counts run a few minutes behind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct CloudflareUsage {
    pub rows_read_today: u64,
    pub rows_written_today: u64,
    pub rows_read_this_month: u64,
    pub rows_written_this_month: u64,
    pub turn_egress_this_month: u64,
}

impl From<Usage> for CloudflareUsage {
    fn from(usage: Usage) -> Self {
        CloudflareUsage {
            rows_read_today: usage.rows_read_today,
            rows_written_today: usage.rows_written_today,
            rows_read_this_month: usage.rows_read_this_month,
            rows_written_this_month: usage.rows_written_this_month,
            turn_egress_this_month: usage.turn_egress_this_month,
        }
    }
}

/// Hands an answered attempt's agent to the host's listener, as `Listener.answer` does; nil when the listener is gone.
#[uniffi::export(with_foreign)]
#[async_trait::async_trait]
pub trait AttemptAnswerer: Send + Sync {
    async fn answer(&self, agent: Arc<IceAgent>, ufrag: String, pwd: String) -> Option<Arc<AnswerOutcome>>;
}

/// Sends the answer to an offer back through the channel the offer came by.
#[uniffi::export(with_foreign)]
#[async_trait::async_trait]
pub trait AnswerSender: Send + Sync {
    async fn send(&self, answer: Ice) -> Result<(), PinnaceError>;
}

/// Answers offers the same way whatever channel brings them, the first delivery of an attempt only (see
/// `pinnace_core::cloudflare::Responder`). One per host, shared by its channels and its `CloudflareRemote`.
#[derive(uniffi::Object)]
pub struct SignalResponder {
    responder: Arc<Responder>,
}

struct ForeignAnswering(Arc<dyn AttemptAnswerer>);

impl Answering for ForeignAnswering {
    fn answer(
        &self,
        agent: transport::IceAgent,
        ufrag: String,
        pwd: String,
    ) -> Pin<Box<dyn Future<Output = Option<Outcome>> + Send + '_>> {
        Box::pin(async move {
            let agent = Arc::new(IceAgent {
                agent: tokio::sync::Mutex::new(Some(agent)),
                cancelled: watch::Sender::new(false),
            });
            let outcome = self.0.answer(agent, ufrag, pwd).await?;
            outcome.outcome.lock().await.take()
        })
    }
}

impl SignalResponder {
    /// For a host written in Rust: answers into `listener`.
    pub fn with_listener(listener: &Listener) -> Arc<Self> {
        Arc::new(SignalResponder { responder: Responder::new(listener.answerer()) })
    }
}

#[uniffi::export]
impl SignalResponder {
    #[uniffi::constructor]
    pub fn new(answerer: Arc<dyn AttemptAnswerer>) -> Arc<Self> {
        Arc::new(SignalResponder { responder: Responder::new(ForeignAnswering(answerer)) })
    }

    /// Answers `offer` from `phone`, which came by the channel named `via`, in the background, sending the answer with
    /// `sender`. Empty offers and later deliveries of the same attempt are ignored.
    pub fn answer(&self, offer: Ice, phone: String, via: String, sender: Arc<dyn AnswerSender>) {
        let _entered = RUNTIME.enter();
        self.responder.answer(offer, phone, via, move |answer| async move {
            sender.send(answer).await.map_err(|error| cloudflare::Error::Network(error.to_string()))
        });
    }
}

/// Where a host's remote access stands.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum RemotePhase {
    Off,
    /// Showing what turning it on makes in the account, for the person to agree to.
    Confirming,
    /// The browser is open on Cloudflare's sign-in page.
    SigningIn,
    SettingUp,
    On { account_name: String },
    TurningOff,
}

/// What went wrong last, by the step it went wrong in.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum RemoteFailure {
    TurnOn { error: CloudflareError },
    TearDown { error: CloudflareError },
    /// Reading the mailbox or listing the host in it; the next round tries again.
    Check { error: CloudflareError },
    /// The sign-in expired, which turned remote access off.
    Stopped { error: CloudflareError },
}

/// What a host lists itself as in the mailbox: its name and at most three addresses where phones on its own network
/// reach it.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct RemoteListing {
    pub name: String,
    pub addresses: Vec<String>,
}

/// The host's side of its remote access.
#[uniffi::export(with_foreign)]
#[async_trait::async_trait]
pub trait RemoteAccessHost: Send + Sync {
    /// The phase or the failure changed.
    fn changed(&self);
    /// Opens Cloudflare's sign-in page in the person's browser.
    fn open_sign_in(&self, url: String);
    fn listing(&self) -> RemoteListing;
    /// Whether a phone is connected, when the mailbox is read less often.
    async fn in_session(&self) -> bool;
    /// Keeps what `CloudflareRemote` was made with, sealed to the person, or forgets it with nil.
    fn save(&self, saved: Option<Vec<u8>>);
}

/// The sign-in and what it made in the account, as `RemoteAccessHost.save` keeps them.
#[derive(Serialize, Deserialize)]
struct SavedRemote {
    tokens: Tokens,
    account: RemoteAccount,
}

struct RemoteState {
    phase: RemotePhase,
    failure: Option<RemoteFailure>,
    session: Option<Arc<Session>>,
    /// The sign-in as last refreshed, which `RemoteAccessHost.save` keeps with the account.
    tokens: Option<Tokens>,
    account: Option<RemoteAccount>,
    work: Option<JoinHandle<()>>,
    polling: Option<JoinHandle<()>>,
}

/// A host's remote access through Cloudflare: signed in once in the browser, which makes the mailbox (a D1 database)
/// and a TURN key there, then a loop that lists the host in the mailbox and answers the phones asking to connect
/// through it, until it is turned off or the sign-in expires.
#[derive(uniffi::Object)]
pub struct CloudflareRemote {
    oauth: OAuth,
    device_key: String,
    /// What the host's TURN key is named for, "Mac" or "PC".
    kind: String,
    page: RedirectPage,
    responder: Arc<Responder>,
    host: Arc<dyn RemoteAccessHost>,
    relist: Arc<AtomicBool>,
    state: Mutex<RemoteState>,
}

#[uniffi::export]
impl CloudflareRemote {
    /// Resumes the sign-in in `saved`, if it can be read. A sign-in ends on `page`, in the host's words.
    #[uniffi::constructor]
    pub fn new(
        client_id: String,
        device_key: String,
        kind: String,
        page: RedirectPage,
        responder: Arc<SignalResponder>,
        host: Arc<dyn RemoteAccessHost>,
        saved: Option<Vec<u8>>,
    ) -> Arc<Self> {
        let remote = Arc::new(CloudflareRemote {
            oauth: OAuth::new(client_id),
            device_key,
            kind,
            page,
            responder: Arc::clone(&responder.responder),
            host,
            relist: Arc::default(),
            state: Mutex::new(RemoteState {
                phase: RemotePhase::Off,
                failure: None,
                session: None,
                tokens: None,
                account: None,
                work: None,
                polling: None,
            }),
        });
        if let Some(saved) = saved.and_then(|bytes| serde_json::from_slice::<SavedRemote>(&bytes).ok()) {
            remote.lock().account = Some(saved.account.clone());
            let session = remote.make_session(saved.tokens);
            remote.run(saved.account, session);
        }
        remote
    }

    pub fn phase(&self) -> RemotePhase {
        self.lock().phase.clone()
    }

    pub fn failure(&self) -> Option<RemoteFailure> {
        self.lock().failure.clone()
    }

    /// Shows what turning it on makes in the account.
    pub fn confirm(&self) {
        self.update(|state| {
            if state.phase == RemotePhase::Off {
                state.failure = None;
                state.phase = RemotePhase::Confirming;
            }
        });
    }

    /// Goes back from the confirmation, or stops a sign-in under way.
    pub fn cancel(&self) {
        self.update(|state| {
            if matches!(state.phase, RemotePhase::Confirming | RemotePhase::SigningIn) {
                if let Some(work) = state.work.take() {
                    work.abort();
                }
                state.phase = RemotePhase::Off;
            }
        });
    }

    /// Signs in in the browser, then finds or makes the mailbox and the host's TURN key, and starts answering.
    pub fn turn_on(self: Arc<Self>) {
        let mut state = self.lock();
        if !matches!(state.phase, RemotePhase::Off | RemotePhase::Confirming) {
            return;
        }
        state.phase = RemotePhase::SigningIn;
        state.failure = None;
        let remote = Arc::clone(&self);
        state.work = Some(spawn(async move {
            let turned_on = async {
                let tokens =
                    remote.oauth.sign_in(remote.page.clone(), |url| remote.host.open_sign_in(url.to_owned())).await?;
                remote.update(|state| state.phase = RemotePhase::SettingUp);
                let session = remote.make_session(tokens);
                let name = RemoteAccount::turn_key_name(&remote.kind, &remote.device_key);
                let account = RemoteAccount::set_up(&session.api().await?, &name).await?;
                log::info!("Remote access on in account {}, database {}", account.account.id, account.database.uuid);
                Ok::<_, cloudflare::Error>((account, session))
            }
            .await;
            remote.lock().work = None;
            match turned_on {
                Ok((account, session)) => {
                    remote.lock().account = Some(account.clone());
                    remote.save();
                    remote.run(account, session);
                }
                Err(error) => {
                    log::warn!("Turning remote access on failed: {error}");
                    remote.forget();
                    remote.update(|state| {
                        state.failure = Some(RemoteFailure::TurnOn { error: error.into() });
                        state.phase = RemotePhase::Off;
                    });
                }
            }
        }));
        drop(state);
        self.host.changed();
    }

    /// Takes the host's TURN key and its listing out of the account, and the mailbox too when `deleting_database`,
    /// which every device of the account shares, then signs out.
    pub fn turn_off(self: Arc<Self>, deleting_database: bool) {
        let mut state = self.lock();
        let (RemotePhase::On { .. }, Some(session), Some(account)) =
            (&state.phase, state.session.clone(), state.account.clone())
        else {
            return;
        };
        if let Some(polling) = state.polling.take() {
            polling.abort();
        }
        state.phase = RemotePhase::TurningOff;
        state.failure = None;
        let remote = Arc::clone(&self);
        state.work = Some(spawn(async move {
            let torn_down =
                async { account.tear_down(&session.api().await?, &remote.device_key, deleting_database).await }.await;
            session.revoke().await;
            remote.forget();
            remote.update(|state| {
                state.failure = torn_down.err().map(|error| {
                    log::warn!("Taking remote access out of the account failed: {error}");
                    RemoteFailure::TearDown { error: error.into() }
                });
                state.work = None;
                state.phase = RemotePhase::Off;
            });
            log::info!("Remote access off");
        }));
        drop(state);
        self.host.changed();
    }

    /// Lists the host again at the next round instead of within the hour, as when its addresses changed.
    pub fn relist(&self) {
        self.relist.store(true, Ordering::Relaxed);
    }

    /// What the account used of its plan.
    pub async fn usage(&self) -> Result<CloudflareUsage, CloudflareError> {
        let (session, account) = {
            let state = self.lock();
            (state.session.clone(), state.account.clone())
        };
        let (Some(session), Some(account)) = (session, account) else { return Err(CloudflareError::NoAccount) };
        on_runtime(async { Ok(Usage::fetch(&account.account, &session.api().await?).await?.into()) }).await
    }
}

impl CloudflareRemote {
    fn lock(&self) -> MutexGuard<'_, RemoteState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Changes the state, then tells the host.
    fn update(&self, change: impl FnOnce(&mut RemoteState)) {
        change(&mut self.lock());
        self.host.changed();
    }

    /// Keeps the sign-in current, saving each refresh with the account it set up.
    fn make_session(self: &Arc<Self>, tokens: Tokens) -> Arc<Session> {
        let remote = Arc::downgrade(self);
        let session = Arc::new(Session::new(self.oauth.clone(), tokens.clone(), move |tokens| {
            let Some(remote) = remote.upgrade() else { return };
            remote.lock().tokens = Some(tokens.clone());
            remote.save();
        }));
        let mut state = self.lock();
        state.tokens = Some(tokens);
        state.session = Some(Arc::clone(&session));
        session
    }

    /// Saves the sign-in once there is an account to save it with: one refreshed while setting up waits for it.
    fn save(&self) {
        let state = self.lock();
        let (Some(tokens), Some(account)) = (state.tokens.clone(), state.account.clone()) else { return };
        drop(state);
        self.host.save(serde_json::to_vec(&SavedRemote { tokens, account }).ok());
    }

    /// Answers the phones asking through the mailbox until the sign-in expires.
    fn run(self: &Arc<Self>, account: RemoteAccount, session: Arc<Session>) {
        let mut state = self.lock();
        state.phase = RemotePhase::On { account_name: account.account.name.clone() };
        let remote = Arc::clone(self);
        state.polling = Some(spawn(async move {
            let (host, listing_host, reporting, relist) =
                (Arc::clone(&remote.host), Arc::clone(&remote.host), Arc::clone(&remote), Arc::clone(&remote.relist));
            let key = remote.device_key.clone();
            let expired = Remote::run(
                account,
                session,
                Arc::clone(&remote.responder),
                Arc::new(move || {
                    let listing = listing_host.listing();
                    AccountHost { key: key.clone(), name: listing.name, addresses: listing.addresses }
                }),
                move || {
                    let host = Arc::clone(&host);
                    async move { host.in_session().await }
                },
                move || relist.swap(false, Ordering::Relaxed),
                move |event| match event {
                    RemoteEvent::Listed | RemoteEvent::Polled => {
                        if reporting.lock().failure.is_some() {
                            reporting.update(|state| state.failure = None);
                        }
                    }
                    RemoteEvent::Failed(error) => {
                        log::warn!("Checking the mailbox failed: {error}");
                        reporting.update(|state| state.failure = Some(RemoteFailure::Check { error: error.into() }));
                    }
                },
            )
            .await;
            log::warn!("Remote access stopped: {expired}");
            remote.lock().polling = None;
            remote.forget();
            remote.update(|state| {
                state.failure = Some(RemoteFailure::Stopped { error: expired.into() });
                state.phase = RemotePhase::Off;
            });
        }));
        drop(state);
        self.host.changed();
    }

    /// Forgets the sign-in, here and where the host keeps it.
    fn forget(&self) {
        let mut state = self.lock();
        state.session = None;
        state.tokens = None;
        state.account = None;
        if let Some(polling) = state.polling.take() {
            polling.abort();
        }
        drop(state);
        self.responder.set_relay_servers(Vec::new());
        self.host.save(None);
    }
}

/// A phone's sign-in under way: the page to show, then the redirect it came back to.
#[derive(uniffi::Object)]
pub struct CloudflarePendingSignIn {
    oauth: OAuth,
    pending: PendingSignIn,
}

#[uniffi::export]
impl CloudflarePendingSignIn {
    /// Starts a sign-in that Cloudflare sends back to `redirect`, an https URL the OAuth client registers which hands
    /// the code on to the app.
    #[uniffi::constructor]
    pub fn new(client_id: String, redirect: String) -> Arc<Self> {
        let oauth = OAuth::new(client_id);
        let pending = oauth.sign_in_at(&redirect);
        Arc::new(CloudflarePendingSignIn { oauth, pending })
    }

    /// Cloudflare's sign-in page.
    pub fn url(&self) -> String {
        self.pending.url.clone()
    }

    /// Finishes with the URL the sign-in came back to, keeping it with `saver` from then on.
    pub async fn finish(
        &self,
        callback: String,
        saver: Arc<dyn CloudflareSaver>,
    ) -> Result<Arc<CloudflareSession>, CloudflareError> {
        let tokens = on_runtime(self.pending.finish_at(&callback)).await?;
        let session = CloudflareSession::make(self.oauth.clone(), SavedSession { tokens, mailbox: None }, saver);
        session.keep(|_| {});
        Ok(session)
    }
}

/// Keeps a phone's sign-in, sealed to the person: each refresh of it, and the mailbox once found.
#[uniffi::export(with_foreign)]
pub trait CloudflareSaver: Send + Sync {
    fn save(&self, saved: Vec<u8>);
}

/// A host as the mailbox lists it.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct MailboxHost {
    pub key: String,
    pub name: String,
    pub addresses: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize)]
struct SavedSession {
    tokens: Tokens,
    mailbox: Option<Mailbox>,
}

/// A phone's sign-in to the person's Cloudflare account, and the mailbox a host made there. The phone only finds what a
/// host made: it never makes or deletes anything in the account.
#[derive(uniffi::Object)]
pub struct CloudflareSession {
    session: Session,
    saved: Mutex<SavedSession>,
    saver: Arc<dyn CloudflareSaver>,
}

#[uniffi::export]
impl CloudflareSession {
    /// The sign-in `saved` keeps; `Malformed` when it can't be read.
    #[uniffi::constructor]
    pub fn restore(
        client_id: String,
        saved: Vec<u8>,
        saver: Arc<dyn CloudflareSaver>,
    ) -> Result<Arc<Self>, CloudflareError> {
        let saved = serde_json::from_slice(&saved)
            .map_err(|error| CloudflareError::Malformed { detail: error.to_string() })?;
        Ok(CloudflareSession::make(OAuth::new(client_id), saved, saver))
    }

    /// The name of the account the mailbox is in, as last looked for; none while no host has made one.
    pub fn account_name(&self) -> Option<String> {
        self.mailbox().map(|mailbox| mailbox.account.name)
    }

    /// Looks for the mailbox again, as after a host turned remote access on, and keeps what it found: the name of the
    /// account it is in.
    pub async fn find_mailbox(&self) -> Result<Option<String>, CloudflareError> {
        let found = on_runtime(async { Mailbox::find(&self.session.api().await?).await }).await?;
        let name = found.as_ref().map(|mailbox| mailbox.account.name.clone());
        self.keep(|saved| saved.mailbox = found);
        Ok(name)
    }

    /// The hosts the mailbox lists; none without one.
    pub async fn hosts(&self) -> Result<Vec<MailboxHost>, CloudflareError> {
        let Some(mailbox) = self.mailbox() else { return Ok(Vec::new()) };
        let hosts = on_runtime(async { mailbox.hosts(&self.session.api().await?).await }).await?;
        Ok(hosts.into_iter().map(|host| MailboxHost { key: host.key, name: host.name, addresses: host.addresses }).collect())
    }

    pub async fn usage(&self) -> Result<CloudflareUsage, CloudflareError> {
        let mailbox = self.mailbox().ok_or(CloudflareError::NoAccount)?;
        Ok(on_runtime(async { Usage::fetch(&mailbox.account, &self.session.api().await?).await }).await?.into())
    }

    /// The STUN and TURN servers the host known by `key` listed for reaching it; none when it isn't listed.
    pub async fn ice_servers(&self, key: String) -> Result<Option<Vec<IceServerEntry>>, CloudflareError> {
        let Some(mailbox) = self.mailbox() else { return Ok(None) };
        Ok(on_runtime(async { mailbox.ice_servers(&key, &self.session.api().await?).await }).await?)
    }

    /// Leaves `offer` from `sender` for the host `recipient`.
    pub async fn send_offer(&self, offer: Ice, sender: String, recipient: String) -> Result<(), CloudflareError> {
        let mailbox = self.mailbox().ok_or(CloudflareError::NoAccount)?;
        let body = SignalBody::Offer(offer);
        Ok(on_runtime(async { mailbox.send(&body, &sender, &recipient, &self.session.api().await?).await }).await?)
    }

    /// Takes the answer to `attempt` for `recipient` out of the mailbox, if one is there yet.
    pub async fn take_answer(&self, attempt: String, recipient: String) -> Result<Option<Ice>, CloudflareError> {
        let mailbox = self.mailbox().ok_or(CloudflareError::NoAccount)?;
        Ok(on_runtime(async { mailbox.take_answer(&attempt, &recipient, &self.session.api().await?).await }).await?)
    }

    /// Ends the sign-in on Cloudflare's side.
    pub async fn revoke(&self) {
        on_runtime(self.session.revoke()).await;
    }
}

impl CloudflareSession {
    /// Saves each refresh of the sign-in with the mailbox.
    fn make(oauth: OAuth, saved: SavedSession, saver: Arc<dyn CloudflareSaver>) -> Arc<Self> {
        Arc::new_cyclic(|this: &Weak<Self>| {
            let this = this.clone();
            CloudflareSession {
                session: Session::new(oauth, saved.tokens.clone(), move |tokens| {
                    if let Some(this) = this.upgrade() {
                        this.keep(|saved| saved.tokens = tokens.clone());
                    }
                }),
                saved: Mutex::new(saved),
                saver,
            }
        })
    }

    /// Changes what is kept, then saves it.
    fn keep(&self, change: impl FnOnce(&mut SavedSession)) {
        let mut saved = self.saved.lock().unwrap_or_else(PoisonError::into_inner);
        change(&mut saved);
        if let Ok(bytes) = serde_json::to_vec(&*saved) {
            self.saver.save(bytes);
        }
    }

    fn mailbox(&self) -> Option<Mailbox> {
        self.saved.lock().unwrap_or_else(PoisonError::into_inner).mailbox.clone()
    }
}
