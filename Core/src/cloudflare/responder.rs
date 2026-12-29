//! The host's side of an attempt (section 11), whichever mailbox its offer came through.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::oneshot;

use super::Error;
use super::api::{IceServerEntry, has_relay, merged, stun_entry};
use super::mailbox::{Ice, SIGNAL_LIFETIME};
use crate::transport::{self, Answerer, IceAgent};

/// What ICE ends an answered attempt with: the pair it selected, or why it failed.
pub type Outcome = oneshot::Receiver<Result<String, transport::Error>>;

/// Where an answered attempt's agent goes: the host's listener, which the phone's datagrams reach over the pair ICE
/// selects. A host whose listener lives in another language hands it on there.
pub trait Answering: Send + Sync {
    /// Hands `agent` to the listener with the phone's credentials; `None` when there is no listener to take it.
    fn answer(&self, agent: IceAgent, ufrag: String, pwd: String) -> Pin<Box<dyn Future<Output = Option<Outcome>> + Send + '_>>;
}

impl Answering for Answerer {
    fn answer(&self, agent: IceAgent, ufrag: String, pwd: String) -> Pin<Box<dyn Future<Output = Option<Outcome>> + Send + '_>> {
        let outcome = Answerer::answer(self, agent, ufrag, pwd);
        Box::pin(async move { Some(outcome) })
    }
}

/// Answers offers the same way whatever mailbox brings them. A phone leaves one offer in each mailbox it shares with
/// the host, so the first delivery of an attempt is answered, through the mailbox it came by, and every later one is
/// ignored: one attempt, one ICE agent, one mapping of the NAT.
pub struct Responder {
    answering: Box<dyn Answering>,
    /// The STUN and TURN servers of the person's own, as they are now.
    own: Box<dyn Fn() -> Vec<IceServerEntry> + Send + Sync>,
    seen: Mutex<Vec<(String, Instant)>>,
    /// The host's TURN servers with their credentials, while Cloudflare remote access is on.
    relays: Mutex<Vec<IceServerEntry>>,
}

