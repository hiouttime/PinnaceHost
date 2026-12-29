//! What the app sees of the host, and asks of it: a socket on loopback, as the app runs as its own user and the host
//! as the shell's. Any app on the device may connect, so the first line has to be the token the app started the host
//! with; then the host sends its state, a line of JSON, whenever it changes, and takes commands, a line each.

use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use pinnace_protocol::trust::pairing_code_interval;
use pinnace_host_common::Approved;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

use crate::host::Host;
use crate::remote;

pub const PORT: u16 = 5989;
const GREETING_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Serialize)]
struct State<'a> {
    name: &'a str,
    via: &'a str,
    key: &'a str,
    pairing: Option<Pairing>,
    approved: Vec<Approved>,
    /// The keys of the devices connected and let in.
    connected: Vec<String>,
    #[serde(flatten)]
    reach: remote::State,
}

#[derive(Serialize)]
struct Pairing {
    code: String,
    /// When the code showed, when it changes and when the window closes, in milliseconds since 1970: the app counts
    /// them down.
    code_from: u64,
    code_until: u64,
    end: u64,
    /// The device typing the code, by its own name.
    typing: Option<String>,
    /// Whether its code passed, so it gives the password next.
    code_passed: bool,
}

#[derive(Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
enum Command {
    OpenPairing,
    ClosePairing,
    Remove { key: String },
    Rename { key: String, name: String },
    /// Lets the app turn wireless debugging on by itself, to start the host over it with nobody at the device.
    AllowWirelessDebugging,
    Quit,
    #[serde(untagged)]
    Reach(remote::Command),
}

pub async fn serve(host: Arc<Host>, token: String) {
    let listener = match TcpListener::bind((Ipv4Addr::LOCALHOST, PORT)).await {
        Ok(listener) => listener,
        Err(error) => return log::error!("The app can't reach the host: {error}"),
    };
    while let Ok((stream, _)) = listener.accept().await {
        tokio::spawn(talk(stream, Arc::clone(&host), token.clone()));
    }
}

async fn talk(stream: TcpStream, host: Arc<Host>, token: String) -> Option<()> {
    let (reading, mut writing) = stream.into_split();
    let mut lines = BufReader::new(reading).lines();
    if tokio::time::timeout(GREETING_TIMEOUT, lines.next_line()).await.ok()?.ok()?? != token {
        log::warn!("Turned away a connection to the app's socket without the token");
        return None;
    }
    // The pairing window's state moves each second, and nothing tells of a connection's end, so it is looked at that
    // often, and sent when it changed.
    let mut ticks = tokio::time::interval(Duration::from_secs(1));
    let mut told = String::new();
    loop {
        tokio::select! {
            _ = ticks.tick() => {}
            line = lines.next_line() => match serde_json::from_str(&line.ok()??) {
                Ok(command) => run(&host, command),
                Err(error) => log::warn!("Unreadable command from the app: {error}"),
            },
        }
        let state = state(&host);
        if state != told {
            writing.write_all(state.as_bytes()).await.ok()?;
            told = state;
        }
    }
}

fn run(host: &Host, command: Command) {
    match command {
        Command::OpenPairing => host.common.trust.open_pairing_window(),
        Command::ClosePairing => host.common.trust.close_pairing_window(),
        Command::Remove { key } => {
            host.common.trust.remove(&key);
        }
        Command::Rename { key, name } => host.common.trust.rename(&key, &name),
        Command::Reach(command) => host.reach.run(command),
        Command::AllowWirelessDebugging => {
            tokio::spawn(allow_wireless_debugging());
        }
        Command::Quit => {
            log::info!("Stopping, as the app asked");
            std::process::exit(0);
        }
    }
}

/// `WRITE_SECURE_SETTINGS`, which the shell may grant and no dialog can.
async fn allow_wireless_debugging() {
    let grant = ["grant", "app.pinnace.host", "android.permission.WRITE_SECURE_SETTINGS"];
    let output = tokio::process::Command::new("/system/bin/pm").args(grant).output().await;
    log::info!("Let the app turn on wireless debugging: {output:?}");
}

fn state(host: &Host) -> String {
    let millis = |at: SystemTime| at.duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as u64);
    let pairing = host.common.trust.window().map(|window| Pairing {
        code: window.code,
        code_from: millis(window.code_until - pairing_code_interval()),
        code_until: millis(window.code_until),
        end: millis(window.end),
        typing: window.typing_client.map(|client| client.name),
        code_passed: window.code_passed,
    });
    let mut connected: Vec<_> = host.common.connections.connected().into_iter().filter_map(|connected| connected.key).collect();
    connected.sort();
    connected.dedup();
    let state = State {
        name: &host.computer_name,
        via: &host.via,
        key: &host.common.key,
        pairing,
        approved: host.common.trust.approved(),
        connected,
        reach: host.reach.state(),
    };
    serde_json::to_string(&state).expect("plain data") + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::Command::*;

    #[test]
    fn the_apps_commands_are_read() {
        let read = |line| serde_json::from_str::<Command>(line).unwrap();
        assert!(matches!(read(r#"{"command":"open_pairing"}"#), Command::OpenPairing));
        assert!(matches!(read(r#"{"command":"allow_wireless_debugging"}"#), Command::AllowWirelessDebugging));
        let reach = |line| match read(line) {
            Command::Reach(command) => command,
            _ => panic!("{line}"),
        };
        assert!(matches!(
            reach(r#"{"command":"show_address","ip":"192.0.2.1","shown":false}"#),
            ShowAddress { ip, shown: false } if ip == "192.0.2.1"
        ));
        assert!(matches!(
            reach(r#"{"command":"tailscale_sign_in"}"#),
            TailscaleSignIn { server: None, auth_key: None }
        ));
        assert!(matches!(
            reach(r#"{"command":"tailscale_sign_in","server":"https://example.com","auth_key":"key"}"#),
            TailscaleSignIn { server: Some(server), auth_key: Some(key) } if server == "https://example.com" && key == "key"
        ));
        assert!(matches!(reach(r#"{"command":"tailscale_sign_out"}"#), TailscaleSignOut));
        assert!(matches!(reach(r#"{"command":"cloudflare_confirm"}"#), CloudflareConfirm));
        assert!(matches!(reach(r#"{"command":"cloudflare_turn_on"}"#), CloudflareTurnOn));
        assert!(matches!(reach(r#"{"command":"cloudflare_cancel"}"#), CloudflareCancel));
        assert!(matches!(
            reach(r#"{"command":"cloudflare_turn_off","delete_database":true}"#),
            CloudflareTurnOff { delete_database: true }
        ));
        assert!(matches!(reach(r#"{"command":"cloudflare_usage"}"#), CloudflareUsage));
        assert!(matches!(reach(r#"{"command":"probe_network"}"#), ProbeNetwork));
        assert!(matches!(
            reach(r#"{"command":"set_servers","text":"stun:example.com"}"#),
            SetServers { text } if text == "stun:example.com"
        ));
    }
}
