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
use std::time::Duration;

use pinnace_core::cloudflare::RedirectPage;
use pinnace_ffi::Listener;
use pinnace_host_common::{Connections, Trust, load_identity};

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
    if options.pair {
        trust.open_pairing_window();
    }
    tokio::spawn(watch_pairing(Arc::clone(&trust)));
    let key = identity.key().to_owned();
    let listener = Listener::bind(pinnace_ffi::Identity::from_core(identity), options.port).await?;
    log::info!("Listening on port {}", listener.port());
    let connections = Arc::new(Connections::new());
    let reach = Reach::start(
        options.name.clone(),
        key.clone(),
        options.redirect_page,
        &listener,
        Arc::clone(&connections),
        vault,
    );
    let host = Host::new(key, options.name, options.via, trust, platform, connections, reach);
    // The app starts the host with a token of its own, to see and steer it; one started from a computer has none.
    if let Ok(token) = std::env::var("PINNACE_CONTROL") {
        tokio::spawn(control::serve(Arc::clone(&host), token));
    }
    host.serve(listener).await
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

/// Closes the pairing window at its end, which is only seen by looking, and logs each code it shows, for a computer
/// pairing a phone over adb.
async fn watch_pairing(trust: Arc<Trust>) {
    let mut interval = tokio::time::interval(Duration::from_secs(1));
    let mut shown = None;
    loop {
        interval.tick().await;
        trust.tick();
        let code = trust.window().map(|window| window.code);
        if code != shown {
            if let Some(code) = &code {
                log::info!("Pairing code {code}");
            }
            shown = code;
        }
    }
}
