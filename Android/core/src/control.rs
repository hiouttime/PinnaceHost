//! What the app sees of the host, and asks of it: a socket on loopback, as the app runs as its own user and the host
//! as the shell's. Any app on the device may connect, so the first line has to be the token the app started the host
//! with; then the host sends its state, a line of JSON, whenever it changes, and takes commands, a line each.

use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use pinnace_ffi::trust::pairing_code_interval;
use pinnace_host_common::Approved;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

use crate::host::Host;

pub const PORT: u16 = 5989;
const GREETING_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Serialize)]
struct State<'a> {
    name: &'a str,
    key: &'a str,
    pairing: Option<Pairing>,
    approved: Vec<Approved>,
    /// The keys of the devices connected and let in.
    connected: Vec<String>,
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
    Quit,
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
        Command::OpenPairing => host.trust.open_pairing_window(),
        Command::ClosePairing => host.trust.close_pairing_window(),
        Command::Remove { key } => {
            host.trust.remove(&key);
        }
        Command::Rename { key, name } => host.trust.rename(&key, &name),
        Command::Quit => {
            log::info!("Stopping, as the app asked");
            std::process::exit(0);
        }
    }
}

fn state(host: &Host) -> String {
    let millis = |at: SystemTime| at.duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as u64);
    let pairing = host.trust.window().map(|window| Pairing {
        code: window.code,
        code_from: millis(window.code_until - pairing_code_interval()),
        code_until: millis(window.code_until),
        end: millis(window.end),
        typing: window.typing_client.map(|client| client.name),
        code_passed: window.code_passed,
    });
    let mut connected: Vec<_> = host.connections.connected().into_iter().filter_map(|connected| connected.key).collect();
    connected.sort();
    connected.dedup();
    let state = State { name: &host.computer_name, key: &host.key, pairing, approved: host.trust.approved(), connected };
    serde_json::to_string(&state).expect("plain data") + "\n"
}
