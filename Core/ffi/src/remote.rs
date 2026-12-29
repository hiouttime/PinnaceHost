//! The host's side of connecting from afar (section 11): what answers offers, and its Cloudflare remote access.

use std::pin::Pin;
use std::sync::Arc;

use pinnace_core::cloudflare::{self, Answering, Ice, Outcome, RedirectPage, Responder};
use pinnace_core::transport;
use pinnace_protocol::cloudflare::{CloudflareError, CloudflareUsage, RemoteFailure, RemoteListing, RemotePhase};
use tokio::sync::watch;

use crate::host::HostServers;
use crate::{AnswerOutcome, IceAgent, PinnaceError, RUNTIME, on_runtime};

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
    pub fn new(answerer: Arc<dyn AttemptAnswerer>, servers: Arc<HostServers>) -> Arc<Self> {
        let servers = Arc::clone(&servers.0);
        Arc::new(SignalResponder { responder: Responder::new(ForeignAnswering(answerer), move || servers.entries()) })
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
