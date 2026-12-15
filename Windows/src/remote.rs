//! Reaching this PC from afar through the person's own Cloudflare account (section 11), as the Mac host's remote
//! access. All of it is the core's (`CloudflareRemote`); this is the PC's side of it: where the sign-in is kept, the
//! browser, what the PC lists itself as, and the panel's words.
//!
//! The sign-in and what it made in the account are sealed to this user (`system::write_sealed`), as the paired devices
//! are. A build without a Cloudflare OAuth client of its own, as an open-source one, has no remote access.

use std::sync::Arc;

use pinnace_core::cloudflare::RedirectPage;
use pinnace_ffi::Listener;
use pinnace_ffi::cloudflare::{
    CloudflareError, CloudflareRemote, RemoteAccessHost, RemoteFailure, RemoteListing, SignalResponder,
};

use crate::hub::Hub;
use crate::i18n::{T, language, t, tf};
use crate::system;

const SAVED_FILE: &str = "cloudflare.bin";

/// Nil when this build has no Cloudflare OAuth client, or the host doesn't listen; otherwise resumes the sign-in made
/// before, if any.
pub fn start(
    listener: Option<&Arc<Listener>>,
    device_key: String,
    computer_name: String,
    hub: Arc<Hub>,
) -> Option<Arc<CloudflareRemote>> {
    let client_id = option_env!("PINNACE_CLOUDFLARE_CLIENT_ID")
        .map(str::to_owned)
        .or_else(|| std::env::var("PINNACE_CLOUDFLARE_CLIENT_ID").ok())
        .map(|id| id.trim().to_owned())
        .filter(|id| !id.is_empty())?;
    Some(CloudflareRemote::new(
        client_id,
        device_key,
        "PC".into(),
        RedirectPage {
            language: language().tag().into(),
            signed_in_title: t(T::RedirectSignedInTitle).into(),
            signed_in_detail: t(T::RedirectSignedInDetail).into(),
            not_signed_in_title: t(T::RedirectNotSignedInTitle).into(),
            not_signed_in_detail: t(T::RedirectNotSignedInDetail).into(),
        },
        SignalResponder::with_listener(listener?),
        Arc::new(Pc { computer_name, hub }),
        system::read_sealed(SAVED_FILE),
    ))
}

/// What went wrong last, in the panel's words.
pub fn failure(remote: &CloudflareRemote) -> Option<String> {
    remote.failure().map(|failure| match failure {
        RemoteFailure::TurnOn { error } => tf(T::TurnOnFailed, describe(&error)),
        RemoteFailure::TearDown { error } => tf(T::TeardownFailed, describe(&error)),
        RemoteFailure::Check { error } => tf(T::CheckFailed, describe(&error)),
        RemoteFailure::Stopped { error } => describe(&error),
    })
}

fn describe(error: &CloudflareError) -> String {
    match error {
        CloudflareError::Denied { reason } => tf(T::ErrorDenied, reason),
        CloudflareError::Malformed { detail } => tf(T::ErrorMalformed, detail),
        CloudflareError::NoRefreshToken => t(T::ErrorNoRefreshToken).to_owned(),
        CloudflareError::SignInExpired { reason } => tf(T::ErrorSignInExpired, reason),
        CloudflareError::NoAccount => t(T::ErrorNoAccount).to_owned(),
        CloudflareError::Network { detail } => tf(T::ErrorUnreachable, detail),
    }
}

struct Pc {
    computer_name: String,
    hub: Arc<Hub>,
}

#[async_trait::async_trait]
impl RemoteAccessHost for Pc {
    /// The panel looks again on its own while it shows.
    fn changed(&self) {}

    /// Only an https address is opened.
    fn open_sign_in(&self, url: String) {
        if !url.starts_with("https://") {
            log::warn!("No Cloudflare sign-in page to open");
            return;
        }
        if let Err(error) = system::open_for_user(&url) {
            log::warn!("Couldn't open the sign-in page: {error}");
        }
    }

    /// Where phones on this PC's own network reach it: three of its IPv4 addresses at most, as a phone keeps.
    fn listing(&self) -> RemoteListing {
        let mut addresses = crate::advertise::published_addresses();
        addresses.truncate(3);
        RemoteListing { name: self.computer_name.clone(), addresses }
    }

    async fn in_session(&self) -> bool {
        self.hub.in_session()
    }

    fn save(&self, saved: Option<Vec<u8>>) {
        let Some(saved) = saved else {
            let _ = std::fs::remove_file(system::data_dir().join(SAVED_FILE));
            return;
        };
        if let Err(error) = system::write_sealed(SAVED_FILE, &saved) {
            log::error!("Couldn't save the Cloudflare sign-in: {error}");
        }
    }
}
