//! The system service: the host as a `SYSTEM` service and the desktop process it starts, as the Windows design has it.
//! The lock screen and UAC's prompts show on a desktop of their own, which only a process running as `SYSTEM` may
//! capture and send input to. So the service, which runs in session 0 with no desktop, starts the host itself as
//! `SYSTEM` in the session at the PC's console (`--agent`), starts it again when it ends, and moves it when the console
//! passes to another session, as when another user signs in. That process follows the desktop taking input
//! (`input_desktop`), and opens what the person asks for, apps, pages and files, as the user signed in at the console
//! (`system::open_for_user`), never as `SYSTEM`.
//!
//! Quit from its icon, the host stays quit until someone next signs in, or opens it from the Start menu (`START`). Set
//! not to open at startup (`opens_at_startup`), the service still starts with Windows, and keeps the host quit until
//! it is opened from the Start menu; once opened, the host ends with the sign-in it was opened in, as a Mac app whose
//! login item is off.
//!
//! `install` registers the service and starts it, and `uninstall` stops and removes it, as installing the host does
//! (`install`). Both need an administrator.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{ERROR_SERVICE_DOES_NOT_EXIST, HANDLE, NO_ERROR, WAIT_OBJECT_0};
use windows::Win32::Security::{
    DuplicateTokenEx, SecurityImpersonation, SetTokenInformation, TOKEN_ACCESS_MASK, TOKEN_ADJUST_DEFAULT,
    TOKEN_ADJUST_SESSIONID, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_QUERY, TokenPrimary, TokenSessionId,
};
use windows::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;
use windows::Win32::System::Services::{
    ChangeServiceConfig2W, ChangeServiceConfigW, CloseServiceHandle, ControlService, CreateServiceW, DeleteService,
    ENUM_SERVICE_TYPE, OpenSCManagerW, OpenServiceW, QueryServiceStatus, RegisterServiceCtrlHandlerExW, SC_ACTION,
    SC_ACTION_RESTART, SC_HANDLE, SC_MANAGER_ALL_ACCESS, SC_MANAGER_CONNECT, SERVICE_ACCEPT_SESSIONCHANGE,
    SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_ALL_ACCESS, SERVICE_AUTO_START, SERVICE_CONFIG_DESCRIPTION,
    SERVICE_CONFIG_FAILURE_ACTIONS, SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_SESSIONCHANGE,
    SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_DEMAND_START, SERVICE_DESCRIPTIONW, SERVICE_ERROR_NORMAL,
    SERVICE_FAILURE_ACTIONSW, SERVICE_KERNEL_DRIVER, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START_PENDING,
    SERVICE_START_TYPE, SERVICE_STATUS, SERVICE_STATUS_CURRENT_STATE, SERVICE_STATUS_HANDLE, SERVICE_STOP,
    SERVICE_STOP_PENDING, SERVICE_STOPPED, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS, SetServiceStatus,
    StartServiceCtrlDispatcherW, StartServiceW,
};
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, GetCurrentProcess, GetExitCodeProcess, OpenProcessToken, ResetEvent, TerminateProcess,
    WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{WTS_SESSION_LOGOFF, WTS_SESSION_LOGON};
use windows::core::{HSTRING, Owned, PCWSTR, PWSTR, w};

/// The service's name, as `sc` and the Services console know it.
pub const NAME: &str = "PinnaceHost";
const DISPLAY_NAME: &str = "Pinnace Host";
const DESCRIPTION: &str =
    "Lets your paired phones see and use this PC, its lock screen and administrator prompts included.";
/// The argument the service starts the desktop process with.
pub const AGENT: &str = "--agent";
/// The argument Windows starts the service with.
pub const SERVICE: &str = "--service";
/// The argument the host starts in the tray with, its panel closed.
pub const IN_BACKGROUND: &str = "--background";
/// The exit code of a host the person quit, which the service leaves quit.
pub const QUIT: u32 = 0x5155_4954;
/// Set by the program opened from the Start menu while the host is quit, to start it with its panel open.
pub const START: PCWSTR = w!("Global\\PinnaceHostStart");
/// Set by `pinnace-host://enable`, to turn startup on, hide the Start menu shortcut, and run the host in the tray.
pub const ENABLE: PCWSTR = w!("Global\\PinnaceHostEnable");
/// Set by `pinnace-host://disable`, to turn startup off, restore the Start menu shortcut, and leave the host quit.
pub const DISABLE: PCWSTR = w!("Global\\PinnaceHostDisable");
/// The marker of a host the person set not to open at startup.
const NOT_AT_STARTUP: &str = "no-open-at-startup";

