//! Signing in to the person's Cloudflare account with the Authorization Code flow and PKCE, which Cloudflare requires
//! of native apps: there is no client secret, and the code comes back to a listener on 127.0.0.1 (RFC 8252), which
//! Cloudflare matches whatever its port, so long as it has no path, or to a page the client registered, which hands it
//! on to a phone's own scheme. The client must allow the `refresh_token` grant and the `offline_access` scope, or
//! every sign-in lasts only as long as its first access token.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use url::Url;
use url::form_urlencoded;

use super::Error;
use super::http::{Body, excerpt, send};

/// The scopes every Pinnace device asks for: the account and its usage, D1 for the mailbox, Realtime for TURN, and
/// refresh tokens.
pub const DEFAULT_SCOPES: [&str; 7] =
    ["account-settings.read", "account-analytics.read", "d1.read", "d1.write", "realtime.read", "realtime.write", "offline_access"];

const AUTHORIZE: &str = "https://dash.cloudflare.com/oauth2/auth";
const TOKEN: &str = "https://dash.cloudflare.com/oauth2/token";
const REVOKE: &str = "https://dash.cloudflare.com/oauth2/revoke";
/// How long a connection to the redirect listener may take to send its request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_REQUEST: usize = 16 * 1024;

/// A sign-in: the access token the API takes, and the refresh token that gets the next one.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: String,
    /// When the access token expires, in seconds since 1970.
    pub expiry: u64,
}

impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tokens").field("expiry", &self.expiry).finish_non_exhaustive()
    }
}

impl Tokens {
    /// Whether the access token still has a minute left.
    pub fn is_fresh(&self) -> bool {
        self.expiry > now() + 60
    }
}

/// The page the browser shows once Cloudflare sends it back to 127.0.0.1, in the language the host speaks to the person
/// in: its BCP 47 tag, and a title and a line for a sign-in that worked and for one that didn't.
#[derive(Debug, Clone)]
pub struct RedirectPage {
    pub language: String,
    pub signed_in_title: String,
    pub signed_in_detail: String,
    pub not_signed_in_title: String,
    pub not_signed_in_detail: String,
}

impl RedirectPage {
    /// The page for a request with `query`; Cloudflare's reason shows under a sign-in that didn't work.
    fn html(&self, query: Option<&HashMap<String, String>>) -> String {
        let signed_in = query.is_some_and(|query| query.contains_key("code"));
        let (title, detail, status) = if signed_in {
            (&self.signed_in_title, &self.signed_in_detail, "ok")
        } else {
            (&self.not_signed_in_title, &self.not_signed_in_detail, "warn")
        };
        let reason = query
            .filter(|_| !signed_in)
            .and_then(|query| query.get("error_description").or_else(|| query.get("error")))
            .map_or_else(String::new, |reason| format!("<p class=\"reason\">{}</p>", escape_html(reason)));
        include_str!("redirect.html")
            .replace("{language}", &self.language)
            .replace("{title}", &escape_html(title))
            .replace("{detail}", &escape_html(detail))
            .replace("{status}", status)
            .replace("{reason}", &reason)
    }
}

/// The OAuth client of a build: its id, which an open-source build without one of its own doesn't have.
#[derive(Debug, Clone)]
pub struct OAuth {
    client_id: String,
    scopes: Vec<String>,
    token_endpoint: Url,
}

#[derive(Deserialize)]
struct TokenReply {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: u64,
}

/// The token endpoint turning a request down (RFC 6749 section 5.2).
#[derive(Deserialize)]
struct Refusal {
    error: String,
    #[serde(default)]
    error_description: String,
}

impl OAuth {
    pub fn new(client_id: String) -> Self {
        OAuth {
            client_id,
            scopes: DEFAULT_SCOPES.iter().map(|scope| (*scope).to_owned()).collect(),
            token_endpoint: Url::parse(TOKEN).expect("the token endpoint is a URL"),
        }
    }

    #[cfg(test)]
    pub(super) fn with_token_endpoint(url: &str) -> Self {
        OAuth { token_endpoint: Url::parse(url).unwrap(), ..OAuth::new("client".into()) }
    }

