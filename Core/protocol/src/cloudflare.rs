//! Shared Cloudflare remote access types and state machine (`Host/Protocol/v1.md`, section 11). Uses `tokio::spawn`
//! directly; `pinnace-ffi` enters its runtime around calls made from foreign executors.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use pinnace_core::cloudflare::{
    self, AccountHost, Ice, OAuth, RedirectPage, Remote, RemoteAccount, RemoteEvent, Responder, Session, Tokens, Usage,
};
use pinnace_core::transport::Answerer;
use serde::{Deserialize, Serialize};
use tokio::task::JoinHandle;

/// What went wrong with Cloudflare. The apps word it for the person; `reason` and `detail` are Cloudflare's own words
/// or the English of the log.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Error))]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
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

/// Where a host's remote access stands.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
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
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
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
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct RemoteListing {
    pub name: String,
    pub addresses: Vec<String>,
}

/// The host's side of its remote access.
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

/// Answers offers the same way whatever channel brings them, the first delivery of an attempt only (see
/// `pinnace_core::cloudflare::Responder`).
pub struct SignalResponder {
    pub responder: Arc<Responder>,
}

impl SignalResponder {
    pub fn with_answerer(answerer: Answerer) -> Arc<Self> {
        Arc::new(SignalResponder { responder: Responder::new(answerer) })
    }

    pub fn from_responder(responder: Arc<Responder>) -> Arc<Self> {
        Arc::new(SignalResponder { responder })
    }

    pub fn answer<F, Fut>(&self, offer: Ice, phone: String, via: String, send: F)
    where
        F: FnOnce(Ice) -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), cloudflare::Error>> + Send + 'static,
    {
        self.responder.answer(offer, phone, via, send);
    }
}

/// The sign-in and what it made in the account, as `RemoteAccessHost::save` keeps them.
#[derive(Serialize, Deserialize)]
struct SavedRemote {
    tokens: Tokens,
    account: RemoteAccount,
}

struct RemoteState {
    phase: RemotePhase,
    failure: Option<RemoteFailure>,
    session: Option<Arc<Session>>,
    /// The sign-in as last refreshed, which `RemoteAccessHost::save` keeps with the account.
    tokens: Option<Tokens>,
    account: Option<RemoteAccount>,
    work: Option<JoinHandle<()>>,
    polling: Option<JoinHandle<()>>,
}

/// A host's remote access through Cloudflare: signed in once in the browser, which makes the mailbox (a D1 database)
/// and a TURN key there, then a loop that lists the host in the mailbox and answers the phones asking to connect
/// through it, until it is turned off or the sign-in expires.
pub struct CloudflareRemote {
    oauth: OAuth,
    device_key: String,
    /// What the host's TURN key is named for, "Mac", "PC", or "Android".
    kind: String,
    page: RedirectPage,
    responder: Arc<Responder>,
    host: Arc<dyn RemoteAccessHost>,
    relist: Arc<AtomicBool>,
    state: Mutex<RemoteState>,
}

impl CloudflareRemote {
    /// Resumes the sign-in in `saved`, if it can be read. A sign-in ends on `page`, in the host's words.
    /// Must be called inside a Tokio runtime when `saved` contains an active sign-in.
    pub fn new(
        client_id: String,
        device_key: String,
        kind: String,
        page: RedirectPage,
        responder: Arc<Responder>,
        host: Arc<dyn RemoteAccessHost>,
        saved: Option<Vec<u8>>,
    ) -> Arc<Self> {
        let remote = Arc::new(CloudflareRemote {
            oauth: OAuth::new(client_id),
            device_key,
            kind,
            page,
            responder,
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
    /// Must be called inside a Tokio runtime.
    pub fn turn_on(self: Arc<Self>) {
        let mut state = self.lock();
        if !matches!(state.phase, RemotePhase::Off | RemotePhase::Confirming) {
            return;
        }
        state.phase = RemotePhase::SigningIn;
        state.failure = None;
        let remote = Arc::clone(&self);
        state.work = Some(tokio::spawn(async move {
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
    /// which every device of the account shares, then signs out. Must be called inside a Tokio runtime.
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
        state.work = Some(tokio::spawn(async move {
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
        Ok(Usage::fetch(&account.account, &session.api().await?).await?.into())
    }

    fn lock(&self) -> MutexGuard<'_, RemoteState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn update(&self, change: impl FnOnce(&mut RemoteState)) {
        change(&mut self.lock());
        self.host.changed();
    }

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

    fn save(&self) {
        let state = self.lock();
        let (Some(tokens), Some(account)) = (state.tokens.clone(), state.account.clone()) else { return };
        drop(state);
        self.host.save(serde_json::to_vec(&SavedRemote { tokens, account }).ok());
    }

    fn run(self: &Arc<Self>, account: RemoteAccount, session: Arc<Session>) {
        let mut state = self.lock();
        state.phase = RemotePhase::On { account_name: account.account.name.clone() };
        let remote = Arc::clone(self);
        state.polling = Some(tokio::spawn(async move {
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