/// The console session's process ends: started again after this, doubling up to `LONGEST_WAIT` while it keeps ending
/// within a minute.
const FIRST_WAIT: Duration = Duration::from_secs(1);
const LONGEST_WAIT: Duration = Duration::from_secs(30);
/// No session is at the console, as for a moment while one user switches to another.
const NO_CONSOLE: u32 = u32::MAX;

static STOPPING: AtomicBool = AtomicBool::new(false);
static SESSIONS_CHANGED: AtomicBool = AtomicBool::new(false);
static SIGNED_IN: AtomicBool = AtomicBool::new(false);
static SIGNED_OUT: AtomicBool = AtomicBool::new(false);
static STATUS_HANDLE: AtomicUsize = AtomicUsize::new(0);

/// Runs as the service, until Windows stops it. Only Windows' service manager starts a program this way.
pub fn run() -> anyhow::Result<()> {
    let mut name: Vec<u16> = NAME.encode_utf16().chain(Some(0)).collect();
    let table = [
        SERVICE_TABLE_ENTRYW { lpServiceName: PWSTR(name.as_mut_ptr()), lpServiceProc: Some(service_main) },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    // SAFETY: the table and the name it points at live until the dispatcher returns, when the service has stopped.
    unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) }
        .map_err(|error| anyhow::anyhow!("not started as a service ({error}); see --help"))
}

unsafe extern "system" fn service_main(count: u32, _arguments: *mut PWSTR) {
    // SAFETY: the name is a static string; the handler takes no context.
    let handle = match unsafe { RegisterServiceCtrlHandlerExW(&HSTRING::from(NAME), Some(handler), None) } {
        Ok(handle) => handle,
        Err(error) => {
            log::error!("The service can't take Windows' requests: {error}");
            return;
        }
    };
    STATUS_HANDLE.store(handle.0 as usize, Ordering::SeqCst);
    report(SERVICE_START_PENDING);
    report(SERVICE_RUNNING);
    log::info!("Service started");
    supervise(count > 1);
    report(SERVICE_STOPPED);
    log::info!("Service stopped");
}

unsafe extern "system" fn handler(
    control: u32,
    event: u32,
    _data: *mut core::ffi::c_void,
    _context: *mut core::ffi::c_void,
) -> u32 {
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            STOPPING.store(true, Ordering::SeqCst);
            report(SERVICE_STOP_PENDING);
        }
        SERVICE_CONTROL_SESSIONCHANGE => {
            SESSIONS_CHANGED.store(true, Ordering::SeqCst);
            if event == WTS_SESSION_LOGON {
                SIGNED_IN.store(true, Ordering::SeqCst);
            }
            if event == WTS_SESSION_LOGOFF {
                SIGNED_OUT.store(true, Ordering::SeqCst);
            }
        }
        SERVICE_CONTROL_INTERROGATE => {}
        _ => return 120, // ERROR_CALL_NOT_IMPLEMENTED
    }
    NO_ERROR.0
}

fn report(state: SERVICE_STATUS_CURRENT_STATE) {
    let handle = SERVICE_STATUS_HANDLE(STATUS_HANDLE.load(Ordering::SeqCst) as *mut _);
    let accepted = if state == SERVICE_RUNNING {
        SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN | SERVICE_ACCEPT_SESSIONCHANGE
    } else {
        0
    };
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: accepted,
        dwWin32ExitCode: NO_ERROR.0,
        dwWaitHint: if state == SERVICE_RUNNING || state == SERVICE_STOPPED { 0 } else { 5000 },
        ..Default::default()
    };
    // SAFETY: the handle came from RegisterServiceCtrlHandlerExW and stays valid for the service's life.
    if let Err(error) = unsafe { SetServiceStatus(handle, &status) } {
        log::warn!("Couldn't tell Windows the service is {state:?}: {error}");
    }
}