    /// Signs in with the redirect to 127.0.0.1: `open` shows the person Cloudflare's consent page in their browser,
    /// and the tokens come once they allow it, the browser then showing `page`. Waits until then; dropping the future
    /// gives up.
    pub async fn sign_in(&self, page: RedirectPage, open: impl FnOnce(&str)) -> Result<Tokens, Error> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.map_err(|error| Error::Network(error.to_string()))?;
        let port = listener.local_addr().map_err(|error| Error::Network(error.to_string()))?.port();
        let pending = self.sign_in_at(&format!("http://127.0.0.1:{port}"));
        open(&pending.url);
        let query = wait_for_redirect(listener, &pending.state, page).await?;
        pending.finish(&query).await
    }

    /// Starts a sign-in with Cloudflare coming back to `redirect`, which the client must have registered exactly: the
    /// person is shown the consent page at the sign-in's `url`, and `finish_at` takes the URL the redirect ended at.
    pub fn sign_in_at(&self, redirect: &str) -> PendingSignIn {
        let verifier = random_string();
        let state = random_string();
        PendingSignIn {
            url: self.authorize_url(redirect, &challenge(&verifier), &state),
            oauth: self.clone(),
            redirect: redirect.to_owned(),
            verifier,
            state,
        }
    }

    /// New tokens for `tokens`, whose refresh token Cloudflare replaces with each use.
    pub async fn refresh(&self, tokens: &Tokens) -> Result<Tokens, Error> {
        self.request_tokens(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", &tokens.refresh_token),
            ("client_id", &self.client_id),
        ])
        .await
    }

    /// Ends the sign-in on Cloudflare's side; the refresh token takes its access tokens with it.
    pub async fn revoke(&self, tokens: &Tokens) {
        let form = form(&[
            ("token", &tokens.refresh_token),
            ("token_type_hint", "refresh_token"),
            ("client_id", &self.client_id),
        ]);
        if let Ok(url) = Url::parse(REVOKE) {
            let _ = send("POST", &url, None, Body::Form(form)).await;
        }
    }

    fn authorize_url(&self, redirect: &str, challenge: &str, state: &str) -> String {
        let mut url = Url::parse(AUTHORIZE).expect("the authorize endpoint is a URL");
        url.query_pairs_mut()
            .append_pair("client_id", &self.client_id)
            .append_pair("response_type", "code")
            .append_pair("redirect_uri", redirect)
            .append_pair("scope", &self.scopes.join(" "))
            .append_pair("state", state)
            .append_pair("code_challenge", challenge)
            .append_pair("code_challenge_method", "S256");
        url.into()
    }

    async fn request_tokens(&self, fields: &[(&str, &str)]) -> Result<Tokens, Error> {
        let (status, reply) = send("POST", &self.token_endpoint, None, Body::Form(form(fields))).await?;
        if status != 200 {
            return Err(refusal(&reply));
        }
        // The parser's words, not the reply's: the reply may hold tokens, and errors go to the log.
        let granted: TokenReply = serde_json::from_slice(&reply).map_err(|error| Error::Malformed(error.to_string()))?;
        let given = fields.iter().find(|(name, _)| *name == "refresh_token").map(|(_, value)| (*value).to_owned());
        let refresh_token = granted.refresh_token.or(given).ok_or(Error::NoRefreshToken)?;
        Ok(Tokens { access_token: granted.access_token, refresh_token, expiry: now() + granted.expires_in })
    }
}

/// What a reply other than 200 from the token endpoint means. Only a grant that no longer holds ends the sign-in:
/// Cloudflare's server, Ory Hydra, says `invalid_grant` for one that is unknown, expired or revoked, and in some
/// versions `token_inactive` for a refresh token already used. An error page or a busy server says nothing about it.
fn refusal(reply: &[u8]) -> Error {
    let Ok(refusal) = serde_json::from_slice::<Refusal>(reply) else { return Error::Malformed(excerpt(reply)) };
    let reason = format!("{}: {}", refusal.error, refusal.error_description);
    match refusal.error.as_str() {
        "invalid_grant" | "token_inactive" => Error::SignInExpired(reason),
        _ => Error::Denied(reason),
    }
}

/// A sign-in waiting for the person on Cloudflare's consent page, at `url`.
pub struct PendingSignIn {
    pub url: String,
    oauth: OAuth,
    redirect: String,
    verifier: String,
    state: String,
}

