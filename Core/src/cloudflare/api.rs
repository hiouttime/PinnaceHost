//! The parts of Cloudflare's API Pinnace uses, with one access token: the account, its D1 databases and its Realtime
//! TURN keys; and the TURN credentials a key's secret makes on Realtime's own API.

use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use url::Url;

use super::Error;
use super::http::{Body, excerpt, send};

const BASE: &str = "https://api.cloudflare.com/client/v4/";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Database {
    pub uuid: String,
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TurnKey {
    pub uid: String,
    pub name: String,
    /// Given only by the request that makes the key.
    pub secret: Option<String>,
}

/// One STUN or TURN server in WebRTC's `RTCIceServer` form, as a host lists them for reaching it (section 11). A STUN
/// server takes no sign-in, so it has neither `username` nor `credential`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct IceServerEntry {
    pub urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
}

impl IceServerEntry {
    /// A server as a person writes it on a line of its own: its URL, and for a TURN server the user name and password
    /// after it. None when it reads as neither.
    pub fn parse(line: &str) -> Option<Self> {
        let words: Vec<&str> = line.split_whitespace().collect();
        let (url, sign_in) = words.split_first()?;
        let (scheme, host) = url.split_once(':')?;
        let (username, credential) = match (scheme, sign_in) {
            ("stun", []) => (None, None),
            ("turn" | "turns", [username, credential]) => (Some((*username).to_owned()), Some((*credential).to_owned())),
            _ => return None,
        };
        let named = !host.is_empty() && !host.starts_with([':', '/', '?']);
        named.then(|| IceServerEntry { urls: vec![(*url).to_owned()], username, credential })
    }

    /// The entry as the core's ICE agent takes servers, one URL each.
    pub fn servers(&self) -> Vec<crate::transport::IceServer> {
        self.urls
            .iter()
            .map(|url| crate::transport::IceServer {
                url: url.clone(),
                username: self.username.clone().unwrap_or_default(),
                credential: self.credential.clone().unwrap_or_default(),
            })
            .collect()
    }

    pub fn is_relay(&self) -> bool {
        self.username.is_some() && self.credential.is_some() && self.urls.iter().any(|url| is_turn(url))
    }
}

fn is_turn(url: &str) -> bool {
    url.starts_with("turn:") || url.starts_with("turns:")
}

/// Public STUN servers both ends map their NAT with (section 11), none needing a sign-in: two in mainland China and
/// Cloudflare's, so a device on a Chinese carrier gets at least two answers from distinct IPs.
pub const STUN_SERVERS: [&str; 3] =
    ["stun:stun.hitv.com:3478", "stun:stun.chat.bilibili.com:3478", "stun:stun.cloudflare.com:3478"];

/// The public STUN servers as one entry.
pub fn stun_entry() -> IceServerEntry {
    IceServerEntry { urls: STUN_SERVERS.iter().map(|url| (*url).to_owned()).collect(), username: None, credential: None }
}

/// One entry per kind: every STUN URL once, in one entry, then each TURN entry with its sign-in, so two lists merged
/// for one attempt map the NAT once per server.
pub fn merged(entries: &[IceServerEntry]) -> Vec<IceServerEntry> {
    let mut stun: Vec<String> = Vec::new();
    let mut turn: Vec<IceServerEntry> = Vec::new();
    for entry in entries {
        for url in entry.urls.iter().filter(|url| url.starts_with("stun:")) {
            if !stun.contains(url) {
                stun.push(url.clone());
            }
        }
        let relays: Vec<String> =
            entry.urls.iter().filter(|url| is_turn(url)).cloned().collect();
        if !relays.is_empty() && entry.username.is_some() && entry.credential.is_some() {
            let relay = IceServerEntry { urls: relays, username: entry.username.clone(), credential: entry.credential.clone() };
            if !turn.contains(&relay) {
                turn.push(relay);
            }
        }
    }
    let mut out = Vec::new();
    if !stun.is_empty() {
        out.push(IceServerEntry { urls: stun, username: None, credential: None });
    }
    out.extend(turn);
    out
}

/// Whether a list has a TURN server with a sign-in, which is all a relay candidate needs.
pub(super) fn has_relay(entries: &[IceServerEntry]) -> bool {
    entries.iter().any(IceServerEntry::is_relay)
}

/// Cloudflare's API with one access token.
#[derive(Clone)]
pub struct Api {
    token: String,
}

impl std::fmt::Debug for Api {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Api")
    }
}

/// Every reply comes in this envelope; `result` is null on failure and for some deletions.
#[derive(Deserialize)]
struct Envelope<T> {
    success: bool,
    #[serde(default)]
    errors: Vec<Message>,
    result: Option<T>,
}

#[derive(Deserialize)]
struct Message {
    #[serde(default)]
    code: i64,
    message: String,
}