/// Keeps the host running in the console's session until the service stops; opened `now` when installing started the
/// service, not Windows as it starts.
fn supervise(now: bool) {
    let program = match std::env::current_exe() {
        Ok(program) => program,
        Err(error) => {
            log::error!("The service can't find its own program: {error}");
            return;
        }
    };
    let start = match crate::system::shared_event(START) {
        Ok(start) => start,
        Err(error) => {
            log::error!("The Start menu can't start the host once it is quit: {error}");
            HANDLE::default()
        }
    };
    let enable = crate::system::shared_event(ENABLE).unwrap_or_default();
    let disable = crate::system::shared_event(DISABLE).unwrap_or_default();
    let mut wait = FIRST_WAIT;
    let mut with_panel = false;
    let mut quit = !now && !opens_at_startup();
    while !STOPPING.load(Ordering::SeqCst) {
        // SAFETY: a plain query.
        let session = unsafe { WTSGetActiveConsoleSessionId() };
        if session == NO_CONSOLE {
            std::thread::sleep(Duration::from_millis(500));
            continue;
        }
        if let Some(enabled) = apply_switch(&program, enable, disable) {
            quit = !enabled;
            if enabled {
                with_panel = false;
            }
        }
        // Checked once the host has ended, which it may before Windows says its sign-in ended.
        if std::mem::take(&mut quit) || SIGNED_OUT.swap(false, Ordering::SeqCst) && !opens_at_startup() {
            let Some(panel) = sleep_while_quit(&program, start, enable, disable, session) else { break };
            with_panel = panel;
            // Signing out while it is quit doesn't quit it again once opened.
            SIGNED_OUT.store(false, Ordering::SeqCst);
            continue;
        }
        SESSIONS_CHANGED.store(false, Ordering::SeqCst);
        let started = Instant::now();
        match launch(&program, session, std::mem::take(&mut with_panel)) {
            Ok(process) => {
                log::info!("Started the host in session {session}");
                match watch(&program, *process, enable, disable, session) {
                    None => continue,
                    Some(QUIT) => {
                        quit = true;
                        continue;
                    }
                    Some(_) => {}
                }
            }
            Err(error) => log::error!("Couldn't start the host in session {session}: {error}"),
        }
        if started.elapsed() >= Duration::from_secs(60) {
            wait = FIRST_WAIT;
        }
        let until = Instant::now() + wait;
        while Instant::now() < until && !STOPPING.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(200));
        }
        wait = (wait * 2).min(LONGEST_WAIT);
    }
}

/// Applies a pending `pinnace-host://enable` or `disable` switch from another app, if either was signaled.
fn apply_switch(program: &std::path::Path, enable: HANDLE, disable: HANDLE) -> Option<bool> {
    // SAFETY: valid shared event handles (or default invalid handles, which WaitForSingleObject ignores).
    unsafe {
        if !enable.is_invalid() && WaitForSingleObject(enable, 0) == WAIT_OBJECT_0 {
            set_opens_at_startup(true);
            crate::install::set_hidden(program, true);
            return Some(true);
        }
        if !disable.is_invalid() && WaitForSingleObject(disable, 0) == WAIT_OBJECT_0 {
            set_opens_at_startup(false);
            crate::install::set_hidden(program, false);
            return Some(false);
        }
    }
    None
}

/// Waits while the host is quit: until opened (`Some(true)` to show the panel), enabled in the background from another
/// app (`Some(false)`), or, while set to open at startup, someone signs in (`Some(false)`). `None` when stopping.
fn sleep_while_quit(
    program: &std::path::Path,
    start: HANDLE,
    enable: HANDLE,
    disable: HANDLE,
    session: u32,
) -> Option<bool> {
    let when = if opens_at_startup() { "at the next sign-in, or " } else { "" };
    log::info!("The host in session {session} is quit; it starts again {when}from the Start menu");
    SIGNED_IN.store(false, Ordering::SeqCst);
    // SAFETY: the event this service made, or none, which every call here fails on.
    unsafe {
        let _ = ResetEvent(start);
        while !STOPPING.load(Ordering::SeqCst) {
            if let Some(enabled) = apply_switch(program, enable, disable)
                && enabled
            {
                return Some(false);
            }
            if WaitForSingleObject(start, 500) == WAIT_OBJECT_0 {
                return Some(true);
            }
            if start.is_invalid() {
                std::thread::sleep(Duration::from_millis(500));
            }
            if opens_at_startup() && (SIGNED_IN.swap(false, Ordering::SeqCst) || WTSGetActiveConsoleSessionId() != session)
            {
                return Some(false);
            }
        }
    }
    None
}

