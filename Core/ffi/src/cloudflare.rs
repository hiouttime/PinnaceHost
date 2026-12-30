//! Thin UniFFI wrapper over `pinnace_core::cloudflare` and `pinnace_protocol::cloudflare`, entering the shared Tokio
//! runtime for calls made from foreign executors.

use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use pinnace_core::cloudflare::{
    self, Answering, Ice, IceServerEntry, Mailbox, OAuth, Outcome, PendingSignIn, RedirectPage, Responder, Session,
    SignalBody, SignalMapping, Tokens, Usage,
};
use pinnace_core::transport;
pub use pinnace_protocol::cloudflare::{CloudflareError, CloudflareUsage, RemoteFailure, RemoteListing, RemotePhase};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::client::devices::AccountHost;
use crate::{AnswerOutcome, IceAgent, PinnaceError, RUNTIME, on_runtime};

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

#[uniffi::remote(Enum)]
pub enum SignalBody {
    Offer(Ice),
    Answer(Ice),
}

/// How long an uncollected signal lives in a mailbox before cleanup clears it away, in seconds.
#[uniffi::export]
pub fn signal_lifetime() -> u64 {
    cloudflare::SIGNAL_LIFETIME
}

/// `body` as a mailbox that isn't the core's own, such as CloudKit, carries it: the JSON object of section 11.
#[uniffi::export]
pub fn encode_signal(body: SignalBody) -> String {
    serde_json::to_string(&body).expect("strings and a tag always serialize")
}

/// The signal in `json`; nil when it can't be read, which the recipient ignores (section 11).
#[uniffi::export]
pub fn decode_signal(json: String) -> Option<SignalBody> {
    serde_json::from_str(&json).ok()
}

