//! A sign-in kept current.

use std::sync::Arc;

use tokio::sync::Mutex;

use super::Error;
use super::api::Api;
use super::oauth::{OAuth, Tokens};

/// Hands out the API with an access token that hasn't expired, refreshing it first when it is about to. Cloudflare
/// replaces the refresh token with each use, so every refresh goes to `saved` to be kept, and callers wait for a
/// refresh under way rather than start a second, which would spend a refresh token the first already used up.
pub struct Session {
    oauth: OAuth,
    tokens: Arc<Mutex<Tokens>>,
    saved: Arc<dyn Fn(&Tokens) + Send + Sync>,
}

impl Session {
    pub fn new(oauth: OAuth, tokens: Tokens, saved: impl Fn(&Tokens) + Send + Sync + 'static) -> Self {
        Session { oauth, tokens: Arc::new(Mutex::new(tokens)), saved: Arc::new(saved) }
    }

    /// The API, refreshing the sign-in first when its access token is about to expire. Only `SignInExpired` ends the
    /// sign-in; any other error fails this call alone.
    ///
    /// The refresh runs in a task of its own: a caller that gives up halfway would otherwise drop the reply, and with
    /// it the only refresh token that still works.
    pub async fn api(&self) -> Result<Api, Error> {
        let mut tokens = Arc::clone(&self.tokens).lock_owned().await;
        if !tokens.is_fresh() {
            let (oauth, saved) = (self.oauth.clone(), Arc::clone(&self.saved));
            let refresh = tokio::spawn(async move {
                *tokens = oauth.refresh(&tokens).await?;
                saved(&tokens);
                Ok::<_, Error>(tokens)
            });
            tokens = refresh.await.expect("a refresh runs to its end")?;
        }
        Ok(Api::new(tokens.access_token.clone()))
    }

    /// Signs out on Cloudflare's side.
    pub async fn revoke(&self) {
        let tokens = self.tokens.lock().await.clone();
        self.oauth.revoke(&tokens).await;
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;

    use super::*;

    #[tokio::test]
    async fn a_refresh_is_kept_though_its_caller_gave_up() {
        let server = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let oauth = OAuth::with_token_endpoint(&format!("http://{}/token", server.local_addr().unwrap()));
        let spent = Tokens { access_token: "a1".into(), refresh_token: "r1".into(), expiry: 0 };
        let (saves, mut saved) = mpsc::unbounded_channel();
        let session = Arc::new(Session::new(oauth, spent, move |tokens| saves.send(tokens.clone()).unwrap()));

        let caller = tokio::spawn({
            let session = Arc::clone(&session);
            async move { session.api().await.map(drop) }
        });
        let (mut stream, _) = server.accept().await.unwrap();
        let mut request = Vec::new();
        while !String::from_utf8_lossy(&request).contains("refresh_token=r1") {
            assert!(stream.read_buf(&mut request).await.unwrap() > 0, "the request ended early");
        }
        caller.abort();
        assert!(caller.await.unwrap_err().is_cancelled());

        let body = r#"{"access_token":"a2","refresh_token":"r2","expires_in":3600}"#;
        let reply = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len());
        stream.write_all(reply.as_bytes()).await.unwrap();
        let kept = tokio::time::timeout(Duration::from_secs(5), saved.recv()).await.unwrap().unwrap();
        assert_eq!((kept.access_token.as_str(), kept.refresh_token.as_str()), ("a2", "r2"));

        // The next caller takes the refreshed tokens: another request would find no server and fail.
        drop(server);
        assert!(session.api().await.is_ok());
    }
}
