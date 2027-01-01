//! The host run from a console, in the session of whoever starts it, with no system service: a test build's alone (the
//! `probe` feature), for the stand-in phone in `probe/`, never a build people run. `--console` comes first on its
//! command line, then what the run takes. Devices pair with a password of its own, not the Windows account's, its key
//! and paired devices are kept in a folder of its own, and it prints the pairing code, for the probe to read.

use std::sync::{Arc, OnceLock};
use std::time::SystemTime;

use pinnace_host_common::Trust;
use pinnace_protocol::codec::DeviceKind;
use tokio::io::{AsyncBufReadExt, BufReader};

use crate::{Started, system};

const CONSOLE: &str = "--console";

const USAGE: &str = "\
pinnace-host --console [--port N] [--pair] [--data-dir DIR] [--test-password PASSWORD]

  --port N         listen on port N, not the host's own
  --pair           open the pairing window at once
  --data-dir DIR   keep this PC's key and paired devices in DIR, not %APPDATA%\\Pinnace
  --test-password PASSWORD  devices pair with PASSWORD, not the Windows account's; needs --data-dir";

const HELP: &str = "\
Commands:
  p          open the pairing window for two minutes, to add a device
  c          close the pairing window
  d          list paired devices
  r <key>    remove the paired device whose key starts with <key>
  s          list connections
  q          quit";

/// The password a test run takes in place of the Windows account's.
static TEST_PASSWORD: OnceLock<String> = OnceLock::new();

fn is_test_password(password: &str) -> bool {
    TEST_PASSWORD.get().is_some_and(|test| test == password)
}

/// What follows `--console` on the command line, when that is how this run was started.
pub fn asked() -> Option<impl Iterator<Item = String>> {
    let mut arguments = std::env::args().skip(1);
    (arguments.next().as_deref() == Some(CONSOLE)).then_some(arguments)
}

/// Serves from the console until `q`, or until the process is ended where there is no console to read.
pub fn run(mut arguments: impl Iterator<Item = String>) -> anyhow::Result<()> {
    let (mut port, mut pair, mut data_dir, mut test_password) = (crate::PORT, false, None, None);
    while let Some(argument) = arguments.next() {
        let mut value = || arguments.next().ok_or_else(|| anyhow::anyhow!("{argument} needs a value\n\n{USAGE}"));
        match argument.as_str() {
            "--port" => port = value()?.parse()?,
            "--pair" => pair = true,
            "--data-dir" => data_dir = Some(value()?),
            "--test-password" => test_password = Some(value()?),
            other => anyhow::bail!("unknown argument {other}\n\n{USAGE}"),
        }
    }
    anyhow::ensure!(
        test_password.is_none() || data_dir.is_some(),
        "--test-password needs --data-dir, so that a test never touches the real paired devices"
    );
    if let Some(dir) = data_dir {
        system::use_data_dir(dir.into());
    }
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info,mdns_sd=warn")).init();
    let password = match test_password {
        Some(password) => {
            let _ = TEST_PASSWORD.set(password);
            log::warn!("Test run: devices pair with the test password, not this PC's");
            system::PasswordCheck(is_test_password)
        }
        None => system::PasswordCheck(system::is_login_password),
    };
    let (runtime, started) = crate::start(port, false, password)?;
    let port = started.listening.clone().map_err(|error| anyhow::anyhow!(error))?;
    runtime.block_on(async {
        tokio::spawn(show_pairing(Arc::clone(&started.trust)));
        if pair {
            started.trust.open_pairing_window();
        }
        serve(started, port).await;
    });
    Ok(())
}

/// Takes the console's commands, and prints what they ask for.
async fn serve(started: Started, port: u16) {
    let Started { host, trust, computer_name, .. } = started;
    println!("Pinnace Host for Windows · {computer_name} · port {port}");
    println!("This PC's key: {}", host.common.key);
    println!("{} paired device(s). Type h for help.", trust.approved().len());

    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut quit = false;
    while let Ok(Some(line)) = lines.next_line().await {
        let mut words = line.split_whitespace();
        match (words.next(), words.next()) {
            (Some("p"), _) => trust.open_pairing_window(),
            (Some("c"), _) => {
                trust.close_pairing_window();
                println!("Pairing window closed.");
            }
            (Some("d"), _) => {
                let approved = trust.approved();
                if approved.is_empty() {
                    println!("No paired devices. Type p to add one.");
                }
                for device in approved {
                    println!("  {} ({})  {}", device.shown_name(), kind_name(device.kind), &device.key[..16]);
                }
            }
            // The shared host takes back one key at a time; the console takes its start.
            (Some("r"), Some(prefix)) if prefix.len() >= 4 => {
                let removed = trust
                    .approved()
                    .into_iter()
                    .filter(|device| device.key.starts_with(prefix) && trust.remove(&device.key))
                    .count();
                if removed > 0 {
                    println!("Removed. It has to pair again to connect.");
                } else {
                    println!("No paired device's key starts with {prefix}.");
                }
            }
            (Some("s"), _) => {
                let connected = host.common.connections.connected();
                if connected.is_empty() {
                    println!("Nothing is connected.");
                }
                for connection in connected {
                    let who = connection.key.map_or("being let in".to_owned(), |key| format!("key {}", &key[..16]));
                    println!(
                        "  #{} from {}, {}, for {} s",
                        connection.id,
                        connection.source,
                        who,
                        connection.since.elapsed().as_secs()
                    );
                }
            }
            (Some("q"), _) => {
                quit = true;
                break;
            }
            (Some("h"), _) | (Some("?"), _) => println!("{HELP}"),
            (None, _) => {}
            _ => println!("Unknown command. Type h for help."),
        }
    }
    if !quit {
        // No console to read, as when started by a scheduled task: serve until the process is ended.
        std::future::pending::<()>().await;
    }
    trust.close_pairing_window();
}

/// What a paired device is, as the console lists it.
fn kind_name(kind: DeviceKind) -> &'static str {
    match kind {
        DeviceKind::Iphone => "iPhone",
        DeviceKind::Ipad => "iPad",
        DeviceKind::Duo => "Duo",
        DeviceKind::Android => "Android",
        DeviceKind::Harmony => "HarmonyOS",
        DeviceKind::Mac => "Mac",
        DeviceKind::Pc => "PC",
    }
}

/// Shows the code to type while the pairing window is open, each time it changes.
async fn show_pairing(trust: Arc<Trust>) {
    let mut window = trust.subscribe_window();
    while window.changed().await.is_ok() {
        let Some(view) = window.borrow_and_update().clone() else {
            println!("Pairing window closed.");
            continue;
        };
        if view.code_passed {
            println!("Code accepted. Waiting for the device to give this PC's password…");
            continue;
        }
        let seconds_until = |time: SystemTime| time.duration_since(SystemTime::now()).unwrap_or_default().as_secs();
        let left = seconds_until(view.end);
        let typing = view.typing_client.map_or(String::new(), |client| format!(" — {} is typing it", client.name));
        println!(
            "Pairing code: {} {}  (changes in {} s, window closes in {}:{:02}){typing}",
            &view.code[..3],
            &view.code[3..],
            seconds_until(view.code_until),
            left / 60,
            left % 60
        );
    }
}