impl PendingSignIn {
    /// The tokens, from the URL the redirect ended at: the page at the redirect, or the app's own scheme once that page
    /// handed it on with the same query.
    pub async fn finish_at(&self, callback: &str) -> Result<Tokens, Error> {
        let url = Url::parse(callback).map_err(|error| Error::Malformed(error.to_string()))?;
        self.finish(&url.query_pairs().into_owned().collect()).await
    }

    async fn finish(&self, query: &HashMap<String, String>) -> Result<Tokens, Error> {
        // Checked before the error too: a redirect with another state didn't come from this request.
        if query.get("state") != Some(&self.state) {
            return Err(Error::Malformed("The redirect's state isn't this sign-in's".into()));
        }
        if let Some(error) = query.get("error") {
            return Err(Error::Denied(query.get("error_description").unwrap_or(error).clone()));
        }
        let code = query.get("code").ok_or_else(|| Error::Malformed("The redirect has no authorization code".into()))?;
        self.oauth
            .request_tokens(&[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", &self.redirect),
                ("code_verifier", &self.verifier),
                ("client_id", &self.oauth.client_id),
            ])
            .await
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs())
}

fn form(fields: &[(&str, &str)]) -> String {
    form_urlencoded::Serializer::new(String::new()).extend_pairs(fields).finish()
}

/// PKCE's S256 code challenge for `verifier` (RFC 7636 section 4.2).
fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes()))
}

/// 32 random bytes in base64url: 43 characters, as long as RFC 7636 asks of a verifier and enough for a state.
fn random_string() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Waits for the browser to come back to the listener with the redirect that carries `state`, answering every request
/// with `page`.
async fn wait_for_redirect(
    listener: TcpListener,
    state: &str,
    page: RedirectPage,
) -> Result<HashMap<String, String>, Error> {
    let (queries, mut received) = mpsc::unbounded_channel();
    let page = Arc::new(page);
    let accepting = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let queries = queries.clone();
            let page = Arc::clone(&page);
            // Each on its own: a browser opens connections it sends nothing on.
            tokio::spawn(async move {
                if let Some(query) = answer(stream, &page).await {
                    let _ = queries.send(query);
                }
            });
        }
    });
    let result = loop {
        match received.recv().await {
            Some(query) if query.get("state").map(String::as_str) == Some(state) => break Ok(query),
            Some(_) => continue,
            None => break Err(Error::Network("the redirect listener stopped".into())),
        }
    };
    accepting.abort();
    result
}

/// Reads one request and answers it: the query of its target, if it has one.
async fn answer(mut stream: TcpStream, page: &RedirectPage) -> Option<HashMap<String, String>> {
    let mut request = Vec::new();
    let read = tokio::time::timeout(REQUEST_TIMEOUT, async {
        let mut chunk = [0u8; 2048];
        while !request.windows(4).any(|window| window == b"\r\n\r\n") && request.len() < MAX_REQUEST {
            let read = stream.read(&mut chunk).await.ok()?;
            if read == 0 {
                break;
            }
            request.extend_from_slice(&chunk[..read]);
        }
        Some(())
    })
    .await;
    if !matches!(read, Ok(Some(()))) {
        return None;
    }
    let request = String::from_utf8_lossy(&request);
    if request.starts_with("GET /favicon.ico") {
        let _ = stream.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n").await;
        return None;
    }
    let query = query_of(&request);
    let page = page.html(query.as_ref());
    let reply = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",
        page.len()
    );
    let _ = stream.write_all(reply.as_bytes()).await;
    let _ = stream.shutdown().await;
    query
}