impl Responder {
    /// Answers into the listener `answering` hands agents to, with the servers `own` gives beside the public ones.
    pub fn new(
        answering: impl Answering + 'static,
        own: impl Fn() -> Vec<IceServerEntry> + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Responder {
            answering: Box::new(answering),
            own: Box::new(own),
            seen: Mutex::default(),
            relays: Mutex::default(),
        })
    }

    /// Sets the account's TURN servers, or none.
    pub fn set_relay_servers(&self, servers: Vec<IceServerEntry>) {
        *self.relays.lock().unwrap_or_else(PoisonError::into_inner) = servers;
    }

    /// The STUN servers always, and the TURN servers only when the phone offered relay candidates: relaying is relay to
    /// relay, so without them a TURN allocation is never used.
    fn servers(&self, offer: &Ice) -> Vec<IceServerEntry> {
        let mut servers = vec![stun_entry()];
        servers.extend((self.own)());
        servers.extend(self.relays.lock().unwrap_or_else(PoisonError::into_inner).clone());
        let servers = merged(&servers);
        if !offer.has_relay_candidates() {
            return servers.into_iter().filter(|server| server.username.is_none()).collect();
        }
        if !has_relay(&servers) {
            log::info!("Attempt {} offers relay candidates, but this host has no TURN server", short(&offer.attempt));
        }
        servers
    }

    /// Answers `offer` from `phone` in a task of its own, so the mailbox goes on being read: gathers candidates, hands
    /// the agent to the listener, sends the answer with `send_answer`, and waits for ICE to pick a pair. Empty offers
    /// and later deliveries of the same attempt are ignored. Must be called inside a tokio runtime.
    pub fn answer<F, Sent>(self: &Arc<Self>, offer: Ice, phone: String, via: String, send_answer: F)
    where
        F: FnOnce(Ice) -> Sent + Send + 'static,
        Sent: Future<Output = Result<(), Error>> + Send,
    {
        if offer.candidates.is_empty() || !self.claim(&offer.attempt) {
            return;
        }
        let responder = Arc::clone(self);
        tokio::spawn(async move {
            let attempt = short(&offer.attempt).to_owned();
            if let Err(error) = responder.respond(offer, &via, send_answer).await {
                log::warn!("Attempt {attempt} from {} via {via} failed: {error}", short(&phone));
            }
        });
    }

    async fn respond<F, Sent>(&self, offer: Ice, via: &str, send_answer: F) -> Result<(), String>
    where
        F: FnOnce(Ice) -> Sent,
        Sent: Future<Output = Result<(), Error>>,
    {
        let servers: Vec<_> = self.servers(&offer).iter().flat_map(IceServerEntry::servers).collect();
        let mut agent = IceAgent::gather(&servers, false).await.map_err(|error| error.to_string())?;
        let mut candidates = agent.candidates().await;
        if !offer.has_relay_candidates() {
            candidates.extend(transport::listening_candidates());
        }
        let (ufrag, pwd) = agent.credentials().await;
        if candidates.is_empty() {
            log::info!("Attempt {} via {via}: gathered no candidates", short(&offer.attempt));
            // An empty answer ends the phone's attempt now instead of at its answer timeout.
            let empty = Ice { attempt: offer.attempt, ufrag, pwd, candidates: vec![], nat: super::SignalMapping::Unknown };
            return send_answer(empty).await.map_err(|error| error.to_string());
        }
        let mapping = agent.mapping();
        agent.add_remote(&offer.candidates, offer.nat.into()).await.map_err(|error| error.to_string())?;
        log::info!(
            "Attempt {} via {via} offers {}, NAT {:?}; answers with {}, NAT {mapping:?}",
            short(&offer.attempt),
            describe(&offer.candidates),
            offer.nat,
            describe(&candidates)
        );
        let Some(outcome) = self.answering.answer(agent, offer.ufrag.clone(), offer.pwd.clone()).await else {
            return Err("the listener is gone".to_owned());
        };
        let answer = Ice { attempt: offer.attempt.clone(), ufrag, pwd, candidates, nat: mapping.into() };
        send_answer(answer).await.map_err(|error| error.to_string())?;
        log::info!("Answered attempt {} via {via}", short(&offer.attempt));
        let pair = outcome.await.map_err(|_| "the listener closed".to_owned())?.map_err(|error| error.to_string())?;
        log::info!("Attempt {} connected via {via}: {pair}", short(&offer.attempt));
        Ok(())
    }

    /// Whether `attempt` is new, remembering it until no copy of its offer can still be waiting in a mailbox.
    fn claim(&self, attempt: &str) -> bool {
        let lifetime = Duration::from_secs(SIGNAL_LIFETIME);
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        seen.retain(|(_, at)| at.elapsed() < lifetime);
        if seen.iter().any(|(id, _)| id == attempt) {
            return false;
        }
        seen.push((attempt.to_owned(), Instant::now()));
        true
    }
}

fn short(text: &str) -> &str {
    text.get(..8).unwrap_or(text)
}

/// Counts candidate lines by their type, as in "host 3, srflx 1".
fn describe(candidates: &[String]) -> String {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for kind in candidates.iter().filter_map(|line| line.split(' ').skip_while(|word| *word != "typ").nth(1)) {
        match counts.iter_mut().find(|(seen, _)| seen == kind) {
            Some((_, count)) => *count += 1,
            None => counts.push((kind.to_owned(), 1)),
        }
    }
    counts.sort();
    counts.iter().map(|(kind, count)| format!("{kind} {count}")).collect::<Vec<_>>().join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_are_counted_by_type() {
        let lines = [
            "candidate:1 1 udp 1 192.0.2.1 5000 typ host".to_owned(),
            "candidate:2 1 udp 1 192.0.2.2 5000 typ host".to_owned(),
            "candidate:3 1 udp 1 198.51.100.1 6000 typ srflx raddr 0.0.0.0 rport 0".to_owned(),
        ];
        assert_eq!(describe(&lines), "host 2, srflx 1");
    }
}
