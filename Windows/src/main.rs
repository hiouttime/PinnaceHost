//! Pinnace Host for Windows: the remote desktop server for the PC behind Pinnace. It speaks the same protocol as the
//! Mac host (`../Protocol/v1.md`) through the same Rust core. It runs in the tray with a panel (`ui`), as the Mac host
//! runs in the menu bar, its log in a file; `--console` runs it from a console instead, as tests do: open the pairing
//! window, list and remove devices, see who is connected.

// No console window for the tray app; `--console` writes to the one it is started from, or to where that is redirected.
#![cfg_attr(not(test), windows_subsystem = "windows")]

#[cfg(not(windows))]
compile_error!("Pinnace Host for Windows builds only for Windows.");

mod advertise;
mod audio;
mod autostart;
mod capture;
mod clipboard;
mod desk;
mod driver;
#[cfg(test)]
mod e2e;
mod encode;
mod hardware;
mod hub;
mod i18n;
mod identity;
mod input;
mod input_desktop;
mod launcher;
mod menus;
mod preview;
mod rate;
mod server;
mod service;
mod session;
mod stream;
mod system;
mod remote;
mod tailnet;
mod taskbar;
mod trust;
mod ui;
mod vdisplay;

use std::sync::Arc;
use std::time::{Duration, Instant};

use pinnace_ffi::Listener;
use tokio::io::{AsyncBufReadExt, BufReader};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};

use crate::server::Host;
use crate::trust::Trust;

const DEFAULT_PORT: u16 = 5988;

const HELP: &str = "\
Commands:
  p          open the pairing window for two minutes, to add a device
  c          close the pairing window
  d          list paired devices
  r <key>    remove the paired device whose key starts with <key>
  s          list connections
  q          quit";

/// What this run of the program is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// The host, run by the user.
    Host,
    /// The host, run by the system service as `SYSTEM` in the console's session (`service`).
    Agent,
    /// The system service itself, started by Windows.
    Service,
    InstallService,
    UninstallService,
    InstallDisplayDriver,
    UninstallDisplayDriver,
}

struct Options {
    mode: Mode,
    port: u16,
    pair: bool,
    console: bool,
    background: bool,
    data_dir: Option<std::path::PathBuf>,
    test_password: Option<String>,
}

/// The password a test run takes in place of the Windows account's (`--test-password`, in builds with the `probe`
/// feature only).
static TEST_PASSWORD: std::sync::OnceLock<String> = std::sync::OnceLock::new();

fn is_test_password(password: &str) -> bool {
    TEST_PASSWORD.get().is_some_and(|test| test == password)
}

fn options() -> anyhow::Result<Options> {
    let mut options =
        Options { mode: Mode::Host, port: DEFAULT_PORT, pair: false, console: false, background: false, data_dir: None, test_password: None };
    let mut arguments = std::env::args().skip(1);
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--port" => {
                options.port = arguments.next().ok_or_else(|| anyhow::anyhow!("--port needs a number"))?.parse()?;
            }
            "--pair" => options.pair = true,
            service::AGENT => options.mode = Mode::Agent,
            service::SERVICE => options.mode = Mode::Service,
            "--install-service" => options.mode = Mode::InstallService,
            "--uninstall-service" => options.mode = Mode::UninstallService,
            "--install-display-driver" => options.mode = Mode::InstallDisplayDriver,
            "--uninstall-display-driver" => options.mode = Mode::UninstallDisplayDriver,
            "--console" => options.console = true,
            autostart::IN_BACKGROUND => options.background = true,
            "--data-dir" => {
                options.data_dir = Some(arguments.next().ok_or_else(|| anyhow::anyhow!("--data-dir needs a folder"))?.into());
            }
            #[cfg(feature = "probe")]
            "--test-password" => {
                options.test_password =
                    Some(arguments.next().ok_or_else(|| anyhow::anyhow!("--test-password needs a password"))?);
            }
            "-h" | "--help" => {
                println!(
                    "pinnace-host [--port N] [--pair] [--console] [--background] [--data-dir DIR]\n\n  --port N         listen on port N, not {DEFAULT_PORT}\n  --pair           open the pairing window at once\n  --console        run in this console, not the tray\n  --background     start in the tray with the panel closed\n  --data-dir DIR   keep this PC's key and paired devices in DIR, not %APPDATA%\\Pinnace\n  --install-service    run as a system service, which reaches the lock screen and UAC prompts (as administrator)\n  --uninstall-service  remove the system service (as administrator)\n  --install-display-driver    install the virtual display driver this host carries (as administrator)\n  --uninstall-display-driver  remove the virtual display driver (as administrator)\n\nIn a console:\n{HELP}"
                );
                std::process::exit(0);
            }
            other => anyhow::bail!("unknown argument {other}; see --help"),
        }
    }
    Ok(options)
}

