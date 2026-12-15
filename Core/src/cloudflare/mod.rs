//! Connecting from afar through the person's own Cloudflare account (v1.md section 11): signing in with OAuth, the
//! D1 mailbox every device signed in to the account shares, the host's Realtime TURN key, and the host's side of an
//! attempt that comes through the mailbox. The same code for every host, so a host on another platform finds and is
//! found by the phones as a Mac is: the same database, tables, rows and signals.

mod account;
mod api;
mod http;
mod mailbox;
mod oauth;
mod remote;
mod responder;
mod session;
mod usage;

pub use account::{RemoteAccount, TurnKeySecret};
pub use api::{Account, Api, Database, IceServerEntry, STUN_SERVERS, TurnKey, generate_ice_servers, merged, stun_entry};
pub use mailbox::{AccountHost, Ice, Mailbox, SIGNAL_LIFETIME, SignalBody, SignalEnvelope, SignalMapping};
pub use oauth::{DEFAULT_SCOPES, OAuth, PendingSignIn, RedirectPage, Tokens};
pub use remote::{Listing, Remote, RemoteEvent};
pub use responder::{Answering, Outcome, Responder};
pub use session::Session;
pub use usage::Usage;

/// What went wrong with Cloudflare, in English for the log; a host puts it in its own words for the person.
#[derive(Debug, Clone, thiserror::Error)]
pub enum Error {
    /// Cloudflare refused a sign-in or a request, in its own words.
    #[error("Cloudflare refused: {0}")]
    Denied(String),
    /// Cloudflare's reply wasn't one Pinnace can read.
    #[error("Unexpected reply from Cloudflare: {0}")]
    Malformed(String),
    #[error("Cloudflare gave no refresh token")]
    NoRefreshToken,
    /// The sign-in can't be refreshed any more, as once it was revoked: the person has to sign in again.
    #[error("The Cloudflare sign-in expired: {0}")]
    SignInExpired(String),
    /// The sign-in sees no account.
    #[error("The Cloudflare sign-in sees no account")]
    NoAccount,
    /// Cloudflare couldn't be reached, or the connection broke.
    #[error("Couldn't reach Cloudflare: {0}")]
    Network(String),
}
