//! Reaching this PC from afar over Tailscale or through the person's own Cloudflare account (section 11), both run by
//! `pinnace_host_common` (`TailnetAccess` and `CloudflareAccess`) and sealed to this Windows user (`system::Sealed`).

use std::sync::Arc;

use pinnace_core::cloudflare::RedirectPage;
use pinnace_core::tailnet::Problem;
use pinnace_core::transport::Answerer;
use pinnace_host_common::{CloudflareAccess, Surroundings, TailnetAccess};
use pinnace_protocol::cloudflare::{CloudflareError, CloudflareRemote, RemoteFailure};

use crate::host::Pc;
use crate::i18n::{T, language, t, tf};
use crate::system;

/// Starts the shared Tailscale and Cloudflare remote access controllers for this PC.
pub fn start(
    pc: &Arc<Pc>,
    answerer: Option<Answerer>,
) -> (Arc<TailnetAccess>, Option<Arc<CloudflareAccess>>) {
    let surroundings: Arc<dyn Surroundings> = Arc::clone(pc) as _;
    let (device_key, connections) = (pc.common.key.clone(), Arc::clone(&pc.common.connections));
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
    let cloudflare = CloudflareAccess::start(
        client_id,
        device_key,
        page,
        answerer,
        Arc::clone(&pc.common.servers),
        connections,
        surroundings,
        vault,
    );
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
