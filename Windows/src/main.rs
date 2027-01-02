//! Pinnace Host for Windows: the remote desktop server for the PC behind Pinnace. It speaks the same protocol as the
//! Mac host (`../Protocol/v1.md`) through the same Rust core. Only its system service runs the host (`service`), as
//! the virtual display, the lock screen and UAC's prompts take one: in the tray with a panel (`ui`), as the Mac host
//! runs in the menu bar, its log in a file. Opened by the person, the program has that host show its panel; on a PC
//! without the service it installs it (`ui::setup`), and serves nothing until then. A test build also runs the host
//! from a console (`console`).

// No console window for the tray app; a test build's `--console` writes to the one it is started from, or to where
// that is redirected.
#![cfg_attr(not(test), windows_subsystem = "windows")]

#[cfg(not(windows))]
compile_error!("Pinnace Host for Windows builds only for Windows.");

mod advertise;
mod apps;
mod audio;
mod camera;
mod capture;
mod clipboard;
#[cfg(feature = "probe")]
mod console;
mod cover;
mod desk;
mod driver;
#[cfg(test)]
mod e2e;
mod encode;
mod gpu;
mod hardware;
mod hello;
mod host;
mod hub;
mod i18n;
mod input;
mod input_desktop;
mod install;
mod launcher;
mod menus;
mod microphone;
mod nvenc;
mod onevpl;
mod plug_sounds;
mod preview;
mod service;
mod session;
mod software;
mod source;
mod stream;
mod system;
mod remote;
mod taskbar;
mod uac;
mod ui;
mod units;
mod updater;
mod vdisplay;

use std::sync::Arc;
use std::time::{Duration, Instant};

use pinnace_core::identity::Identity;
use pinnace_core::transport::{self, Listener};
use pinnace_host_common::{CloudflareAccess, TailnetAccess, Trust, load_identity};
use tokio::runtime::Runtime;
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};

use crate::host::Pc;

const PORT: u16 = 5988;

/// What this run of the program is.
#[derive(Clone, Copy)]
enum Mode {
    /// Opened by the person, as downloaded or from the Start menu: the host shows its panel, and a PC without one gets
    /// the guide that installs it.
    Open,
    /// The host, which only the system service runs, as `SYSTEM` in the console's session (`service`).
    Agent,
    /// The system service itself, started by Windows.
    Service,
    /// Putting the host in place and registering its service (`install`), as the guide and updates do.
    Install,
    Uninstall,
    InstallDrivers,
    UninstallDrivers,
    /// `pinnace-host://enable` and `disable`, from another app's switch for remote control (`open` runs as `Open`).
    Enable,
    Disable,
    /// Asking the person signed in for their Windows Hello PIN, for the host (`hello`).
    Hello,
    /// Listing the apps of the person signed in, for the host (`apps`).
    Apps,
}

struct Options {
    mode: Mode,
    /// The host starts in the tray with its panel closed, as the service starts it unless the person opened it.
    background: bool,
    /// The folder the person chose to install the host in (`--install FOLDER`).
    install_folder: Option<std::path::PathBuf>,
    /// Installed alongside another app (`--install --bundled`), with no separate Start menu shortcut of its own.
    bundled: bool,
}