/// Waits for `process`: its exit code when it ended by itself, none when it was ended here, as the service stops or the
/// console passes to another session.
fn watch(
    program: &std::path::Path,
    process: HANDLE,
    enable: HANDLE,
    disable: HANDLE,
    session: u32,
) -> Option<u32> {
    loop {
        let _ = apply_switch(program, enable, disable);
        // SAFETY: a live process handle.
        if unsafe { WaitForSingleObject(process, 500) } == WAIT_OBJECT_0 {
            let mut code = 0u32;
            // SAFETY: as above.
            unsafe {
                let _ = GetExitCodeProcess(process, &mut code);
            }
            log::warn!("The host in session {session} ended ({code})");
            return Some(code);
        }
        let stopping = STOPPING.load(Ordering::SeqCst);
        // SAFETY: a plain query.
        let moved =
            SESSIONS_CHANGED.swap(false, Ordering::SeqCst) && unsafe { WTSGetActiveConsoleSessionId() } != session;
        if stopping || moved {
            let why = if stopping { "the service stops" } else { "the console moved" };
            log::info!("Ending the host in session {session}: {why}");
            // SAFETY: as above. The host disables the virtual display adapter it leaves enabled when it next starts.
            unsafe {
                let _ = TerminateProcess(process, 0);
                WaitForSingleObject(process, 5000);
            }
            return None;
        }
    }
}

/// Starts the host as `SYSTEM` in `session`, on its user's desktop, in the tray unless `with_panel`.
fn launch(program: &std::path::Path, session: u32, with_panel: bool) -> windows::core::Result<Owned<HANDLE>> {
    // SAFETY: the tokens close as they drop, `session` outlives the call that reads it.
    let token = unsafe {
        let mut own = HANDLE::default();
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT | TOKEN_ADJUST_SESSIONID,
            &mut own,
        )?;
        let own = Owned::new(own);
        let mut token = HANDLE::default();
        // MAXIMUM_ALLOWED.
        let access = TOKEN_ACCESS_MASK(0x0200_0000);
        DuplicateTokenEx(*own, access, None, SecurityImpersonation, TokenPrimary, &mut token)?;
        let token = Owned::new(token);
        SetTokenInformation(*token, TokenSessionId, (&raw const session).cast(), size_of::<u32>() as u32)?;
        token
    };
    let background = if with_panel { "" } else { IN_BACKGROUND };
    let command = format!("\"{}\" {AGENT} {background}", program.display());
    crate::system::start_as(*token, program, &command, CREATE_NO_WINDOW, None)
}

/// Registers the service to start `program` with Windows, starting it again if it fails, and starts it. Run stopped
/// (`stop`), as installing does.
pub fn install(program: &std::path::Path) -> anyhow::Result<()> {
    let command = HSTRING::from(format!("\"{}\" {SERVICE}", program.display()));
    let display_name = HSTRING::from(DISPLAY_NAME);
    // SAFETY: handles close as they drop; strings and structures outlive the calls that read them.
    unsafe {
        let service = match open(NAME, SERVICE_ALL_ACCESS)? {
            // Installed before, perhaps from another folder: points it at `program`.
            Some(service) => {
                ChangeServiceConfigW(
                    service.0,
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_AUTO_START,
                    SERVICE_ERROR_NORMAL,
                    &command,
                    PCWSTR::null(),
                    None,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    &display_name,
                )?;
                service
            }
            None => {
                create(&HSTRING::from(NAME), &display_name, SERVICE_WIN32_OWN_PROCESS, SERVICE_AUTO_START, &command)?
            }
        };
        let mut description: Vec<u16> = DESCRIPTION.encode_utf16().chain(Some(0)).collect();
        let described = SERVICE_DESCRIPTIONW { lpDescription: PWSTR(description.as_mut_ptr()) };
        let _ = ChangeServiceConfig2W(service.0, SERVICE_CONFIG_DESCRIPTION, Some((&raw const described).cast()));
        // Started again 5 seconds after it fails, each time; the count of failures resets after a day.
        let mut actions = [SC_ACTION { Type: SC_ACTION_RESTART, Delay: 5000 }; 3];
        let failures = SERVICE_FAILURE_ACTIONSW {
            dwResetPeriod: 86_400,
            cActions: actions.len() as u32,
            lpsaActions: actions.as_mut_ptr(),
            ..Default::default()
        };
        let _ = ChangeServiceConfig2W(service.0, SERVICE_CONFIG_FAILURE_ACTIONS, Some((&raw const failures).cast()));
        // With an argument, which Windows starting the service gives none: the host opens now, whatever it opens at.
        StartServiceW(service.0, Some(&[w!("installed")]))?;
    }
    log::info!("Installed and started the system service");
    Ok(())
}

