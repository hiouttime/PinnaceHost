//! The D1 database every device signed in to the account shares to connect from afar (section 11): a phone leaves an
//! offer in it for a host, and the host its answer, both named by their device keys. Only a host makes or deletes it;
//! a phone only finds it. The tables and statements are the ones the Mac host uses, so either host's mailbox serves
//! both.

use std::time::Duration;

use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};

use super::api::{Account, Api, Database, IceServerEntry};
use super::Error;

/// How long an uncollected signal lives in a mailbox before cleanup clears it away, in seconds.
pub const SIGNAL_LIFETIME: u64 = 300;
/// How often a host with remote access on writes its row, to say it still answers there.
pub(super) const HEARTBEAT: Duration = Duration::from_secs(60);
/// How long since a host's row was last written before a phone counts the host gone and leaves its mailbox out of a
/// dial: three heartbeats missed, as when the host was switched off or signed out without taking itself off the list.
const STALE_AFTER: Duration = HEARTBEAT.saturating_mul(3);

/// How an end's NAT maps its sockets, as the STUN servers saw it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SignalMapping {
    Independent,
    Dependent,
    Unknown,
}

impl From<crate::transport::Mapping> for SignalMapping {
    fn from(mapping: crate::transport::Mapping) -> Self {
        match mapping {
            crate::transport::Mapping::Independent => SignalMapping::Independent,
            crate::transport::Mapping::Dependent => SignalMapping::Dependent,
            crate::transport::Mapping::Unknown => SignalMapping::Unknown,
        }
    }
}

impl From<SignalMapping> for crate::transport::Mapping {
    fn from(mapping: SignalMapping) -> Self {
        match mapping {
            SignalMapping::Independent => crate::transport::Mapping::Independent,
            SignalMapping::Dependent => crate::transport::Mapping::Dependent,
            SignalMapping::Unknown => crate::transport::Mapping::Unknown,
        }
    }
}

/// One end's side of an attempt: the attempt it belongs to, the end's ICE credentials, all its candidates, and its NAT
/// mapping.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ice {
    pub attempt: String,
    pub ufrag: String,
    pub pwd: String,
    pub candidates: Vec<String>,
    pub nat: SignalMapping,
}

impl Ice {
    /// Whether the end gathered relay candidates: only then is it worth the other end asking its TURN server for one.
    pub fn has_relay_candidates(&self) -> bool {
        self.candidates.iter().any(|candidate| candidate.contains(" typ relay"))
    }
}

/// A signal's body, one JSON object whose `type` says which, beside the fields both kinds carry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum SignalBody {
    /// From a client, opening an attempt.
    Offer(Ice),
    /// From the host, answering the offer.
    Answer(Ice),
}

/// A signal delivered to its recipient, with the sender's device key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignalEnvelope {
    pub sender: String,
    pub body: SignalBody,
}

/// A host as the mailbox lists it for the phones signed in to the account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountHost {
    pub key: String,
    pub name: String,
    /// At most three names or IP addresses where it answers on its own network.
    pub addresses: Vec<String>,
}

/// The mailbox: the database, in the account it is in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mailbox {
    pub account: Account,
    pub database: Database,
}

#[derive(Deserialize)]
struct SignalRow {
    id: i64,
    sender: String,
    recipient: String,
    body: String,
}

impl SignalRow {
    /// The signal, or nil when its body can't be read, which the recipient ignores (section 11).
    fn envelope(&self) -> Option<SignalEnvelope> {
        serde_json::from_str(&self.body).ok().map(|body| SignalEnvelope { sender: self.sender.clone(), body })
    }
}

#[derive(Deserialize)]
struct IceServersRow {
    #[serde(rename = "iceServers")]
    ice_servers: String,
    /// When the host last wrote its row. Compatibility: none from a host before the heartbeat, which leaves it out or
    /// has no such column, and such a host counts as there. Goes in a later version, for `age: i64`.
    seen: Option<i64>,
    now: i64,
}

#[derive(Deserialize)]
struct HostRow {
    key: String,
    name: String,
    addresses: String,
}

impl Mailbox {
    pub const DATABASE_NAME: &str = "pinnace";

