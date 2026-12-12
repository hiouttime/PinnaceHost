//! A sign-in kept current.

use super::api::Api;
use super::oauth::{OAuth, Tokens};
use super::Error;

/// Hands out the API with an access token that hasn't expired, refreshing it first when it is about to. Cloudflare
/// replaces the refresh token with each use, so every refresh goes to `saved` to be kept, and callers wait for a
/// refresh under way rather than start a second, which would spend a refresh token the first already used up.
pub struct Session {
    oauth: OAuth,
    tokens: tokio::sync::Mutex<Tokens>,
    saved: Box<dyn Fn(&Tokens) + Send + Sync>,
}

impl Session {
    pub fn new(oauth: OAuth, tokens: Tokens, saved: impl Fn(&Tokens) + Send + Sync + 'static) -> Self {
        Session { oauth, tokens: tokio::sync::Mutex::new(tokens), saved: Box::new(saved) }
    }

    /// The API, refreshing the sign-in first when its access token is about to expire. Cloudflare turning the refresh
    /// token down ends the sign-in (`SignInExpired`); a failed connection fails only this call.
    pub async fn api(&self) -> Result<Api, Error> {
        let mut tokens = self.tokens.lock().await;
        if tokens.is_fresh() {
            return Ok(Api::new(tokens.access_token.clone()));
        }
        let fresh = self.oauth.refresh(&tokens).await.map_err(|error| match error {
            Error::Network(_) => error,
            Error::Denied(reason) | Error::Malformed(reason) => Error::SignInExpired(reason),
            other => Error::SignInExpired(other.to_string()),
        })?;
        *tokens = fresh.clone();
        (self.saved)(&fresh);
        Ok(Api::new(fresh.access_token))
    }

    /// Signs out on Cloudflare's side.
    pub async fn revoke(&self) {
        let tokens = self.tokens.lock().await.clone();
        self.oauth.revoke(&tokens).await;
    }
}
