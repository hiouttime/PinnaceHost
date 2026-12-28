//! Pinnace Host for Windows: the remote desktop server for the PC behind Pinnace. It speaks the same protocol as the
//! Mac host (`../Protocol/v1.md`) through the same Rust core. It runs in the tray with a panel (`ui`), as the Mac host
//! runs in the menu bar, its log in a file; `--console` runs it from a console instead, as tests do: open the pairing
//! window, list and remove devices, see who is connected.

// No console window for the tray app; `--console` writes to the one it is started from, or to where that is redirected.
#![cfg_attr(not(test), windows_subsystem = "windows")]

#[cfg(not(windows))]
compile_error!("Pinnace Host for Windows builds only for Windows.");

mod advertise;
mod apps;
mod audio;
mod capture;
mod clipboard;
mod cover;
mod desk;
mod driver;
#[cfg(test)]
mod e2e;
mod encode;
mod gpu;
mod hardware;
mod hello;
mod hub;
mod i18n;
mod input;
mod input_desktop;
mod install;
mod launcher;
mod menus;
mod microphone;
mod preview;
mod server;
mod service;
mod session;
mod stream;
mod system;
mod remote;
mod taskbar;
mod ui;
mod updater;
mod vdisplay;

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use pinnace_ffi::Listener;
use pinnace_host_common::{CloudflareAccess, TailnetAccess, Trust, load_identity};
use tokio::io::{AsyncBufReadExt, BufReader};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};

use crate::server::Host;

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
    /// Putting the host in place and registering its service (`install`), as the guide and updates do.
    Install,
    Uninstall,
    InstallDisplayDriver,
    UninstallDisplayDriver,
    /// `pinnace-host://enable` and `disable`, from another app's switch for remote control (`open` runs as `Host`).
    Enable,
    Disable,
    /// Asking the person signed in for their Windows Hello PIN, for the agent (`hello`).
    Hello,
    /// Listing the apps of the person signed in, for the agent (`apps`).
    Apps,
}