fn options() -> anyhow::Result<Options> {
    let mut options = Options { mode: Mode::Open, background: false, install_folder: None, bundled: false };
    let mut arguments = std::env::args().skip(1).peekable();
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            service::AGENT => options.mode = Mode::Agent,
            service::SERVICE => options.mode = Mode::Service,
            service::IN_BACKGROUND => options.background = true,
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
            "--install-drivers" => options.mode = Mode::InstallDrivers,
            "--uninstall-drivers" => options.mode = Mode::UninstallDrivers,
            // What an update checks its download says, before it replaces this program.
            "--version" => {
                println!("{}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            url if url.starts_with("pinnace-host:") => {
                let command = url.trim_start_matches("pinnace-host:").trim_matches('/');
                options.mode = match command {
                    "" | "open" => Mode::Open,
                    "enable" => Mode::Enable,
                    "disable" => Mode::Disable,
                    other => anyhow::bail!("unknown pinnace-host command {other}"),
                };
            }
            "-h" | "--help" => {
                println!(
                    "pinnace-host [--install [FOLDER] | --uninstall | --install-drivers | --uninstall-drivers | --version]\n\nOpened with no argument, it shows the panel of the host installed on this PC, or installs it on a PC that has none: the host runs only as its system service, never from this program as it is.\n\n  --version        print this host's version\n  --install [FOLDER]  install this program in FOLDER, or where it is installed already, else Program Files, as a system service, which reaches the lock screen and UAC prompts, with the drivers of the virtual display and the microphone, the camera and a Windows Firewall rule that lets devices in (as administrator)\n  --uninstall    remove it, the drivers, the camera and the firewall rule included\n  --install-drivers    install the drivers this host carries, the virtual display's and the microphone's (as administrator)\n  --uninstall-drivers  remove them (as administrator)"
                );
                std::process::exit(0);
            }
            // Said where there is a console to read it, and the program opens all the same: one that only ended would look
            // broken to whoever opened it, as from a shortcut, or by an update of a host from before it ran by the service.
            other => eprintln!("unknown argument {other}; see --help"),
        }
    }
    Ok(options)
}

/// What the host started with, for the panel or a test's console.
struct Started {
    host: Arc<Pc>,
    trust: Arc<Trust>,
    /// The port listened on, or why nothing is.
    listening: Result<u16, String>,
    computer_name: String,
    tailnet: Arc<TailnetAccess>,
    /// Cloudflare, when this build has an OAuth client for it and the host listens.
    remote: Option<Arc<CloudflareAccess>>,
}

fn main() -> anyhow::Result<()> {
    #[cfg(feature = "probe")]
    if let Some(arguments) = console::asked() {
        return console::run(arguments);
    }
    let options = options()?;
    match options.mode {
        Mode::Open => open(),
        // The switch turns on a host that is installed; a PC without one can only be shown how to install it.
        Mode::Enable if system::set_event(service::ENABLE) => Ok(()),
        Mode::Enable => open(),
        Mode::Disable => {
            let _ = system::set_event(service::DISABLE);
            let _ = system::set_event(ui::QUIT);
            Ok(())
        }
        Mode::Hello => hello::ask(),
        Mode::Apps => apps::serve(),
        Mode::Agent => serve(options.background),
        Mode::Service => {
            log_to("service");
            service::run()
        }
        Mode::Install => set_up("install", || install::install(options.install_folder, options.bundled)),
        Mode::Uninstall => set_up("install", install::uninstall),
        Mode::InstallDrivers => set_up("driver", driver::install),
        Mode::UninstallDrivers => set_up("driver", driver::uninstall),
    }
}

/// Opened by the person. The host running in this session shows its panel, or the service starts the one they quit,
/// its panel open. On a PC without the service there is no host to show, and none is run from here: the guide
/// installs it.
fn open() -> anyhow::Result<()> {
    use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
    // SAFETY: a plain call. The host runs as `SYSTEM`, which may otherwise not bring its panel to the front.
    let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    if system::set_event(ui::SHOW) {
        // A host on its way out, as one just quit or one an update takes the place of, hears this and shows nothing.
        std::thread::sleep(Duration::from_secs(1));
        if system::has_event(ui::SHOW) {
            return Ok(());
        }
    }
    if system::set_event(service::START) {
        return Ok(());
    }
    log_to("setup");
    see_physical_pixels();
    ui::setup::run()
}

/// Runs the host as the system service started it: it serves devices, its icon in the tray, until the person quits it
/// or the service ends it.
fn serve(background: bool) -> anyhow::Result<()> {
    system::set_agent();
    log_to("host");
    // The host the service ended, as it restarts or the console moves, may still be quitting.
    if !first_instance(Duration::from_secs(10)) {
        log::info!("Pinnace Host is running already");
        return Ok(());
    }
    let (runtime, started) = start(PORT, true, system::PasswordCheck(system::is_login_password))?;
    let _entered = runtime.enter();
    updater::clean_up();
    Arc::clone(&started.host.updater).run();
    let result = ui::run(ui::Panel {
        trust: Arc::clone(&started.trust),
        connections: Arc::clone(&started.host.common.connections),
        listening: started.listening.clone(),
        computer_name: started.computer_name.clone(),
        tailnet: Arc::clone(&started.tailnet),
        remote: started.remote.clone(),
        updater: Arc::clone(&started.host.updater),
        background,
    });
    started.trust.close_pairing_window();
    if let Err(error) = result {
        // Without its panel the host serves phones all the same, as before anyone signs in, when Windows shows no
        // taskbar for its icon.
        log::error!("{error}");
        log::warn!("Serving without the panel");
        runtime.block_on(std::future::pending::<()>());
    }
    log::info!("Quit");
    // The server's tasks and threads end with the process. Only Quit ends the panel without an error: the service
    // leaves the host quit.
    std::process::exit(service::QUIT as i32);
}