/// Stops the service, and the host it started with it, waiting until it has. Not installed or not running is fine.
pub fn stop() -> anyhow::Result<()> {
    let Some(service) = open(NAME, SERVICE_STOP | SERVICE_QUERY_STATUS)? else {
        return Ok(());
    };
    let until = Instant::now() + Duration::from_secs(30);
    let mut status = SERVICE_STATUS::default();
    // SAFETY: a live handle; the status is written in place. Asking a stopped service to stop fails, which is fine.
    unsafe {
        let _ = ControlService(service.0, SERVICE_CONTROL_STOP, &mut status);
        loop {
            QueryServiceStatus(service.0, &mut status)?;
            if status.dwCurrentState == SERVICE_STOPPED {
                return Ok(());
            }
            anyhow::ensure!(Instant::now() < until, "the system service didn't stop within 30 seconds");
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}

/// Stops the service and removes it. Not installed is fine.
pub fn uninstall() -> anyhow::Result<()> {
    stop()?;
    Ok(delete(NAME)?)
}

/// Registers the kernel driver at `image`, which Windows loads when a device calls for it.
pub fn add_driver(name: &str, image: &str) -> windows::core::Result<()> {
    let name = HSTRING::from(name);
    create(&name, &name, SERVICE_KERNEL_DRIVER, SERVICE_DEMAND_START, &HSTRING::from(image)).map(drop)
}

/// Removes the service or driver `name` from Windows' list. Not there is fine.
pub fn delete(name: &str) -> windows::core::Result<()> {
    let Some(service) = open(name, SERVICE_ALL_ACCESS)? else {
        return Ok(());
    };
    // SAFETY: a live handle.
    unsafe { DeleteService(service.0)? };
    log::info!("Removed the service {name}");
    Ok(())
}

/// Whether the service opens the host as Windows starts and at each sign-in: unless turned off.
pub fn opens_at_startup() -> bool {
    !crate::system::data_dir().join(NOT_AT_STARTUP).exists()
}

pub fn set_opens_at_startup(on: bool) {
    let marker = crate::system::data_dir().join(NOT_AT_STARTUP);
    let changed = if on { std::fs::remove_file(&marker) } else { std::fs::write(&marker, b"") };
    if let Err(error) = changed {
        log::warn!("Couldn't turn opening at startup {}: {error}", if on { "on" } else { "off" });
    }
}

/// Whether the service is installed, which any user may ask.
pub fn is_installed() -> bool {
    exists(NAME)
}

/// Whether Windows knows a service or driver `name`, which any user may ask.
pub fn exists(name: &str) -> bool {
    open(name, SERVICE_QUERY_STATUS).is_ok_and(|service| service.is_some())
}

fn create(
    name: &HSTRING,
    display_name: &HSTRING,
    kind: ENUM_SERVICE_TYPE,
    start: SERVICE_START_TYPE,
    command: &HSTRING,
) -> windows::core::Result<Managed> {
    // SAFETY: handles close as they drop; the strings outlive the call.
    unsafe {
        let manager = Managed(OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ALL_ACCESS)?);
        CreateServiceW(
            manager.0,
            name,
            display_name,
            SERVICE_ALL_ACCESS,
            kind,
            start,
            SERVICE_ERROR_NORMAL,
            command,
            PCWSTR::null(),
            None,
            PCWSTR::null(),
            PCWSTR::null(),
            PCWSTR::null(),
        )
        .map(Managed)
    }
}

/// The service or driver `name`, opened for `access`; none when Windows doesn't know it.
fn open(name: &str, access: u32) -> windows::core::Result<Option<Managed>> {
    // SAFETY: handles close as they drop.
    unsafe {
        let manager = Managed(OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT)?);
        match OpenServiceW(manager.0, &HSTRING::from(name), access) {
            Ok(service) => Ok(Some(Managed(service))),
            Err(error) if error.code() == ERROR_SERVICE_DOES_NOT_EXIST.to_hresult() => Ok(None),
            Err(error) => Err(error),
        }
    }
}

/// A handle from the service manager, closed when dropped.
struct Managed(SC_HANDLE);

impl Drop for Managed {
    fn drop(&mut self) {
        // SAFETY: a handle the service manager gave, closed once.
        let _ = unsafe { CloseServiceHandle(self.0) };
    }
}