/// A statement's result: its rows, the only part used.
#[derive(Deserialize)]
struct QueryResult<T> {
    results: Vec<T>,
}

#[derive(Serialize)]
struct Query<'a> {
    sql: &'a str,
    params: &'a [String],
}

impl Api {
    pub fn new(token: String) -> Self {
        Api { token }
    }

    pub async fn accounts(&self) -> Result<Vec<Account>, Error> {
        self.required(self.call("GET", "accounts", &[], Body::None).await?)
    }

    pub async fn database(&self, name: &str, account: &Account) -> Result<Option<Database>, Error> {
        let databases: Vec<Database> =
            self.required(self.call("GET", &format!("accounts/{}/d1/database", account.id), &[("name", name)], Body::None).await?)?;
        Ok(databases.into_iter().find(|database| database.name == name))
    }

    pub async fn create_database(&self, name: &str, account: &Account) -> Result<Database, Error> {
        let body = json(&serde_json::json!({ "name": name }))?;
        self.required(self.call("POST", &format!("accounts/{}/d1/database", account.id), &[], body).await?)
    }

    pub async fn delete_database(&self, database: &Database, account: &Account) -> Result<(), Error> {
        let _: Option<serde::de::IgnoredAny> =
            self.call("DELETE", &format!("accounts/{}/d1/database/{}", account.id, database.uuid), &[], Body::None).await?;
        Ok(())
    }

    /// The rows `sql` gives, `?1`… bound to `params`. Several statements joined by semicolons run as one batch, their
    /// rows put together.
    pub async fn query<T: DeserializeOwned>(
        &self,
        sql: &str,
        params: &[String],
        database: &Database,
        account: &Account,
    ) -> Result<Vec<T>, Error> {
        let body = json(&Query { sql, params })?;
        let path = format!("accounts/{}/d1/database/{}/query", account.id, database.uuid);
        let results: Vec<QueryResult<T>> = self.required(self.call("POST", &path, &[], body).await?)?;
        Ok(results.into_iter().flat_map(|result| result.results).collect())
    }

    pub async fn turn_keys(&self, account: &Account) -> Result<Vec<TurnKey>, Error> {
        self.required(self.call("GET", &format!("accounts/{}/calls/turn_keys", account.id), &[], Body::None).await?)
    }

    pub async fn create_turn_key(&self, name: &str, account: &Account) -> Result<TurnKey, Error> {
        let body = json(&serde_json::json!({ "name": name }))?;
        self.required(self.call("POST", &format!("accounts/{}/calls/turn_keys", account.id), &[], body).await?)
    }

    pub async fn delete_turn_key(&self, uid: &str, account: &Account) -> Result<(), Error> {
        let _: Option<serde::de::IgnoredAny> =
            self.call("DELETE", &format!("accounts/{}/calls/turn_keys/{uid}", account.id), &[], Body::None).await?;
        Ok(())
    }

    /// The data a GraphQL Analytics query gives, `$name`s bound to `variables`.
    pub async fn graphql<T: DeserializeOwned>(&self, query: &str, variables: serde_json::Value) -> Result<T, Error> {
        let url = Url::parse(BASE).and_then(|base| base.join("graphql")).map_err(|error| Error::Malformed(error.to_string()))?;
        let body = json(&serde_json::json!({ "query": query, "variables": variables }))?;
        let (_, reply) = send("POST", &url, Some(&self.token), body).await?;
        data_of(&reply)
    }

    /// The result in a reply's envelope, or the errors Cloudflare gave instead.
    async fn call<T: DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        query: &[(&str, &str)],
        body: Body,
    ) -> Result<Option<T>, Error> {
        let mut url = Url::parse(BASE).and_then(|base| base.join(path)).map_err(|error| Error::Malformed(error.to_string()))?;
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        let (_, reply) = send(method, &url, Some(&self.token), body).await?;
        result_of(&reply)
    }

    fn required<T>(&self, result: Option<T>) -> Result<T, Error> {
        result.ok_or_else(|| Error::Malformed("The reply has no result".into()))
    }
}

/// The result in an envelope, or Cloudflare's errors.
fn result_of<T: DeserializeOwned>(reply: &[u8]) -> Result<Option<T>, Error> {
    let envelope: Envelope<T> = serde_json::from_slice(reply).map_err(|_| Error::Malformed(excerpt(reply)))?;
    if !envelope.success {
        let errors: Vec<String> = envelope.errors.iter().map(|error| format!("{} ({})", error.message, error.code)).collect();
        return Err(Error::Denied(errors.join("; ")));
    }
    Ok(envelope.result)
}

/// GraphQL's own envelope.
#[derive(Deserialize)]
struct GraphqlReply<T> {
    data: Option<T>,
    errors: Option<Vec<Message>>,
}