/// Puts something on this PC or takes it off, as an administrator, its log in `log`.log, and ends with the outcome for
/// whoever ran it: the guide or the panel, through the exit code.
fn set_up(log: &str, change: impl FnOnce() -> anyhow::Result<()>) -> anyhow::Result<()> {
    log_to(log);
    if let Err(error) = change() {
        log::error!("{error:#}");
        eprintln!("{error}");
        std::process::exit(1);
    }
    Ok(())
}

/// Sends this run's log to `name`.log in the data folder, the one before it kept beside: the program has no console.
fn log_to(name: &str) {
    let file = system::data_dir().join(format!("{name}.log"));
    let _ = std::fs::rename(&file, file.with_extension("1.log"));
    let mut logger = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info,mdns_sd=warn"));
    if let Ok(file) = std::fs::File::create(&file) {
        logger.target(env_logger::Target::Pipe(Box::new(file)));
    }
    logger.init();
}

/// Places and sizes in physical pixels from here on, on every monitor whatever its scaling.
fn see_physical_pixels() {
    // SAFETY: called once, before any window or monitor query.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// Whether no other Pinnace Host runs in this session, which would hold the port, waiting up to `wait` for one to quit.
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

/// Starts the host, on the runtime it gives back: loads this PC's key and paired devices, which `password` lets
/// another pair with, and starts listening on `port` and advertising.
fn start(port: u16, patient: bool, password: system::PasswordCheck) -> anyhow::Result<(Runtime, Started)> {
    see_physical_pixels();
    // The virtual display adapter is enabled only while a phone streams; one left enabled, as by a host that was ended
    // mid-session, is disabled again.
    std::thread::spawn(vdisplay::idle_adapter);
    plug_sounds::put_back_left_off();

    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let started = runtime.block_on(async {
        let identity = load_identity(&system::Sealed)?;
        let key = identity.key().to_owned();
        let trust = Trust::load(Arc::new(system::Sealed), Arc::new(password));
        let computer_name = system::computer_name();
        let host = Pc::new(key.clone(), Arc::clone(&trust), computer_name.clone(), system::user_name());
        clipboard::watch({
            let hub = Arc::clone(&host.hub);
            move |text| hub.copied(text)
        });
        let mut answerer = None;
        let listening = match bind(&identity, port, patient).await {
            Ok(listener) => {
                let port = listener.local_addr().port();
                answerer = Some(listener.answerer());
                tokio::spawn(pinnace_host_common::serve(Arc::clone(&host), listener));
                tokio::spawn(advertise::run(Arc::clone(&trust), key, computer_name.clone(), port));
                log::info!("Pinnace Host for Windows · {computer_name} · port {port}");
                Ok(port)
            }
            Err(error) => {
                log::error!("Can't listen on port {port}: {error}");
                Err(format!("port {port}: {error}"))
            }
        };
        let (tailnet, remote) = remote::start(&host, answerer);
        anyhow::Ok(Started { host, trust, listening, computer_name, tailnet, remote })
    })?;
    Ok((runtime, started))
}

/// Listens on `port`. A `patient` host waits for it, as the system service's does: the host it takes over from may
/// still hold it.
async fn bind(identity: &Identity, port: u16, patient: bool) -> Result<Listener, transport::Error> {
    let mut tries = 0;
    loop {
        match pinnace_host_common::listen(identity, port).await {
            Err(error) if patient && tries < 30 => {
                tries += 1;
                log::info!("Port {port} isn't free yet ({error}); trying again");
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            bound => return bound,
        }
    }
}