    pub const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS signal (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  recipient TEXT NOT NULL,
  sender TEXT NOT NULL,
  body TEXT NOT NULL,
  created INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS signal_recipient ON signal (recipient);
CREATE INDEX IF NOT EXISTS signal_created ON signal (created);
CREATE TABLE IF NOT EXISTS host (
  key TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  addresses TEXT NOT NULL,
  iceServers TEXT NOT NULL,
  seen INTEGER
)";

    /// The mailbox a host made in the first account the sign-in can see; none when no host has made one yet.
    pub async fn find(api: &Api) -> Result<Option<Mailbox>, Error> {
        let account = api.accounts().await?.into_iter().next().ok_or(Error::NoAccount)?;
        Ok(api.database(Self::DATABASE_NAME, &account).await?.map(|database| Mailbox { account, database }))
    }

    /// Takes the signals waiting for `recipient` out of the mailbox, oldest first, in one statement that also deletes
    /// any signal older than `SIGNAL_LIFETIME`, which no one is coming for. A signal that can't be read is dropped.
    pub async fn take_signals(&self, recipient: &str, api: &Api) -> Result<Vec<SignalEnvelope>, Error> {
        let sql = format!(
            "DELETE FROM signal WHERE recipient = ?1 OR created < unixepoch() - {SIGNAL_LIFETIME} RETURNING id, sender, recipient, body"
        );
        let mut rows: Vec<SignalRow> = api.query(&sql, &[recipient.to_owned()], &self.database, &self.account).await?;
        rows.retain(|row| row.recipient == recipient);
        rows.sort_by_key(|row| row.id);
        Ok(rows.iter().filter_map(SignalRow::envelope).collect())
    }

    /// Takes the answer to `attempt` out of the mailbox for `recipient`, if one is there. Only that answer goes:
    /// attempts that wait together share the recipient, and taking every signal would drop the answers to the others.
    /// Signals older than `SIGNAL_LIFETIME` go too, as in `take_signals`.
    pub async fn take_answer(&self, attempt: &str, recipient: &str, api: &Api) -> Result<Option<Ice>, Error> {
        let sql = format!(
            "DELETE FROM signal WHERE (recipient = ?1 AND json_extract(body, '$.attempt') = ?2) OR created < unixepoch() - {SIGNAL_LIFETIME} RETURNING id, sender, recipient, body"
        );
        let rows: Vec<SignalRow> =
            api.query(&sql, &[recipient.to_owned(), attempt.to_owned()], &self.database, &self.account).await?;
        Ok(rows.iter().filter(|row| row.recipient == recipient).filter_map(SignalRow::envelope).find_map(|envelope| {
            match envelope.body {
                SignalBody::Answer(answer) if answer.attempt == attempt => Some(answer),
                _ => None,
            }
        }))
    }

    /// Leaves `body` in the mailbox for `recipient`.
    pub async fn send(&self, body: &SignalBody, sender: &str, recipient: &str, api: &Api) -> Result<(), Error> {
        let body = serde_json::to_string(body).map_err(|error| Error::Malformed(error.to_string()))?;
        let _: Vec<IgnoredAny> = api
            .query(
                "INSERT INTO signal (recipient, sender, body, created) VALUES (?1, ?2, ?3, unixepoch())",
                &[recipient.to_owned(), sender.to_owned(), body],
                &self.database,
                &self.account,
            )
            .await?;
        Ok(())
    }

    /// Lists `host` as one phones can ask through the mailbox, with the STUN and TURN servers they may use to reach it,
    /// making the tables first when there are none: a host does this when it starts remote access, every hour after
    /// with fresh TURN credentials, and every `HEARTBEAT` between, so its row follows its name and addresses and its
    /// `seen` says it still answers.
    pub async fn register(&self, host: &AccountHost, ice_servers: &[IceServerEntry], api: &Api) -> Result<(), Error> {
        let addresses: Vec<&String> = host.addresses.iter().take(3).collect();
        let params = [
            host.key.clone(),
            host.name.clone(),
            serde_json::to_string(&addresses).map_err(|error| Error::Malformed(error.to_string()))?,
            serde_json::to_string(ice_servers).map_err(|error| Error::Malformed(error.to_string()))?,
        ];
        let insert = "INSERT INTO host (key, name, addresses, iceServers, seen) VALUES (?1, ?2, ?3, ?4, unixepoch()) ON CONFLICT (key) DO UPDATE SET \
                      name = excluded.name, addresses = excluded.addresses, iceServers = excluded.iceServers, seen = excluded.seen";
        let fix = match api.query::<IgnoredAny>(insert, &params, &self.database, &self.account).await {
            Err(Error::Denied(reason)) if reason.to_lowercase().contains("no such table") => Self::SCHEMA,
            // Compatibility: a table made before the heartbeat has no `seen`, so it gets one. Goes in a later version.
            Err(Error::Denied(reason)) if reason.to_lowercase().contains("no column named seen") => {
                "ALTER TABLE host ADD COLUMN seen INTEGER"
            }
            result => return result.map(|_| ()),
        };
        let _: Vec<IgnoredAny> = api.query(fix, &[], &self.database, &self.account).await?;
        let _: Vec<IgnoredAny> = api.query(insert, &params, &self.database, &self.account).await?;
        Ok(())
    }

    /// The STUN and TURN servers the host known by `key` listed for reaching it; none when it isn't listed, or hasn't
    /// written its row for `STALE_AFTER`.
    pub async fn ice_servers(&self, key: &str, api: &Api) -> Result<Option<Vec<IceServerEntry>>, Error> {
        // Compatibility: `*` rather than `unixepoch() - seen AS age`, so a table no host has added `seen` to yet still
        // reads. Goes in a later version.
        let select = "SELECT *, unixepoch() AS now FROM host WHERE key = ?1";
        let rows: Vec<IceServersRow> = api.query(select, &[key.to_owned()], &self.database, &self.account).await?;
        let Some(row) = rows.first() else { return Ok(None) };
        if let Some(seen) = row.seen
            && row.now - seen > STALE_AFTER.as_secs() as i64
        {
            log::info!("Cloudflare: the host last wrote its row {} s ago, so this mailbox is left out", row.now - seen);
            return Ok(None);
        }
        serde_json::from_str(&row.ice_servers).map(Some).map_err(|error| Error::Malformed(error.to_string()))
    }

    /// Takes the host known by `key` off the list.
    pub async fn unregister(&self, key: &str, api: &Api) -> Result<(), Error> {
        let _: Vec<IgnoredAny> =
            api.query("DELETE FROM host WHERE key = ?1", &[key.to_owned()], &self.database, &self.account).await?;
        Ok(())
    }

    /// The hosts that can be asked through the mailbox, leaving out a row that can't be read.
    pub async fn hosts(&self, api: &Api) -> Result<Vec<AccountHost>, Error> {
        let rows: Vec<HostRow> = api.query("SELECT key, name, addresses FROM host", &[], &self.database, &self.account).await?;
        Ok(rows
            .into_iter()
            .filter_map(|row| {
                let addresses = serde_json::from_str(&row.addresses).ok()?;
                Some(AccountHost { key: row.key, name: row.name, addresses })
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_signal_is_written_and_read_as_the_mac_and_the_phone_write_it() {
        // As the Swift `SignalBody` encodes it: `type` beside the fields, slashes escaped by JSONEncoder.
        let swift = r#"{"type":"offer","attempt":"0a1b","ufrag":"uf","pwd":"p\/w","candidates":["candidate:1 1 udp 1 192.0.2.1 5000 typ host"],"nat":"dependent"}"#;
        let body: SignalBody = serde_json::from_str(swift).unwrap();
        let SignalBody::Offer(ice) = &body else { panic!("not an offer: {body:?}") };
        assert_eq!(ice.pwd, "p/w");
        assert_eq!(ice.nat, SignalMapping::Dependent);
        assert!(!ice.has_relay_candidates());
        let answer = serde_json::to_value(SignalBody::Answer(ice.clone())).unwrap();
        assert_eq!(answer["type"], "answer");
        assert_eq!(answer["nat"], "dependent");
        assert_eq!(answer["candidates"][0], "candidate:1 1 udp 1 192.0.2.1 5000 typ host");
    }

    #[test]
    fn a_signal_that_cannot_be_read_is_dropped() {
        let row = |body: &str| SignalRow { id: 1, sender: "s".into(), recipient: "r".into(), body: body.into() };
        assert!(row("not json").envelope().is_none());
        assert!(row(r#"{"type":"hello","attempt":"a","ufrag":"u","pwd":"p","candidates":[],"nat":"unknown"}"#).envelope().is_none());
        assert!(row(r#"{"type":"offer","attempt":"a","ufrag":"u","pwd":"p","candidates":[]}"#).envelope().is_none());
        assert!(row(r#"{"type":"offer","attempt":"a","ufrag":"u","pwd":"p","candidates":[],"nat":"unknown"}"#).envelope().is_some());
    }
}
