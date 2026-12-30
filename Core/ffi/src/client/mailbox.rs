//! The mailboxes a phone and a host leave each other's ICE offers and answers in, when neither reaches the other directly
//! (section 11). Cloudflare's is built in; a platform's own, such as iCloud's on Apple, comes in through `MailboxChannel`.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use pinnace_core::cloudflare::{self, Ice, IceServerEntry, SignalBody};
use tokio::sync::oneshot;
use tokio::time::{Instant, sleep, timeout};

use crate::client::ClientError;
use crate::cloudflare::{CloudflareError, CloudflareSession, encode_signal};
use crate::codec::ControlRequest;

/// How long an offer waits for its answer before the look gives up on this mailbox.
const ANSWER_WAIT: Duration = Duration::from_secs(60);
/// The first look comes after the offer has had time to land.
const FIRST_LOOK: Duration = Duration::from_millis(500);
const LOOK_EVERY: Duration = Duration::from_secs(1);
/// How long an offer through a connection waits for its answer: the host gathers first, for a few seconds at most.
const CONNECTION_WAIT: Duration = Duration::from_secs(15);

#[derive(uniffi::Object)]
pub struct Mailbox(Backend);

enum Backend {
    Cloudflare(Arc<CloudflareSession>),
    Foreign(Arc<dyn MailboxChannel>),
    /// A connection there already is to the host, over a way worse than one it could have.
    Connection(Arc<Exchange>),
}

/// A mailbox a platform implements itself. `exchange` leaves the offer for the host and returns its answer, or fails
/// with `ClientError::NotResponding` when none comes in time.
#[uniffi::export(with_foreign)]
#[async_trait::async_trait]
pub trait MailboxChannel: Send + Sync {
    fn name(&self) -> String;
    async fn ice_servers(&self, host_key: String) -> Result<Option<Vec<IceServerEntry>>, ClientError>;
    async fn exchange(&self, offer: Ice, from: String, to: String) -> Result<Ice, ClientError>;
}

#[uniffi::export]
impl Mailbox {
    #[uniffi::constructor]
    pub fn cloudflare(session: Arc<CloudflareSession>) -> Arc<Self> {
        Arc::new(Self(Backend::Cloudflare(session)))
    }

    #[uniffi::constructor]
    pub fn foreign(channel: Arc<dyn MailboxChannel>) -> Arc<Self> {
        Arc::new(Self(Backend::Foreign(channel)))
    }
}

impl Mailbox {
    pub(super) fn connection(exchange: Arc<Exchange>) -> Arc<Self> {
        Arc::new(Self(Backend::Connection(exchange)))
    }

    pub fn name(&self) -> String {
        match &self.0 {
            Backend::Cloudflare(_) => "Cloudflare".to_string(),
            Backend::Foreign(channel) => channel.name(),
            Backend::Connection(_) => "Pinnace".to_string(),
        }
    }

    /// The STUN and TURN servers the host known by `host_key` lists here; `None` when this mailbox doesn't know it.
    pub async fn ice_servers(&self, host_key: &str) -> Result<Option<Vec<IceServerEntry>>, ClientError> {
        match &self.0 {
            Backend::Cloudflare(session) => Ok(session.ice_servers(host_key).await?),
            Backend::Foreign(channel) => channel.ice_servers(host_key.to_owned()).await,
            Backend::Connection(_) => Ok(Some(vec![cloudflare::stun_entry()])),
        }
    }

    /// Leaves `offer` from `from` for the host `to`, then waits for the answer to it.
    pub async fn exchange(&self, offer: Ice, from: &str, to: &str) -> Result<Ice, ClientError> {
        match &self.0 {
            Backend::Cloudflare(session) => exchange_through_cloudflare(session, offer, from, to).await,
            Backend::Foreign(channel) => channel.exchange(offer, from.to_owned(), to.to_owned()).await,
            Backend::Connection(exchange) => exchange.exchange(offer).await,
        }
    }
}

/// The one offer under way through a connection. Its answer comes back among the host's other messages.
pub(super) struct Exchange {
    send: Box<dyn Fn(ControlRequest) + Send + Sync>,
    waiting: Mutex<Option<(String, oneshot::Sender<Ice>)>>,
}

impl Exchange {
    pub(super) fn new(send: impl Fn(ControlRequest) + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Exchange { send: Box::new(send), waiting: Mutex::default() })
    }

    /// Takes a signal the host sent; one that answers no offer under way is ignored, as in any mailbox.
    pub(super) fn answered(&self, signal: &str) {
        let Ok(SignalBody::Answer(answer)) = serde_json::from_str(signal) else { return };
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, tell)) = waiting.take_if(|(attempt, _)| *attempt == answer.attempt) {
            let _ = tell.send(answer);
        }
    }

    async fn exchange(&self, offer: Ice) -> Result<Ice, ClientError> {
        let (tell, answer) = oneshot::channel();
        *self.waiting.lock().unwrap_or_else(PoisonError::into_inner) = Some((offer.attempt.clone(), tell));
        (self.send)(ControlRequest::Signal(encode_signal(SignalBody::Offer(offer))));
        timeout(CONNECTION_WAIT, answer).await.ok().and_then(Result::ok).ok_or(ClientError::NotResponding)
    }
}

async fn exchange_through_cloudflare(
    session: &CloudflareSession,
    offer: Ice,
    from: &str,
    to: &str,
) -> Result<Ice, ClientError> {
    let attempt = offer.attempt.clone();
    session.send_offer(offer, from, to).await?;
    let deadline = Instant::now() + ANSWER_WAIT;
    sleep(FIRST_LOOK).await;
    loop {
        if let Some(answer) = session.take_answer(&attempt, from).await? {
            return Ok(answer);
        }
        if Instant::now() >= deadline {
            return Err(ClientError::NotResponding);
        }
        sleep(LOOK_EVERY).await;
    }
}

impl From<CloudflareError> for ClientError {
    fn from(error: CloudflareError) -> Self {
        ClientError::Other { detail: error.to_string() }
    }
}
