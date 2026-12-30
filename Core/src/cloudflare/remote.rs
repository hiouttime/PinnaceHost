//! A host's remote access through Cloudflare, running: listing itself in the mailbox and answering the offers left
//! there for it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use super::Error;
use super::account::RemoteAccount;
use super::api::stun_entry;
use super::mailbox::{AccountHost, HEARTBEAT, SignalBody};
use super::responder::Responder;
use super::session::Session;

/// How often the mailbox is read while no phone is connected: a phone asking to connect waits for the next read.
const POLL: Duration = Duration::from_secs(5);
/// How often while a phone is connected, as a second one seldom comes.
const POLL_IN_SESSION: Duration = Duration::from_secs(30);
/// How often the host lists itself again, with fresh TURN credentials, which last a day.
const RELIST: Duration = Duration::from_secs(3600);

/// What the loop tells the host about each round.
#[derive(Debug, Clone)]
pub enum RemoteEvent {
    /// This many other hosts wrote their heartbeat lately, looked at whenever this one writes its own.
    HostsOnline(u32),
    /// A round read the mailbox.
    Polled,
    /// The device with this key left an offer in the mailbox.
    Asked(String),
    /// A round failed; the next one tries again.
    Failed(Error),
}

/// What the host lists itself as, asked for at each listing so its name and addresses stay current.
pub type Listing = Arc<dyn Fn() -> AccountHost + Send + Sync>;

pub struct Remote;

impl Remote {
    /// Lists the host in the mailbox, then takes the signals left for it and answers its offers, until the sign-in
    /// expires, which it returns, or the task is dropped. A phone asking to connect waits for the next read, so it
    /// comes every 5 s while `in_session` says no phone is connected and every 30 s while one is, looked at every 5 s
    /// so it comes soon after the last one leaves. The listing is made again every hour, with fresh TURN credentials,
    /// or at the next round when `relist` says to, as when the host's addresses changed; and the same TURN servers
    /// answer relayed attempts that come by any channel. Between listings the first round a `HEARTBEAT` on writes the
    /// listing again with the same servers, so phones know the host is still there.
    pub async fn run<InSession: Future<Output = bool>>(
        account: RemoteAccount,
        session: Arc<Session>,
        responder: Arc<Responder>,
        listing: Listing,
        in_session: impl Fn() -> InSession,
        relist: impl Fn() -> bool,
        report: impl Fn(RemoteEvent),
    ) -> Error {
        let mailbox = account.mailbox();
        let mut servers = Vec::new();
        let mut listed: Option<Instant> = None;
        let mut written = Instant::now();
        loop {
            let round = async {
                let host = listing();
                let relisting = relist() || listed.is_none_or(|at| at.elapsed() >= RELIST);
                if relisting {
                    let relays = account.turn_servers().await?;
                    servers = [stun_entry()].into_iter().chain(relays.iter().cloned()).collect();
                    responder.set_relay_servers(relays);
                }
                if relisting || written.elapsed() >= HEARTBEAT {
                    mailbox.register(&host, &servers, &session.api().await?).await?;
                    written = Instant::now();
                    if relisting {
                        listed = Some(written);
                    }
                    let hosts = mailbox.hosts(&session.api().await?).await?;
                    let others = hosts.iter().filter(|other| other.online && other.key != host.key);
                    report(RemoteEvent::HostsOnline(others.count() as u32));
                }
                for envelope in mailbox.take_signals(&host.key, &session.api().await?).await? {
                    let SignalBody::Offer(offer) = envelope.body else { continue };
                    report(RemoteEvent::Asked(envelope.sender.clone()));
                    let (mailbox, session, own, phone) =
                        (mailbox.clone(), Arc::clone(&session), host.key.clone(), envelope.sender.clone());
                    responder.answer(offer, envelope.sender, "cloudflare".into(), move |answer| async move {
                        mailbox.send(&SignalBody::Answer(answer), &own, &phone, &session.api().await?).await
                    });
                }
                Ok::<_, Error>(())
            };
            match round.await {
                Ok(()) => report(RemoteEvent::Polled),
                Err(Error::SignInExpired(reason)) => {
                    responder.set_relay_servers(Vec::new());
                    return Error::SignInExpired(reason);
                }
                Err(error) => report(RemoteEvent::Failed(error)),
            }
            let polled = Instant::now();
            loop {
                tokio::time::sleep(POLL).await;
                if !in_session().await || polled.elapsed() >= POLL_IN_SESSION {
                    break;
                }
            }
        }
    }
}