/// The public STUN servers as one entry, which every attempt maps the NAT with.
#[uniffi::export]
pub fn stun_entry() -> IceServerEntry {
    cloudflare::stun_entry()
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

#[uniffi::export]
impl SignalResponder {
    #[uniffi::constructor]
    pub fn new(answerer: Arc<dyn AttemptAnswerer>) -> Arc<Self> {
        Arc::new(SignalResponder { responder: Responder::new(ForeignAnswering(answerer)) })
    }

    pub fn answer(&self, offer: Ice, phone: String, via: String, sender: Arc<dyn AnswerSender>) {
        let _entered = RUNTIME.enter();
        self.responder.answer(offer, phone, via, move |answer| async move {
            sender.send(answer).await.map_err(|error| cloudflare::Error::Network(error.to_string()))
        });
    }
}

/// The host's side of its remote access.
#[uniffi::export(with_foreign)]
#[async_trait::async_trait]
pub trait RemoteAccessHost: Send + Sync {
    fn changed(&self);
    fn open_sign_in(&self, url: String);
    fn listing(&self) -> RemoteListing;
    async fn in_session(&self) -> bool;
    fn asked(&self, key: String);
    fn save(&self, saved: Option<Vec<u8>>);
}

struct ForeignRemoteAccessHost(Arc<dyn RemoteAccessHost>);

#[async_trait::async_trait]
impl pinnace_protocol::cloudflare::RemoteAccessHost for ForeignRemoteAccessHost {
    fn changed(&self) {
        self.0.changed();
    }

    fn open_sign_in(&self, url: String) {
        self.0.open_sign_in(url);
    }

    fn listing(&self) -> RemoteListing {
        self.0.listing()
    }

    async fn in_session(&self) -> bool {
        self.0.in_session().await
    }

    fn asked(&self, key: &str) {
        self.0.asked(key.to_owned());
    }

    fn save(&self, saved: Option<Vec<u8>>) {
        self.0.save(saved);
    }
}

/// UniFFI facade over `pinnace_protocol::cloudflare::CloudflareRemote`.
#[derive(uniffi::Object)]
pub struct CloudflareRemote(Arc<pinnace_protocol::cloudflare::CloudflareRemote>);

#[uniffi::export]
impl CloudflareRemote {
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
        let _entered = RUNTIME.enter();
        Arc::new(CloudflareRemote(pinnace_protocol::cloudflare::CloudflareRemote::new(
            client_id,
            device_key,
            kind,
            page,
            Arc::clone(&responder.responder),
            Arc::new(ForeignRemoteAccessHost(host)),
            saved,
        )))
    }

    pub fn phase(&self) -> RemotePhase {
        self.0.phase()
    }

    pub fn failure(&self) -> Option<RemoteFailure> {
        self.0.failure()
    }

    pub fn confirm(&self) {
        self.0.confirm();
    }

    pub fn cancel(&self) {
        self.0.cancel();
    }

    pub fn turn_on(&self) {
        let _entered = RUNTIME.enter();
        Arc::clone(&self.0).turn_on();
    }

    pub fn turn_off(&self, deleting_database: bool) {
        let _entered = RUNTIME.enter();
        Arc::clone(&self.0).turn_off(deleting_database);
    }

    pub fn relist(&self) {
        self.0.relist();
    }

    pub async fn usage(&self) -> Result<CloudflareUsage, CloudflareError> {
        on_runtime(self.0.usage()).await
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
    #[uniffi::constructor]
    pub fn new(client_id: String, redirect: String) -> Arc<Self> {
        let oauth = OAuth::new(client_id);
        let pending = oauth.sign_in_at(&redirect);
        Arc::new(CloudflarePendingSignIn { oauth, pending })
    }

    pub fn url(&self) -> String {
        self.pending.url.clone()
    }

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

#[uniffi::export(with_foreign)]
pub trait CloudflareSaver: Send + Sync {
    fn save(&self, saved: Vec<u8>);
}

#[derive(Clone, Serialize, Deserialize)]
struct SavedSession {
    tokens: Tokens,
    mailbox: Option<Mailbox>,
}

#[derive(uniffi::Object)]
pub struct CloudflareSession {
    session: Session,
    saved: Mutex<SavedSession>,
    saver: Arc<dyn CloudflareSaver>,
}

#[uniffi::export]
impl CloudflareSession {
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

    pub fn account_name(&self) -> Option<String> {
        self.mailbox().map(|mailbox| mailbox.account.name)
    }

    pub async fn find_mailbox(&self) -> Result<Option<String>, CloudflareError> {
        let found = on_runtime(async { Mailbox::find(&self.session.api().await?).await }).await?;
        let name = found.as_ref().map(|mailbox| mailbox.account.name.clone());
        self.keep(|saved| saved.mailbox = found);
        Ok(name)
    }

    pub async fn hosts(&self) -> Result<Vec<AccountHost>, CloudflareError> {
        let Some(mailbox) = self.mailbox() else { return Ok(Vec::new()) };
        let hosts = on_runtime(async { mailbox.hosts(&self.session.api().await?).await }).await?;
        Ok(hosts
            .into_iter()
            .map(|host| AccountHost {
                key: host.key,
                name: host.name,
                addresses: host.addresses,
                kind: None,
                machine: None,
                online: host.online,
            })
            .collect())
    }

    pub async fn usage(&self) -> Result<CloudflareUsage, CloudflareError> {
        let mailbox = self.mailbox().ok_or(CloudflareError::NoAccount)?;
        Ok(on_runtime(async { Usage::fetch(&mailbox.account, &self.session.api().await?).await }).await?.into())
    }

    pub async fn revoke(&self) {
        on_runtime(self.session.revoke()).await;
    }
}

/// What the look from afar asks of the mailbox.
impl CloudflareSession {
    pub(crate) async fn ice_servers(&self, key: &str) -> Result<Option<Vec<IceServerEntry>>, CloudflareError> {
        let Some(mailbox) = self.mailbox() else { return Ok(None) };
        Ok(on_runtime(async { mailbox.ice_servers(key, &self.session.api().await?).await }).await?)
    }

    pub(crate) async fn send_offer(&self, offer: Ice, sender: &str, recipient: &str) -> Result<(), CloudflareError> {
        let mailbox = self.mailbox().ok_or(CloudflareError::NoAccount)?;
        let body = SignalBody::Offer(offer);
        Ok(on_runtime(async { mailbox.send(&body, sender, recipient, &self.session.api().await?).await }).await?)
    }

    pub(crate) async fn take_answer(&self, attempt: &str, recipient: &str) -> Result<Option<Ice>, CloudflareError> {
        let mailbox = self.mailbox().ok_or(CloudflareError::NoAccount)?;
        Ok(on_runtime(async { mailbox.take_answer(attempt, recipient, &self.session.api().await?).await }).await?)
    }
}

impl CloudflareSession {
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