/// What the host started with, for the panel or the console.
struct Started {
    host: Arc<Host>,
    trust: Arc<Trust>,
    /// The port listened on, or why nothing is.
    listening: Result<u16, String>,
    computer_name: String,
    key: String,
    tailnet: Arc<tailnet::Access>,
    /// Cloudflare, when this build has an OAuth client for it and the host listens.
    remote: Option<Arc<remote::Access>>,
}

fn main() -> anyhow::Result<()> {
    let options = options()?;
    if options.test_password.is_some() && options.data_dir.is_none() {
        anyhow::bail!("--test-password needs --data-dir, so that a test never touches the real paired devices");
    }
    if let Some(dir) = options.data_dir.clone() {
        system::use_data_dir(dir);
    }
    match options.mode {
        Mode::InstallService => return exit_with(service::install()),
        Mode::UninstallService => return exit_with(service::uninstall()),
        Mode::Agent => system::set_agent(),
        Mode::Service | Mode::Host | Mode::InstallDisplayDriver | Mode::UninstallDisplayDriver => {}
    }
    let log_name = match options.mode {
        Mode::Service => "service",
        Mode::InstallDisplayDriver | Mode::UninstallDisplayDriver => "driver",
        _ => "host",
    };
    let log_file = system::data_dir().join(format!("{log_name}.log"));
    let mut logger = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info,mdns_sd=warn"));
    if !options.console {
        // The tray app has no console: its log goes to a file, the one before it kept beside.
        let _ = std::fs::rename(&log_file, system::data_dir().join(format!("{log_name}.1.log")));
        if let Ok(file) = std::fs::File::create(&log_file) {
            logger.target(env_logger::Target::Pipe(Box::new(file)));
        }
    }
    logger.init();
    match options.mode {
        Mode::InstallDisplayDriver => return exit_with(driver::install().inspect_err(|error| log::error!("{error}"))),
        Mode::UninstallDisplayDriver => return exit_with(driver::uninstall().inspect_err(|error| log::error!("{error}"))),
        _ => {}
    }
    if options.mode == Mode::Service {
        return service::run();
    }
    if !options.console && !first_instance() {
        log::info!("Pinnace Host is running already");
        return Ok(());
    }
    // Places and sizes in physical pixels, on every monitor whatever its scaling.
    // SAFETY: called once, before any window or monitor query.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    // The virtual display adapter is enabled only while a phone streams; one left enabled, as by a host that was ended
    // mid-session, is disabled again.
    std::thread::spawn(vdisplay::idle_adapter);

    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let started = runtime.block_on(start(&options))?;
    if options.console {
        let listening = started.listening.clone().map_err(|error| anyhow::anyhow!(error))?;
        return runtime.block_on(console(started, listening));
    }
    let _entered = runtime.enter();
    let result = ui::run(ui::Panel {
        host: Arc::clone(&started.host),
        trust: Arc::clone(&started.trust),
        listening: started.listening.clone(),
        computer_name: started.computer_name.clone(),
        tailnet: Arc::clone(&started.tailnet),
        remote: started.remote.clone(),
        background: options.background,
        log_file,
    });
    started.trust.close_pairing_window();
    if let Err(error) = &result {
        log::error!("{error}");
        // The system service's host serves phones without its panel, as before the user signs in, when Windows shows
        // no taskbar for its icon.
        if system::is_agent() {
            log::warn!("Serving without the panel");
            runtime.block_on(std::future::pending::<()>());
        }
    }
    log::info!("Quit");
    // The server's tasks and threads end with the process.
    std::process::exit(if result.is_ok() { 0 } else { 1 });
}

/// Ends an install or uninstall run with its outcome, for whoever ran it: the panel, through its exit code.
fn exit_with(result: anyhow::Result<()>) -> anyhow::Result<()> {
    if let Err(error) = &result {
        eprintln!("{error}");
        std::process::exit(1);
    }
    Ok(())
}

/// Whether no other Pinnace Host runs in this session, which would hold the port.
fn first_instance() -> bool {
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
    use windows::Win32::System::Threading::CreateMutexW;
    // SAFETY: the mutex is left open for the life of the process, which is the point.
    unsafe {
        let made = CreateMutexW(None, false, windows::core::w!("Local\\PinnaceHost"));
        made.is_ok() && GetLastError() != ERROR_ALREADY_EXISTS
    }
}