/// The query items of a request's target, from `GET /?code=…&state=… HTTP/1.1`.
fn query_of(request: &str) -> Option<HashMap<String, String>> {
    let line = request.lines().next()?;
    let mut parts = line.split(' ');
    if parts.next()? != "GET" {
        return None;
    }
    let (_, query) = parts.next()?.split_once('?')?;
    let mut items = HashMap::new();
    for (name, value) in form_urlencoded::parse(query.as_bytes()) {
        items.entry(name.into_owned()).or_insert_with(|| value.into_owned());
    }
    (!items.is_empty()).then_some(items)
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_challenge_is_rfc_7636s() {
        assert_eq!(challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
        assert_eq!(random_string().len(), 43);
    }

    #[test]
    fn the_authorize_url_asks_for_every_scope_with_pkce() {
        let url = Url::parse(&OAuth::new("client".into()).authorize_url("http://127.0.0.1:5000", "ch", "st")).unwrap();
        let query: HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(query["redirect_uri"], "http://127.0.0.1:5000");
        assert_eq!(query["scope"].split(' ').count(), DEFAULT_SCOPES.len());
        assert_eq!(query["code_challenge_method"], "S256");
        assert_eq!(query["state"], "st");
    }

    #[tokio::test]
    async fn a_redirect_from_another_sign_in_is_turned_down() {
        let pending = OAuth::new("client".into()).sign_in_at("https://pinnace.app/oauth");
        let url = Url::parse(&pending.url).unwrap();
        let query: HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(query["redirect_uri"], "https://pinnace.app/oauth");
        let other = pending.finish_at("pinnace://oauth?code=c&state=other").await;
        assert!(matches!(other, Err(Error::Malformed(_))));
        let refused = pending.finish_at(&format!("pinnace://oauth?error=access_denied&state={}", query["state"])).await;
        assert!(matches!(refused, Err(Error::Denied(reason)) if reason == "access_denied"));
    }

    #[test]
    fn only_a_grant_that_no_longer_holds_ends_the_sign_in() {
        let json = |code: &str| format!(r#"{{"error":"{code}","error_description":"Why."}}"#);
        for code in ["invalid_grant", "token_inactive"] {
            let error = refusal(json(code).as_bytes());
            assert!(matches!(error, Error::SignInExpired(reason) if reason == format!("{code}: Why.")));
        }
        for code in ["invalid_client", "temporarily_unavailable"] {
            assert!(matches!(refusal(json(code).as_bytes()), Error::Denied(_)));
        }
        assert!(matches!(refusal(b"<html>502 Bad Gateway</html>"), Error::Malformed(_)));
    }

    #[test]
    fn a_form_body_keeps_a_plus_as_a_plus() {
        assert_eq!(form(&[("code", "a+b c")]), "code=a%2Bb+c");
    }

    #[test]
    fn the_redirect_query_is_read_from_the_request_line() {
        let query = query_of("GET /?code=abc%2B1&state=xyz HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").unwrap();
        assert_eq!(query["code"], "abc+1");
        assert_eq!(query["state"], "xyz");
        assert!(query_of("GET / HTTP/1.1\r\n\r\n").is_none());
        assert!(query_of("POST /?code=a HTTP/1.1\r\n\r\n").is_none());
    }

    #[test]
    fn the_page_says_how_the_sign_in_went_with_cloudflares_reason() {
        let signed_in = page().html(query_of("GET /?code=c&state=s HTTP/1.1\r\n\r\n").as_ref());
        assert!(signed_in.contains("<h1>In</h1>") && signed_in.contains("status-dot ok"));
        assert!(!signed_in.contains("<p class=\"reason\">"));
        let refused = page().html(query_of("GET /?error=x&error_description=%3Cb%3E HTTP/1.1\r\n\r\n").as_ref());
        assert!(refused.contains("<h1>Not in</h1>") && refused.contains("<p class=\"reason\">&lt;b&gt;</p>"));
        assert!(page().html(None).contains("<html lang=\"en\">"));
    }

    fn page() -> RedirectPage {
        RedirectPage {
            language: "en".into(),
            signed_in_title: "In".into(),
            signed_in_detail: "Close it".into(),
            not_signed_in_title: "Not in".into(),
            not_signed_in_detail: "Try again".into(),
        }
    }

    #[tokio::test]
    async fn the_listener_hands_on_the_redirect_with_this_sign_ins_state() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let waiting = tokio::spawn(async move { wait_for_redirect(listener, "mine", page()).await });
        // A connection that sends nothing, one for another sign-in, then this one's.
        let _idle = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        for state in ["other", "mine"] {
            let mut browser = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            browser.write_all(format!("GET /?code=c-{state}&state={state} HTTP/1.1\r\n\r\n").as_bytes()).await.unwrap();
            let mut page = String::new();
            browser.read_to_string(&mut page).await.unwrap();
            assert!(page.starts_with("HTTP/1.1 200 OK"));
        }
        let query = tokio::time::timeout(Duration::from_secs(5), waiting).await.unwrap().unwrap().unwrap();
        assert_eq!(query["code"], "c-mine");
    }
}
