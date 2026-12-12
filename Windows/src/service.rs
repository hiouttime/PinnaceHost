//! The system service: the host as a `SYSTEM` service and the desktop process it starts, as the Windows design has it.
//! The lock screen and UAC's prompts show on a desktop of their own, which only a process running as `SYSTEM` may
//! capture and send input to. So the service, which runs in session 0 with no desktop, starts the host itself as
//! `SYSTEM` in the session at the PC's console (`--agent`), starts it again when it ends, and moves it when the console
//! passes to another session, as when another user signs in. That process follows the desktop taking input
//! (`input_desktop`), and opens what the person asks for, apps, pages and files, as the user signed in at the console
//! (`system::open_for_user`), never as `SYSTEM`.
//!
//! `--install-service` registers the service and starts it; `--uninstall-service` stops and removes it. Both need an
//! administrator.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, ERROR_SERVICE_DOES_NOT_EXIST, HANDLE, NO_ERROR, WAIT_OBJECT_0};
use windows::Win32::Security::{
    DuplicateTokenEx, SecurityImpersonation, SetTokenInformation, TOKEN_ACCESS_MASK, TOKEN_ADJUST_DEFAULT,
    TOKEN_ADJUST_SESSIONID, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_QUERY, TokenPrimary, TokenSessionId,
};
use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;
use windows::Win32::System::Services::{
    ChangeServiceConfig2W, CloseServiceHandle, ControlService, CreateServiceW, DeleteService, OpenSCManagerW,
    OpenServiceW, RegisterServiceCtrlHandlerExW, SC_ACTION, SC_ACTION_RESTART, SC_MANAGER_ALL_ACCESS,
    SERVICE_ACCEPT_SESSIONCHANGE, SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_ALL_ACCESS,
    SERVICE_AUTO_START, SERVICE_CONFIG_DESCRIPTION, SERVICE_CONFIG_FAILURE_ACTIONS, SERVICE_CONTROL_INTERROGATE,
    SERVICE_CONTROL_SESSIONCHANGE, SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_DESCRIPTIONW,
    SERVICE_ERROR_NORMAL, SERVICE_FAILURE_ACTIONSW, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START_PENDING,
    SERVICE_STATUS, SERVICE_STATUS_CURRENT_STATE, SERVICE_STATUS_HANDLE, SERVICE_STOP_PENDING,
    SERVICE_STOPPED, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS, StartServiceCtrlDispatcherW, StartServiceW,
    SetServiceStatus,
};
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, GetCurrentProcess, GetExitCodeProcess, OpenProcessToken,
    PROCESS_INFORMATION, STARTUPINFOW, TerminateProcess, WaitForSingleObject,
};
use windows::Win32::System::Threading::CreateProcessAsUserW;
use windows::core::{HSTRING, PCWSTR, PWSTR, w};

/// The service's name, as `sc` and the Services console know it.
pub const NAME: &str = "PinnaceHost";
const DISPLAY_NAME: &str = "Pinnace Host";
const DESCRIPTION: &str =
    "Lets your paired phones see and use this PC, its lock screen and administrator prompts included.";
/// The argument the service starts the desktop process with.
pub const AGENT: &str = "--agent";
/// The argument Windows starts the service with.
pub const SERVICE: &str = "--service";

/// The console session's process ends: started again after this, doubling up to `LONGEST_WAIT` while it keeps ending
/// within a minute.
const FIRST_WAIT: Duration = Duration::from_secs(1);
const LONGEST_WAIT: Duration = Duration::from_secs(30);
/// No session is at the console, as for a moment while one user switches to another.
const NO_CONSOLE: u32 = u32::MAX;

static STOPPING: AtomicBool = AtomicBool::new(false);
static SESSIONS_CHANGED: AtomicBool = AtomicBool::new(false);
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

unsafe extern "system" fn service_main(_count: u32, _arguments: *mut PWSTR) {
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
    supervise();
    report(SERVICE_STOPPED);
    log::info!("Service stopped");
}

