//! Reaching this PC from afar over Tailscale or through the person's own Cloudflare account (section 11), both run by
//! `pinnace_host_common` (`TailnetAccess` and `CloudflareAccess`) and sealed to this Windows user (`system::Sealed`).

use std::sync::Arc;

use pinnace_core::cloudflare::RedirectPage;
use pinnace_core::tailnet::Problem;
use pinnace_ffi::Listener;
use pinnace_host_common::{CloudflareAccess, Connections, Surroundings, TailnetAccess};
use pinnace_protocol::cloudflare::{CloudflareError, CloudflareRemote, RemoteFailure};

use crate::i18n::{T, language, t, tf};
use crate::system;

struct Pc {
    computer_name: String,
}

impl Surroundings for Pc {
    fn name(&self) -> String {
        self.computer_name.clone()
    }

    fn kind(&self) -> &'static str {
        "PC"
    }

    fn addresses(&self) -> Vec<String> {
        crate::advertise::published_addresses()
    }

    fn open_page(&self, url: &str) {
        if let Err(error) = system::open_for_user(url) {
            log::warn!("Couldn't open the sign-in page: {error}");
        }
    }
}

/// Starts the shared Tailscale and Cloudflare remote access controllers for this PC.
pub fn start(
    listener: Option<&Arc<Listener>>,
    device_key: String,
    computer_name: String,
    connections: Arc<Connections>,
) -> (Arc<TailnetAccess>, Option<Arc<CloudflareAccess>>) {
    let answerer = listener.map(|bound| bound.answerer());
    let surroundings: Arc<dyn Surroundings> = Arc::new(Pc { computer_name });
    let vault = Arc::new(system::Sealed);
    let tailnet = TailnetAccess::start(answerer.clone(), Arc::clone(&surroundings), vault.clone());
    let client_id = option_env!("PINNACE_CLOUDFLARE_CLIENT_ID")
        .map(str::to_owned)
        .or_else(|| std::env::var("PINNACE_CLOUDFLARE_CLIENT_ID").ok());
    let page = RedirectPage {
        language: language().tag().into(),
        signed_in_title: t(T::RedirectSignedInTitle).into(),
        signed_in_detail: t(T::RedirectSignedInDetail).into(),
        not_signed_in_title: t(T::RedirectNotSignedInTitle).into(),
        not_signed_in_detail: t(T::RedirectNotSignedInDetail).into(),
    };
    let cloudflare = CloudflareAccess::start(client_id, device_key, page, answerer, connections, surroundings, vault);
    (tailnet, cloudflare)
}

/// What went wrong last with Tailscale, in the panel's words.
pub fn tailnet_failure(problem: &Problem) -> String {
    match problem {
        Problem::NodeRemoved => t(T::TailnetNodeRemoved).to_owned(),
        Problem::KeyExpired => t(T::TailnetKeyExpired).to_owned(),
        Problem::NoLoginLink => t(T::TailnetNoLoginLink).to_owned(),
        Problem::LoginTimedOut => t(T::TailnetLoginTimedOut).to_owned(),
        Problem::LoginEnded => t(T::TailnetLoginEnded).to_owned(),
        Problem::BadState { detail } => tf(T::TailnetBadState, detail),
        Problem::Refused { message } => tf(T::TailnetRefused, message),
        Problem::Other { detail } => tf(T::TailnetOther, detail),
    }
}

/// What went wrong last with Cloudflare, in the panel's words.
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