struct Options {
    mode: Mode,
    port: u16,
    pair: bool,
    console: bool,
    background: bool,
    /// Started by an update in place of the host before it, which it waits for to quit.
    updated: bool,
    data_dir: Option<std::path::PathBuf>,
    /// The folder the person chose to install the host in (`--install FOLDER`).
    install_folder: Option<std::path::PathBuf>,
    /// Installed alongside another app (`--install --bundled`), with no separate Start menu shortcut of its own.
    bundled: bool,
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
        Options {
        mode: Mode::Host,
        port: DEFAULT_PORT,
        pair: false,
        console: false,
        background: false,
        updated: false,
        data_dir: None,
        install_folder: None,
        bundled: false,
        test_password: None,
    };
    let mut arguments = std::env::args().skip(1).peekable();
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--port" => {
                options.port = arguments.next().ok_or_else(|| anyhow::anyhow!("--port needs a number"))?.parse()?;
            }
            "--pair" => options.pair = true,
            service::AGENT => options.mode = Mode::Agent,
            service::SERVICE => options.mode = Mode::Service,
            hello::HELLO => options.mode = Mode::Hello,
            apps::APPS => options.mode = Mode::Apps,
            install::INSTALL => {
                options.mode = Mode::Install;
                if arguments.next_if_eq(&install::BUNDLED).is_some() {
                    options.bundled = true;
                }
                options.install_folder = arguments.next_if(|next| !next.starts_with("--")).map(Into::into);
            }
            install::BUNDLED => options.bundled = true,
            install::UNINSTALL => options.mode = Mode::Uninstall,
            "--install-display-driver" => options.mode = Mode::InstallDisplayDriver,
            "--uninstall-display-driver" => options.mode = Mode::UninstallDisplayDriver,
            "--console" => options.console = true,
            service::IN_BACKGROUND => options.background = true,
            updater::UPDATED => options.updated = true,
            "--data-dir" => {
                options.data_dir = Some(arguments.next().ok_or_else(|| anyhow::anyhow!("--data-dir needs a folder"))?.into());
            }
            #[cfg(feature = "probe")]
            "--test-password" => {
                options.test_password =
                    Some(arguments.next().ok_or_else(|| anyhow::anyhow!("--test-password needs a password"))?);
            }
            // What an update checks its download says, before it replaces this program.
            "--version" => {
                println!("{}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            url if url.starts_with("pinnace-host:") => {
                let command = url.trim_start_matches("pinnace-host:").trim_matches('/');
                options.mode = match command {
                    "" | "open" => Mode::Host,
                    "enable" => Mode::Enable,
                    "disable" => Mode::Disable,
                    other => anyhow::bail!("unknown pinnace-host command {other}"),
                };
            }
            "-h" | "--help" => {
                println!(
                    "pinnace-host [--port N] [--pair] [--console] [--background] [--data-dir DIR]\n\n  --port N         listen on port N, not {DEFAULT_PORT}\n  --pair           open the pairing window at once\n  --console        run in this console, not the tray\n  --background     start in the tray with the panel closed\n  --version        print this host's version\n  --data-dir DIR   keep this PC's key and paired devices in DIR, not %APPDATA%\\Pinnace\n  --install [FOLDER]  install this program in FOLDER, or where it is installed already, else Program Files, as a system service, which reaches the lock screen and UAC prompts, with the virtual display driver and a Windows Firewall rule that lets devices in (as administrator)\n  --uninstall    remove it, the virtual display driver and the firewall rule included\n  --install-display-driver    install the virtual display driver this host carries (as administrator)\n  --uninstall-display-driver  remove the virtual display driver (as administrator)\n\nIn a console:\n{HELP}"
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
    tailnet: Arc<TailnetAccess>,
    /// Cloudflare, when this build has an OAuth client for it and the host listens.
    remote: Option<Arc<CloudflareAccess>>,
}

fn main() -> anyhow::Result<()> {
    let options = options()?;
    if options.test_password.is_some() && options.data_dir.is_none() {
        anyhow::bail!("--test-password needs --data-dir, so that a test never touches the real paired devices");
    }
    if let Some(dir) = options.data_dir.clone() {
        system::use_data_dir(dir);
    }
    if options.mode == Mode::Agent {
        system::set_agent();
    }
    match options.mode {
        Mode::Enable => {
            if system::set_event(service::ENABLE) {
                return Ok(());
            }
        }
        Mode::Disable => {
            let _ = system::set_event(service::DISABLE);
            let _ = system::set_event(ui::QUIT);
            return Ok(());
        }
        Mode::Hello => hello::ask(),
        Mode::Apps => return apps::serve(),
        _ => {}
    }
    // Opened again, as from the Start menu, while the host runs or the person has it quit: that host shows its panel.
    if options.mode == Mode::Host && !options.console && !options.background && !options.updated && show_running_host() {
        return Ok(());
    }
    let log_name = match options.mode {
        Mode::Service => "service",
        Mode::Install | Mode::Uninstall => "install",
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
    let done = match options.mode {
        Mode::Install => Some(install::install(options.install_folder.clone(), options.bundled)),
        Mode::Uninstall => Some(install::uninstall()),
        Mode::InstallDisplayDriver => Some(driver::install()),
        Mode::UninstallDisplayDriver => Some(driver::uninstall()),
        Mode::Host | Mode::Agent | Mode::Service | Mode::Enable | Mode::Disable | Mode::Hello | Mode::Apps => None,
    };
    if let Some(done) = done {
        return exit_with(done.inspect_err(|error| log::error!("{error:#}")));
    }
    if options.mode == Mode::Service {
        return service::run();
    }
    // The service's host may start while the one it replaces, or the one installing it, still quits.
    let patient = options.updated || system::is_agent();
    if !options.console && !first_instance(if patient { Duration::from_secs(10) } else { Duration::ZERO }) {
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
    updater::clean_up();
    // Only the installed host keeps itself up to date: the program downloaded only installs it.
    if system::is_agent() {
        Arc::clone(&started.host.updater).run();
    }
    let result = ui::run(ui::Panel {
        trust: Arc::clone(&started.trust),
        listening: started.listening.clone(),
        computer_name: started.computer_name.clone(),
        tailnet: Arc::clone(&started.tailnet),
        remote: started.remote.clone(),
        updater: Arc::clone(&started.host.updater),
        background: options.background || options.mode == Mode::Enable,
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
    // The server's tasks and threads end with the process. Only Quit ends the service's host's panel without an error:
    // the service leaves it quit.
    std::process::exit(match result {
        Err(_) => 1,
        Ok(()) if system::is_agent() => service::QUIT as i32,
        Ok(()) => 0,
    });
}

/// Has the host already running in this session show its panel, or the service start the one the person quit, with
/// its panel open; whether either was there.
fn show_running_host() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
    // SAFETY: a plain call. The host runs as `SYSTEM`, which may otherwise not bring its panel to the front.
    let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    system::set_event(ui::SHOW) || system::set_event(service::START)
}

/// Ends an install or uninstall run with its outcome, for whoever ran it: the panel, through its exit code.
fn exit_with(result: anyhow::Result<()>) -> anyhow::Result<()> {
    if let Err(error) = &result {
        eprintln!("{error}");
        std::process::exit(1);
    }
    Ok(())
}

/// Whether no other Pinnace Host runs in this session, which would hold the port, waiting up to `wait` for one to quit,
/// as the host an update replaces does.
fn first_instance(wait: Duration) -> bool {
    use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError};
    use windows::Win32::System::Threading::CreateMutexW;
    let until = Instant::now() + wait;
    loop {
        // SAFETY: the mutex is left open for the life of the process, which is the point; one the other host made is
        // closed again, or it would outlive that host.
        unsafe {
            match CreateMutexW(None, false, windows::core::w!("Local\\PinnaceHost")) {
                Ok(_) if GetLastError() != ERROR_ALREADY_EXISTS => return true,
                Ok(theirs) => {
                    let _ = CloseHandle(theirs);
                }
                Err(_) => {}
            }
        }
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Loads this PC's key and paired devices, and starts listening, advertising and the pairing window's clock.
async fn start(options: &Options) -> anyhow::Result<Started> {
    let identity = load_identity(&system::Sealed)?;
    let key = identity.key().to_owned();
    let password = match options.test_password.clone() {
        Some(password) => {
            let _ = TEST_PASSWORD.set(password);
            log::warn!("Test run: devices pair with the test password, not this PC's");
            system::PasswordCheck(is_test_password)
        }
        None => system::PasswordCheck(system::is_login_password),
    };
    let trust = Trust::load(Arc::new(system::Sealed), Arc::new(password));
    let computer_name = system::computer_name();
    let host = Host::new(key.clone(), Arc::clone(&trust), computer_name.clone(), system::user_name());
    clipboard::watch({
        let hub = Arc::clone(&host.hub);
        move |text| hub.copied(text)
    });
    let mut bound = None;
    let listening = match bind(pinnace_ffi::Identity::from_core(identity), options.port, system::is_agent() || options.updated).await {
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
    let (tailnet, remote) =
        remote::start(bound.as_ref(), key.clone(), computer_name.clone(), Arc::clone(&host.connections));
    Ok(Started { host, trust, listening, computer_name, key, tailnet, remote })
}

/// Listens on `port`. A `patient` host waits for it: the system service's, as a host the user ran may still hold it
/// while the service starts, and an updated one, as the host it replaces may still be quitting.
async fn bind(
    identity: Arc<pinnace_ffi::Identity>,
    port: u16,
    patient: bool,
) -> Result<Arc<Listener>, pinnace_ffi::PinnaceError> {
    let mut tries = 0;
    loop {
        match Listener::bind(Arc::clone(&identity), port).await {
            Err(error) if patient && tries < 30 => {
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
                    println!("  {} ({})  {}", device.shown_name(), ui::kind_name(device.kind), &device.key[..16]);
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
                let connected = host.connections.connected();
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
        let view = trust.window();
        let now = SystemTime::now();
        let current = view
            .as_ref()
            .map(|view| (view.code.clone(), view.typing_client.as_ref().map(|client| client.name.clone()), view.code_passed));
        if current == shown {
            continue;
        }
        match &view {
            Some(view) if view.code_passed => println!("Code accepted. Waiting for the device to give this PC's password…"),
            Some(view) => {
                let left = view.end.duration_since(now).unwrap_or_default().as_secs();
                let typing =
                    view.typing_client.as_ref().map_or(String::new(), |client| format!(" — {} is typing it", client.name));
                println!(
                    "Pairing code: {} {}  (changes in {} s, window closes in {}:{:02}){typing}",
                    &view.code[..3],
                    &view.code[3..],
                    view.code_until.duration_since(now).unwrap_or_default().as_secs(),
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
