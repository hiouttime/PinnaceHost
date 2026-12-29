//! What a host keeps in the person's Cloudflare account to be reached from afar: the mailbox every device signed in
//! to the account shares, and a Realtime TURN key of its own, to relay through when neither a direct path nor hole
//! punching works.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::Error;
use super::api::{Account, Api, Database, IceServerEntry, generate_ice_servers};
use super::mailbox::Mailbox;

/// How long the TURN credentials a host lists last; it lists fresh ones every hour.
const TURN_CREDENTIALS: Duration = Duration::from_secs(86_400);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteAccount {
    pub account: Account,
    pub database: Database,
    pub turn_key: TurnKeySecret,
}

/// A TURN key with its secret, which Cloudflare gives only when it makes the key.
#[derive(Clone, Serialize, Deserialize)]
pub struct TurnKeySecret {
    pub uid: String,
    pub name: String,
    pub secret: String,
}

impl std::fmt::Debug for TurnKeySecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TurnKeySecret").field("uid", &self.uid).field("name", &self.name).finish_non_exhaustive()
    }
}

impl RemoteAccount {
    pub fn mailbox(&self) -> Mailbox {
        Mailbox { account: self.account.clone(), database: self.database.clone() }
    }

    /// The name of a host's TURN key, by which it finds a key it lost the secret to: "Pinnace Mac 1a2b3c4d", or
    /// "Pinnace PC …", after the first 8 characters of its device key.
    pub fn turn_key_name(kind: &str, device_key: &str) -> String {
        format!("Pinnace {kind} {}", device_key.chars().take(8).collect::<String>())
    }

    /// Finds or makes the mailbox, and makes the TURN key named `turn_key_name`, in the first account the sign-in can
    /// see. A key's secret comes only with the request that makes it, so a host that lost it makes its key again.
    /// The mailbox's tables come with the host's first `Mailbox::register`.
    pub async fn set_up(api: &Api, turn_key_name: &str) -> Result<RemoteAccount, Error> {
        let account = api.accounts().await?.into_iter().next().ok_or(Error::NoAccount)?;
        let database = match api.database(Mailbox::DATABASE_NAME, &account).await? {
            Some(database) => database,
            None => api.create_database(Mailbox::DATABASE_NAME, &account).await?,
        };
        for key in api.turn_keys(&account).await? {
            if key.name == turn_key_name {
                api.delete_turn_key(&key.uid, &account).await?;
            }
        }
        let key = api.create_turn_key(turn_key_name, &account).await?;
        let secret = key.secret.ok_or_else(|| Error::Malformed("The new TURN key has no secret".into()))?;
        Ok(RemoteAccount { account, database, turn_key: TurnKeySecret { uid: key.uid, name: key.name, secret } })
    }

    /// Takes away this host's TURN key and its row in the mailbox, or the whole mailbox when `deleting_database`,
    /// which every device of the account shares.
    pub async fn tear_down(&self, api: &Api, device_key: &str, deleting_database: bool) -> Result<(), Error> {
        api.delete_turn_key(&self.turn_key.uid, &self.account).await?;
        if deleting_database {
            return api.delete_database(&self.database, &self.account).await;
        }
        self.mailbox().unregister(device_key, api).await
    }

    /// This host's TURN servers with credentials lasting a day, by UDP and, for networks that carry none, by TLS on port
    /// 443 (section 11). Their other URLs are left out: the more ways to one server, the more allocations nobody uses,
    /// and on UDP port 443 nothing answers, which holds gathering open until its retransmissions run out.
    pub async fn turn_servers(&self) -> Result<Vec<IceServerEntry>, Error> {
        let made = generate_ice_servers(&self.turn_key.uid, &self.turn_key.secret, TURN_CREDENTIALS).await?;
        Ok(relays(made))
    }
}

fn relays(servers: Vec<IceServerEntry>) -> Vec<IceServerEntry> {
    servers
        .into_iter()
        .map(|server| IceServerEntry {
            urls: server
                .urls
                .into_iter()
                .filter(|url| match url.starts_with("turns:") {
                    true => url.contains(":443?"),
                    false => url.starts_with("turn:") && url.contains("transport=udp") && !url.contains(":443?"),
                })
                .collect(),
            ..server
        })
        .filter(|server| !server.urls.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_turn_server_is_listed_by_udp_and_by_tls_on_port_443() {
        let made = vec![
            IceServerEntry { urls: vec!["stun:stun.cloudflare.com:3478".into()], username: None, credential: None },
            IceServerEntry {
                urls: vec![
                    "stun:stun.cloudflare.com:3478".into(),
                    "turn:turn.cloudflare.com:3478?transport=udp".into(),
                    "turn:turn.cloudflare.com:3478?transport=tcp".into(),
                    "turns:turn.cloudflare.com:5349?transport=tcp".into(),
                    "turns:turn.cloudflare.com:443?transport=tcp".into(),
                    "turn:turn.cloudflare.com:443?transport=udp".into(),
                ],
                username: Some("u".into()),
                credential: Some("c".into()),
            },
        ];
        let relays = super::relays(made);
        assert_eq!(relays.len(), 1);
        assert_eq!(relays[0].urls, ["turn:turn.cloudflare.com:3478?transport=udp", "turns:turn.cloudflare.com:443?transport=tcp"]);
        assert_eq!(relays[0].username.as_deref(), Some("u"));
    }

    #[test]
    fn a_hosts_turn_key_is_named_for_its_kind_and_key() {
        assert_eq!(RemoteAccount::turn_key_name("PC", "abcdef0123456789"), "Pinnace PC abcdef01");
    }
}
