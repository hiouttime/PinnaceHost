//! The look from afar: the mailboxes that know a host are asked for its ways in, this phone offers its own through each of
//! them, and the first answer's path is joined (section 11). Every attempt has its own ICE agent, so a relayed attempt
//! never mixes its candidates with a punched one.

use std::sync::Arc;

use pinnace_core::cloudflare::{Ice, IceServerEntry};
use pinnace_core::transport::{IceServer, Mapping};
use ring::rand::SystemRandom;
use tokio::task::JoinSet;

use super::mailbox::Mailbox;
use super::{AfarStage, ClientError, PathChoice};
use crate::cloudflare::merged_ice_servers;
use crate::{IceAgent, PathGroup};

/// Told as an attempt moves on: the attempt, the stage it reached, and the mailboxes it is using, or the one that
/// answered once it is checking paths.
pub type OnStage = Arc<dyn Fn(PathChoice, AfarStage, Vec<String>) + Send + Sync>;

/// What every attempt of one look shares.
struct Dial {
    group: Arc<PathGroup>,
    host_key: String,
    client_key: String,
    mailboxes: Vec<Arc<Mailbox>>,
    servers: Vec<IceServerEntry>,
    on_stage: OnStage,
}

/// Looks for the host through every mailbox that knows it, for each of `attempts` at once, and joins the path of the
/// first answer. Returns whether any mailbox knew the host.
pub async fn join(
    group: Arc<PathGroup>,
    host_key: &str,
    client_key: &str,
    mailboxes: &[Arc<Mailbox>],
    attempts: &[PathChoice],
    on_stage: OnStage,
) -> bool {
    let known = knowing(host_key, mailboxes).await;
    if known.is_empty() {
        return false;
    }
    let servers = merged_ice_servers(known.iter().flat_map(|(_, servers)| servers.clone()).collect());
    let dial = Arc::new(Dial {
        group,
        host_key: host_key.to_owned(),
        client_key: client_key.to_owned(),
        mailboxes: known.into_iter().map(|(mailbox, _)| mailbox).collect(),
        servers,
        on_stage,
    });
    let mut looks = JoinSet::new();
    for attempt in attempts.iter().copied() {
        let dial = dial.clone();
        looks.spawn(async move {
            let Err(error) = look(attempt, &dial).await else { return };
            log::warn!("Looking from afar failed: {error}");
        });
    }
    looks.join_all().await;
    true
}

/// The mailboxes that list the host, with the servers each lists for reaching it, in the order they were given.
async fn knowing(host_key: &str, mailboxes: &[Arc<Mailbox>]) -> Vec<(Arc<Mailbox>, Vec<IceServerEntry>)> {
    let mut asks = JoinSet::new();
    for (index, mailbox) in mailboxes.iter().cloned().enumerate() {
        let host_key = host_key.to_owned();
        asks.spawn(async move {
            match mailbox.ice_servers(&host_key).await {
                Ok(Some(servers)) => Some((index, mailbox, servers)),
                Ok(None) => None,
                Err(error) => {
                    log::warn!("Asking {} for the host failed: {error}", mailbox.name());
                    None
                }
            }
        });
    }
    let mut found = Vec::new();
    while let Some(joined) = asks.join_next().await {
        if let Ok(Some(entry)) = joined {
            found.push(entry);
        }
    }
    found.sort_by_key(|(index, _, _)| *index);
    found.into_iter().map(|(_, mailbox, servers)| (mailbox, servers)).collect()
}

/// One attempt: gathers its candidates, offers them through every mailbox, and joins the path of the first answer.
async fn look(attempt: PathChoice, dial: &Dial) -> Result<(), ClientError> {
    // A relayed attempt gathers through TURN servers only, and a punched one through STUN servers only.
    let relays = attempt == PathChoice::Relayed;
    let gather: Vec<IceServer> = dial
        .servers
        .iter()
        .flat_map(|server| {
            server.urls.iter().filter(move |url| url.starts_with("stun:") != relays).map(move |url| IceServer {
                url: url.clone(),
                username: server.username.clone().unwrap_or_default(),
                credential: server.credential.clone().unwrap_or_default(),
            })
        })
        .collect();
    if gather.is_empty() {
        return Ok(());
    }
    let names: Vec<String> = dial.mailboxes.iter().map(|mailbox| mailbox.name()).collect();
    log::info!("Looking for {} via {names:?} ({attempt:?})", dial.host_key.chars().take(8).collect::<String>());
    (dial.on_stage)(attempt, AfarStage::Gathering, names.clone());

    let agent = IceAgent::gather(gather).await?;
    let candidates: Vec<String> =
        agent.candidates().await?.into_iter().filter(|candidate| attempt.allows(candidate)).collect();
    if candidates.is_empty() {
        log::info!("No {attempt:?} candidates to offer");
        return Ok(());
    }
    let credentials = agent.credentials().await?;
    // A relayed candidate's address says nothing of this phone's NAT, so the mapping is left unknown for it.
    let nat = if relays { Mapping::Unknown } else { agent.mapping().await? };
    let offer = Ice {
        attempt: new_attempt(),
        ufrag: credentials.ufrag,
        pwd: credentials.pwd,
        candidates,
        nat: nat.into(),
    };

    (dial.on_stage)(attempt, AfarStage::AwaitingAnswer, names);
    let (answer, channel) = first_answer(&dial.mailboxes, offer, &dial.client_key, &dial.host_key).await?;

    (dial.on_stage)(attempt, AfarStage::CheckingPaths, vec![channel.clone()]);
    let remote: Vec<String> = answer.candidates.iter().filter(|candidate| attempt.allows(candidate)).cloned().collect();
    if remote.is_empty() {
        log::info!("The answer through {channel} had no {attempt:?} candidates");
        return Ok(());
    }
    let remote_nat = if relays { Mapping::Unknown } else { answer.nat.into() };
    agent.add_remote(remote, remote_nat).await?;
    let answered = agent.join(dial.group.clone(), channel.clone(), answer.ufrag, answer.pwd).await?;
    log::info!("{attempt:?} through {channel}: answered {answered}");
    Ok(())
}

/// Leaves `offer` with every mailbox at once, and returns the first answer with the name of the mailbox it came through.
/// The other exchanges are dropped with the set, which stops them.
async fn first_answer(
    mailboxes: &[Arc<Mailbox>],
    offer: Ice,
    from: &str,
    to: &str,
) -> Result<(Ice, String), ClientError> {
    let mut exchanges = JoinSet::new();
    for mailbox in mailboxes {
        let (mailbox, offer) = (mailbox.clone(), offer.clone());
        let (from, to) = (from.to_owned(), to.to_owned());
        exchanges.spawn(async move {
            let answer = mailbox.exchange(offer, &from, &to).await;
            (mailbox.name(), answer)
        });
    }
    while let Some(joined) = exchanges.join_next().await {
        let Ok((name, answer)) = joined else { continue };
        match answer {
            Ok(answer) => return Ok((answer, name)),
            Err(error) => log::warn!("Exchanging offers through {name} failed: {error}"),
        }
    }
    Err(ClientError::NotResponding)
}

/// A fresh attempt ID: 16 random bytes as 32 lowercase hex characters, as the apps write them (section 11).
fn new_attempt() -> String {
    ring::rand::generate::<[u8; 16]>(&SystemRandom::new())
        .expect("random bytes")
        .expose()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