/// Loads this PC's key and paired devices, and starts listening, advertising and the pairing window's clock.
async fn start(options: &Options) -> anyhow::Result<Started> {
    let identity = identity::load_or_create()?;
    let key = identity.key();
    let trust = match options.test_password.clone() {
        Some(password) => {
            let _ = TEST_PASSWORD.set(password);
            log::warn!("Test run: devices pair with the test password, not this PC's");
            Trust::load_checking(is_test_password)
        }
        None => Trust::load(),
    };
    let computer_name = system::computer_name();
    let host = Host::new(key.clone(), Arc::clone(&trust), computer_name.clone(), system::user_name());
    clipboard::watch({
        let hub = Arc::clone(&host.hub);
        move |text| hub.copied(text)
    });
    let mut bound = None;
    let listening = match bind(identity, options.port).await {
        Ok(listener) => {
            let port = listener.port();
            bound = Some(Arc::clone(&listener));
            tokio::spawn({
                let host = Arc::clone(&host);
                async move {
                    if let Err(error) = host.serve(listener).await {
                        log::error!("Stopped listening: {error}");
                    }
                }
            });
            tokio::spawn(advertise::run(Arc::clone(&trust), key.clone(), computer_name.clone(), port));
            log::info!("Pinnace Host for Windows · {computer_name} · port {port}");
            Ok(port)
        }
        Err(error) => {
            log::error!("Can't listen on port {}: {error}", options.port);
            Err(format!("port {}: {error}", options.port))
        }
    };
    tokio::spawn(show_pairing(Arc::clone(&trust)));
    if options.pair {
        trust.open_pairing_window();
    }
    let remote = remote::Access::start(bound.as_ref(), key.clone(), computer_name.clone(), Arc::clone(&host.hub));
    let tailnet = tailnet::Access::start(bound, computer_name.clone());
    Ok(Started { host, trust, listening, computer_name, key, tailnet, remote })
}

/// Listens on `port`. The system service's host waits for it, as a host the user ran may still hold it while the
/// service starts.
async fn bind(identity: Arc<pinnace_ffi::Identity>, port: u16) -> Result<Arc<Listener>, pinnace_ffi::PinnaceError> {
    let mut tries = 0;
    loop {
        match Listener::bind(Arc::clone(&identity), port).await {
            Err(error) if system::is_agent() && tries < 30 => {
                tries += 1;
                log::info!("Port {port} isn't free yet ({error}); trying again");
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            bound => return bound,
        }
    }
}

/// Serves from a console: its commands, and what it prints.
async fn console(started: Started, port: u16) -> anyhow::Result<()> {
    let Started { host, trust, computer_name, key, .. } = started;
    println!("Pinnace Host for Windows · {computer_name} · port {port}");
    println!("This PC's key: {key}");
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
                    println!("  {} ({})  {}", device.shown_name(), trust::kind_name(device.kind), &device.key[..16]);
                }
            }
            (Some("r"), Some(prefix)) if prefix.len() >= 4 => {
                if trust.remove(prefix) {
                    println!("Removed. It has to pair again to connect.");
                } else {
                    println!("No paired device's key starts with {prefix}.");
                }
            }
            (Some("s"), _) => {
                let connected = host.connected();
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
    Ok(())
}

/// Shows the code to type while the pairing window is open, each time it changes, and closes the window when its time
/// is up.
async fn show_pairing(trust: Arc<Trust>) {
    let mut shown: Option<(String, Option<String>, bool)> = None;
    let mut ticks = tokio::time::interval(Duration::from_secs(1));
    loop {
        ticks.tick().await;
        trust.tick();
        let view = trust.window_view();
        let now = Instant::now();
        let current = view.as_ref().map(|view| (view.code.clone(), view.typing_client.clone(), view.code_passed));
        if current == shown {
            continue;
        }
        match &view {
            Some(view) if view.code_passed => println!("Code accepted. Waiting for the device to give this PC's password…"),
            Some(view) => {
                let left = view.window_end.saturating_duration_since(now).as_secs();
                let typing = view.typing_client.as_ref().map_or(String::new(), |name| format!(" — {name} is typing it"));
                println!(
                    "Pairing code: {} {}  (changes in {} s, window closes in {}:{:02}){typing}",
                    &view.code[..3],
                    &view.code[3..],
                    view.code_until.saturating_duration_since(now).as_secs(),
                    left / 60,
                    left % 60
                );
            }
            None if shown.is_some() => println!("Pairing window closed."),
            None => {}
        }
        shown = current;
    }
}
