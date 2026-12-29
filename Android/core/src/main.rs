mod adb;
mod control;
mod host;
mod local;
mod networks;
mod platform;
mod remote;
mod session;
mod stage;
mod vault;
mod vibration;
mod video;

use std::path::PathBuf;
use std::sync::Arc;

use pinnace_core::cloudflare::RedirectPage;
use pinnace_host_common::agents::DefaultAgentPlatform;
use pinnace_host_common::{Common, Servers, Trust, load_identity};

use crate::host::Host;
use crate::platform::Platform;
use crate::remote::Reach;
use crate::vault::Folder;

struct Options {
    port: u16,
    data: PathBuf,
    name: String,
    pair: bool,
    /// What started the host, by the app's name for it (Host.kt); `adb` for a computer.
    via: String,
    /// Where a sign-in to Cloudflare ends, in the app's words: only the app starts one.
    redirect_page: RedirectPage,
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // The app runs these as itself, to reach adbd over wireless debugging and start the host as the shell user.
    match args.first().map(String::as_str) {
        Some("adb-pair") => adb::pair(&args[1..]),
        Some("adb-shell") => adb::shell(&args[1..]),
        _ => serve(options(args)?),
    }
}

#[tokio::main]
async fn serve(options: Options) -> anyhow::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let vault = Arc::new(Folder(options.data));
    let identity = load_identity(&*vault)?;
    let platform = Platform::launch()?;
    let trust = Trust::load(vault.clone(), platform.clone());
    tokio::spawn(log_codes(Arc::clone(&trust)));
    if options.pair {
        trust.open_pairing_window();
    }
    let key = identity.key().to_owned();
    let listener = pinnace_host_common::listen(&identity, options.port).await?;
    log::info!("Listening on port {}", listener.local_addr().port());
    let common = Common::new(key.clone(), trust, Servers::load(vault.clone()), Arc::new(DefaultAgentPlatform));
    let reach = Reach::start(
        options.name.clone(),
        key,
        options.redirect_page,
        listener.answerer(),
        Arc::clone(&common.servers),
        Arc::clone(&common.connections),
        vault,
    );
    let host = Host::new(common, options.name, options.via, platform, reach);
    // The app starts the host with a token of its own, to see and steer it; one started from a computer has none.
    if let Ok(token) = std::env::var("PINNACE_CONTROL") {
        tokio::spawn(control::serve(Arc::clone(&host), token));
    }
    pinnace_host_common::serve(host, listener).await;
    Ok(())
}

fn options(args: Vec<String>) -> anyhow::Result<Options> {
    let mut options = Options {
        port: 5988,
        data: PathBuf::from("/data/local/tmp/pinnace"),
        name: "Android device".into(),
        pair: false,
        via: "adb".into(),
        redirect_page: RedirectPage {
            language: "en".into(),
            signed_in_title: "Signed In to Cloudflare".into(),
            signed_in_detail: "You can close this tab now.".into(),
            not_signed_in_title: "Cloudflare Sign-In Not Finished".into(),
            not_signed_in_detail: "Close this page and try again.".into(),
        },
    };
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--port" => options.port = value(&mut args, &arg)?.parse::<u16>()?,
            "--data" => options.data = PathBuf::from(value(&mut args, &arg)?),
            "--name" => options.name = value(&mut args, &arg)?,
            "--pair" => options.pair = true,
            "--via" => options.via = value(&mut args, &arg)?,
            // Its five texts follow, in this order.
            "--redirect-page" => {
                options.redirect_page = RedirectPage {
                    language: value(&mut args, &arg)?,
                    signed_in_title: value(&mut args, &arg)?,
                    signed_in_detail: value(&mut args, &arg)?,
                    not_signed_in_title: value(&mut args, &arg)?,
                    not_signed_in_detail: value(&mut args, &arg)?,
                }
            }
            other => anyhow::bail!("unknown option {other}"),
        }
    }
    Ok(options)
}

fn value(args: &mut impl Iterator<Item = String>, flag: &str) -> anyhow::Result<String> {
    args.next().ok_or_else(|| anyhow::anyhow!("{flag} needs a value"))
}

/// Logs each code the pairing window shows, for a computer pairing a phone over adb.
async fn log_codes(trust: Arc<Trust>) {
    let mut window = trust.subscribe_window();
    let mut shown = None;
    while window.changed().await.is_ok() {
        let code = window.borrow_and_update().as_ref().map(|window| window.code.clone());
        if code != shown {
            if let Some(code) = &code {
                log::info!("Pairing code {code}");
            }
            shown = code;
        }
    }
}