/// The data in a GraphQL reply, or the errors it gave instead.
fn data_of<T: DeserializeOwned>(reply: &[u8]) -> Result<T, Error> {
    let parsed: Option<GraphqlReply<T>> = serde_json::from_slice(reply).ok();
    let errors: Vec<&str> =
        parsed.iter().flat_map(|parsed| parsed.errors.iter().flatten()).map(|error| error.message.as_str()).collect();
    if !errors.is_empty() {
        return Err(Error::Denied(errors.join("; ")));
    }
    parsed.and_then(|parsed| parsed.data).ok_or_else(|| Error::Malformed(excerpt(reply)))
}

fn json(value: &impl Serialize) -> Result<Body, Error> {
    serde_json::to_vec(value).map(Body::Json).map_err(|error| Error::Malformed(error.to_string()))
}

#[derive(Deserialize)]
struct GeneratedServers {
    #[serde(rename = "iceServers")]
    ice_servers: Vec<IceServerEntry>,
}

/// Short-lived TURN credentials lasting `ttl`, made with the secret of the TURN key `key` on Realtime's own API.
pub async fn generate_ice_servers(key: &str, secret: &str, ttl: Duration) -> Result<Vec<IceServerEntry>, Error> {
    let url = Url::parse(&format!("https://rtc.live.cloudflare.com/v1/turn/keys/{key}/credentials/generate-ice-servers"))
        .map_err(|error| Error::Malformed(error.to_string()))?;
    let body = json(&serde_json::json!({ "ttl": ttl.as_secs() }))?;
    let (status, reply) = send("POST", &url, Some(secret), body).await?;
    let servers: Option<GeneratedServers> = serde_json::from_slice(&reply).ok();
    match servers {
        Some(servers) if status == 201 => Ok(servers.ice_servers),
        _ => Err(Error::Denied(excerpt(&reply))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_envelope_gives_its_result_or_its_errors() {
        let ok: Option<Vec<Account>> =
            result_of(br#"{"success":true,"errors":[],"messages":[],"result":[{"id":"a1","name":"Ann"}]}"#).unwrap();
        assert_eq!(ok.unwrap(), vec![Account { id: "a1".into(), name: "Ann".into() }]);
        let denied = result_of::<Vec<Account>>(br#"{"success":false,"errors":[{"code":7003,"message":"No route"}],"result":null}"#);
        assert!(matches!(denied, Err(Error::Denied(reason)) if reason == "No route (7003)"));
        assert!(matches!(result_of::<Vec<Account>>(b"<html>"), Err(Error::Malformed(_))));
    }

    #[test]
    fn merging_lists_each_stun_url_once_and_keeps_turn_entries_with_a_sign_in() {
        let turn = IceServerEntry {
            urls: vec!["turn:turn.cloudflare.com:3478?transport=udp".into()],
            username: Some("u".into()),
            credential: Some("c".into()),
        };
        let unsigned = IceServerEntry { urls: vec!["turn:other:3478".into()], username: None, credential: None };
        let merged = merged(&[stun_entry(), unsigned, stun_entry(), turn.clone(), turn.clone()]);
        assert_eq!(merged, vec![stun_entry(), turn]);
        assert!(has_relay(&merged));
        assert!(!has_relay(&[stun_entry()]));
    }

    #[test]
    fn a_graphql_reply_gives_its_data_or_its_errors() {
        let data: Vec<u8> = data_of(br#"{"data":[1,2],"errors":null}"#).unwrap();
        assert_eq!(data, vec![1, 2]);
        let denied = data_of::<Vec<u8>>(br#"{"data":null,"errors":[{"message":"no access"}]}"#);
        assert!(matches!(denied, Err(Error::Denied(reason)) if reason == "no access"));
        assert!(matches!(data_of::<Vec<u8>>(b"<html>"), Err(Error::Malformed(_))));
    }

    #[test]
    fn a_server_is_read_as_a_person_writes_it() {
        let relay = IceServerEntry::parse(" turns:relay.example.com:5349?transport=tcp  me secret ").unwrap();
        assert_eq!(relay.urls, ["turns:relay.example.com:5349?transport=tcp"]);
        assert_eq!((relay.username.as_deref(), relay.credential.as_deref()), (Some("me"), Some("secret")));
        assert!(IceServerEntry::parse("stun:stun.example.com:3478").is_some());
        for wrong in ["", "relay.example.com", "turn:relay.example.com", "turn: me secret", "https://example.com"] {
            assert_eq!(IceServerEntry::parse(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn a_stun_entry_is_written_without_a_sign_in() {
        let written = serde_json::to_string(&IceServerEntry { urls: vec!["stun:a:3478".into()], username: None, credential: None })
            .unwrap();
        assert_eq!(written, r#"{"urls":["stun:a:3478"]}"#);
    }
}