unsafe extern "system" fn handler(
    control: u32,
    _event: u32,
    _data: *mut core::ffi::c_void,
    _context: *mut core::ffi::c_void,
) -> u32 {
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            STOPPING.store(true, Ordering::SeqCst);
            report(SERVICE_STOP_PENDING);
        }
        SERVICE_CONTROL_SESSIONCHANGE => SESSIONS_CHANGED.store(true, Ordering::SeqCst),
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

/// Keeps the host running in the console's session until the service stops.
fn supervise() {
    let program = match std::env::current_exe() {
        Ok(program) => program,
        Err(error) => {
            log::error!("The service can't find its own program: {error}");
            return;
        }
    };
    let mut wait = FIRST_WAIT;
    while !STOPPING.load(Ordering::SeqCst) {
        // SAFETY: a plain query.
        let session = unsafe { WTSGetActiveConsoleSessionId() };
        if session == NO_CONSOLE {
            std::thread::sleep(Duration::from_millis(500));
            continue;
        }
        SESSIONS_CHANGED.store(false, Ordering::SeqCst);
        let started = Instant::now();
        match launch(&program, session) {
            Ok(process) => {
                log::info!("Started the host in session {session}");
                let ended = watch(process, session);
                // SAFETY: the process handle CreateProcessAsUserW gave; not used after.
                unsafe {
                    let _ = CloseHandle(process);
                }
                if !ended {
                    continue;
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

/// Waits for `process`: true when it ended by itself, false when it was ended here, as the service stops or the console
/// passes to another session.
fn watch(process: HANDLE, session: u32) -> bool {
    loop {
        // SAFETY: a live process handle.
        if unsafe { WaitForSingleObject(process, 500) } == WAIT_OBJECT_0 {
            let mut code = 0u32;
            // SAFETY: as above.
            unsafe {
                let _ = GetExitCodeProcess(process, &mut code);
            }
            log::warn!("The host in session {session} ended ({code})");
            return true;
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
            return false;
        }
    }
}

/// Starts the host as `SYSTEM` in `session`, on its user's desktop.
fn launch(program: &std::path::Path, session: u32) -> windows::core::Result<HANDLE> {
    // SAFETY: every handle is closed below; strings and blocks outlive the calls that read them.
    unsafe {
        let mut own = HANDLE::default();
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT | TOKEN_ADJUST_SESSIONID,
            &mut own,
        )?;
        let mut token = HANDLE::default();
        // MAXIMUM_ALLOWED.
        let access = TOKEN_ACCESS_MASK(0x0200_0000);
        let duplicated = DuplicateTokenEx(own, access, None, SecurityImpersonation, TokenPrimary, &mut token);
        let _ = CloseHandle(own);
        duplicated?;
        let started = (|| {
            SetTokenInformation(token, TokenSessionId, (&raw const session).cast(), size_of::<u32>() as u32)?;
            let mut environment = std::ptr::null_mut();
            CreateEnvironmentBlock(&mut environment, Some(token), false)?;
            let mut command: Vec<u16> =
                format!("\"{}\" {AGENT} {}", program.display(), crate::autostart::IN_BACKGROUND)
                    .encode_utf16()
                    .chain(Some(0))
                    .collect();
            let desktop = w!("winsta0\\default");
            let startup = STARTUPINFOW {
                cb: size_of::<STARTUPINFOW>() as u32,
                lpDesktop: PWSTR(desktop.as_ptr() as *mut u16),
                ..Default::default()
            };
            let mut process = PROCESS_INFORMATION::default();
            let created = CreateProcessAsUserW(
                Some(token),
                &HSTRING::from(program.as_os_str()),
                Some(PWSTR(command.as_mut_ptr())),
                None,
                None,
                false,
                CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW,
                Some(environment),
                PCWSTR::null(),
                &startup,
                &mut process,
            );
            let _ = DestroyEnvironmentBlock(environment);
            created?;
            let _ = CloseHandle(process.hThread);
            Ok(process.hProcess)
        })();
        let _ = CloseHandle(token);
        started
    }
}

/// Registers the service to start with Windows, starting it again if it fails, and starts it. The host no longer opens
/// at sign-in on its own: the service starts it.
pub fn install() -> anyhow::Result<()> {
    let program = std::env::current_exe()?;
    let command = HSTRING::from(format!("\"{}\" {SERVICE}", program.display()));
    // SAFETY: handles are closed below; strings and structures outlive the calls that read them.
    unsafe {
        let manager = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ALL_ACCESS)?;
        let service = match OpenServiceW(manager, &HSTRING::from(NAME), SERVICE_ALL_ACCESS) {
            Ok(service) => service,
            Err(_) => CreateServiceW(
                manager,
                &HSTRING::from(NAME),
                &HSTRING::from(DISPLAY_NAME),
                SERVICE_ALL_ACCESS,
                SERVICE_WIN32_OWN_PROCESS,
                SERVICE_AUTO_START,
                SERVICE_ERROR_NORMAL,
                &command,
                PCWSTR::null(),
                None,
                PCWSTR::null(),
                PCWSTR::null(),
                PCWSTR::null(),
            )
            .inspect_err(|_| {
                let _ = CloseServiceHandle(manager);
            })?,
        };
        let mut description: Vec<u16> = DESCRIPTION.encode_utf16().chain(Some(0)).collect();
        let described = SERVICE_DESCRIPTIONW { lpDescription: PWSTR(description.as_mut_ptr()) };
        let _ = ChangeServiceConfig2W(service, SERVICE_CONFIG_DESCRIPTION, Some((&raw const described).cast()));
        // Started again 5 seconds after it fails, each time; the count of failures resets after a day.
        let mut actions = [SC_ACTION { Type: SC_ACTION_RESTART, Delay: 5000 }; 3];
        let failures = SERVICE_FAILURE_ACTIONSW {
            dwResetPeriod: 86_400,
            cActions: actions.len() as u32,
            lpsaActions: actions.as_mut_ptr(),
            ..Default::default()
        };
        let _ = ChangeServiceConfig2W(service, SERVICE_CONFIG_FAILURE_ACTIONS, Some((&raw const failures).cast()));
        let started = StartServiceW(service, None);
        let _ = CloseServiceHandle(service);
        let _ = CloseServiceHandle(manager);
        if let Err(error) = started {
            // Already running is fine.
            if error.code() != windows::Win32::Foundation::ERROR_SERVICE_ALREADY_RUNNING.to_hresult() {
                return Err(error.into());
            }
        }
    }
    if crate::autostart::is_on() {
        let _ = crate::autostart::set(false);
    }
    log::info!("Installed and started the system service");
    Ok(())
}

/// Stops the service and removes it. Not installed is fine.
pub fn uninstall() -> anyhow::Result<()> {
    // SAFETY: handles are closed below.
    unsafe {
        let manager = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ALL_ACCESS)?;
        let service = match OpenServiceW(manager, &HSTRING::from(NAME), SERVICE_ALL_ACCESS) {
            Ok(service) => service,
            Err(error) => {
                let _ = CloseServiceHandle(manager);
                if error.code() == ERROR_SERVICE_DOES_NOT_EXIST.to_hresult() {
                    return Ok(());
                }
                return Err(error.into());
            }
        };
        let mut status = SERVICE_STATUS::default();
        let _ = ControlService(service, SERVICE_CONTROL_STOP, &mut status);
        let deleted = DeleteService(service);
        let _ = CloseServiceHandle(service);
        let _ = CloseServiceHandle(manager);
        deleted?;
    }
    log::info!("Removed the system service");
    Ok(())
}

/// Whether the service is installed, which any user may ask.
pub fn is_installed() -> bool {
    use windows::Win32::System::Services::SC_MANAGER_CONNECT;
    // SAFETY: handles are closed below.
    unsafe {
        let Ok(manager) = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) else {
            return false;
        };
        let service = OpenServiceW(manager, &HSTRING::from(NAME), SERVICE_QUERY_STATUS);
        let installed = service.is_ok();
        if let Ok(service) = service {
            let _ = CloseServiceHandle(service);
        }
        let _ = CloseServiceHandle(manager);
        installed
    }
}
