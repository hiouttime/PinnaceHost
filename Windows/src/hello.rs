//! Checking a Windows Hello PIN. Windows has no call that takes one: only its own prompt does. So the system service's
//! host starts this program again as the person signed in (`ask`), which has Windows ask for the PIN, types the PIN a
//! device sent into that prompt, and takes the prompt's answer (`verify`).
//!
//! The prompt also passes on a face or a fingerprint, which would let a wrong PIN through while the person sits at the
//! PC, so a PC that can read either isn't asked this way.

use std::sync::LazyLock;
use std::time::{Duration, Instant};

use windows::Security::Credentials::UI::{
    UserConsentVerificationResult, UserConsentVerifier, UserConsentVerifierAvailability,
};
use windows::Win32::Devices::BiometricFramework::{WinBioEnumBiometricUnits, WinBioFree};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, WAIT_OBJECT_0};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, PROCESS_CREATION_FLAGS, TerminateProcess, WaitForSingleObject,
};
use windows::Win32::System::WinRT::IUserConsentVerifierInterop;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DispatchMessageW, EnumWindows, GetForegroundWindow, GetSystemMetrics, IsWindowVisible, MSG,
    MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, QS_ALLINPUT, SM_CXSCREEN, SM_CYSCREEN, TranslateMessage,
    WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE,
};
use windows::core::{BOOL, HSTRING, RuntimeType, factory, w};
use windows_future::{AsyncStatus, IAsyncOperation};

use crate::i18n::{T, t};
use crate::launcher::{class_name, is_cloaked, process_path, window_pid};
use crate::{desk, input, system};

/// The argument that makes a run of this program the one that asks (`ask`).
pub const HELLO: &str = "--hello";

/// What `ask` exits with once Windows has verified the person, and where it can't ask for the PIN alone. Neither is a
/// code a crash or another failure ends with.
const VERIFIED: u32 = 0x4845_4C4F;
const UNAVAILABLE: u32 = 0x4845_4C58;

/// How long the prompt may take to show, to be ready for typing once in front, and to answer.
const SHOW_TIMEOUT: Duration = Duration::from_secs(6);
const SETTLE: Duration = Duration::from_millis(700);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(4);

/// Whether a device may pair with this PC's PIN, if it has one. Asked once: listing the readers may start a service.
pub fn takes_pin() -> bool {
    static TAKES: LazyLock<bool> = LazyLock::new(|| system::is_agent() && !reads_biometrics());
    *TAKES
}

/// Whether `pin` is the signed-in person's Windows Hello PIN; `None` where Windows can't be asked for the PIN alone.
/// Every wrong one counts toward Windows' own limit on wrong PINs. Only for the system service's host, with the screen
/// unlocked: Windows lets no lesser program type into the prompt. Takes some seconds.
pub fn verify(pin: &str) -> Option<bool> {
    crate::input_desktop::follow();
    if prompt().is_some() {
        log::warn!("Windows Hello is asking for another app: the PIN isn't checked");
        return Some(false);
    }
    let started = std::env::current_exe().map_err(windows::core::Error::from).and_then(|program| {
        let command = format!("\"{}\" {HELLO}", program.display());
        system::start_as(*system::console_user()?, &program, &command, PROCESS_CREATION_FLAGS(0), None)
    });
    let asking = match started {
        Ok(asking) => asking,
        Err(error) => {
            log::warn!("Windows Hello can't be asked: {error}");
            return None;
        }
    };
    let since = Instant::now();
    let window = loop {
        if let Some(code) = exit_code(*asking, Duration::from_millis(50)) {
            log::info!("Windows Hello ended with {code:#x} before its prompt showed");
            return (code != UNAVAILABLE).then_some(false);
        }
        if let Some(window) = prompt() {
            break window;
        }
        if since.elapsed() > SHOW_TIMEOUT {
            // SAFETY: a plain query.
            let front = unsafe { GetForegroundWindow() };
            log::warn!("No Windows Hello prompt showed; in front is {}", describe(front));
            end(*asking);
            return Some(false);
        }
    };
    log::info!("Windows Hello's prompt showed after {:?}", since.elapsed());

    let broker = window_pid(window);
    // SAFETY: a plain query.
    let in_front = || window_pid(unsafe { GetForegroundWindow() }) == broker;
    desk::bring_forward(window);
    std::thread::sleep(SETTLE);
    if input::type_characters(pin, in_front) {
        // The prompt may take a PIN of the right length without Enter.
        std::thread::sleep(Duration::from_millis(300));
        if in_front() {
            input::press_enter();
        }
    } else {
        // SAFETY: a plain query.
        log::warn!("Windows Hello's prompt isn't in front, {} is", describe(unsafe { GetForegroundWindow() }));
    }
    let code = exit_code(*asking, ANSWER_TIMEOUT);
    match code {
        Some(code) => log::info!("Windows Hello ended with {code:#x}"),
        // A wrong PIN leaves the prompt asking for another.
        None => {
            let closed = desk::close(window, true);
            log::info!("Windows Hello took no PIN; its prompt closed: {closed}");
            end(*asking);
        }
    }
    Some(code == Some(VERIFIED))
}

/// Windows Hello's prompt, if it shows.
fn prompt() -> Option<HWND> {
    unsafe extern "system" fn found(window: HWND, prompt: LPARAM) -> BOOL {
        // SAFETY: `prompt` is the Option `prompt` passed, alive for the enumeration; the rest are plain queries.
        unsafe {
            if IsWindowVisible(window).as_bool()
                && !is_cloaked(window)
                && process_path(window_pid(window))
                    .is_some_and(|path| path.to_lowercase().ends_with("\\system32\\credentialuibroker.exe"))
            {
                *(prompt.0 as *mut Option<HWND>) = Some(window);
                return false.into();
            }
        }
        true.into()
    }
    let mut prompt: Option<HWND> = None;
    // SAFETY: the callback only touches `prompt`, which outlives the call.
    unsafe {
        let _ = EnumWindows(Some(found), LPARAM(&mut prompt as *mut Option<HWND> as isize));
    }
    prompt
}

/// A window's class and program, for the log.
fn describe(window: HWND) -> String {
    format!("\"{}\" of {}", class_name(window), process_path(window_pid(window)).unwrap_or_default())
}

/// What `process` exited with, if it does within `wait`.
fn exit_code(process: HANDLE, wait: Duration) -> Option<u32> {
    let mut code = 0;
    // SAFETY: plain calls on a handle the caller holds.
    unsafe {
        if WaitForSingleObject(process, wait.as_millis() as u32) != WAIT_OBJECT_0 {
            return None;
        }
        GetExitCodeProcess(process, &mut code).ok()?;
    }
    Some(code)
}

fn end(process: HANDLE) {
    // SAFETY: a plain call on a handle the caller holds; one that has exited already stays so.
    let _ = unsafe { TerminateProcess(process, 1) };
}

/// Has Windows ask the person signed in for their PIN, and exits with its answer.
pub fn ask() -> ! {
    let code = match consent() {
        Ok(Some(UserConsentVerificationResult::Verified)) => VERIFIED,
        Ok(Some(refused)) => refused.0 as u32,
        Ok(None) => UNAVAILABLE,
        Err(error) => error.code().0 as u32,
    };
    std::process::exit(code as i32)
}

/// Windows' answer; `None` where it can't ask for the PIN alone.
fn consent() -> windows::core::Result<Option<UserConsentVerificationResult>> {
    // SAFETY: once, on this process's only thread.
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.ok()?;
    if reads_biometrics()
        || finish(&UserConsentVerifier::CheckAvailabilityAsync()?)? != UserConsentVerifierAvailability::Available
    {
        return Ok(None);
    }
    // The prompt belongs to a window, and shows over it: a dot in the middle of the screen.
    // SAFETY: a window of a class Windows has, on this thread, which `finish` pumps the messages of.
    let operation: IAsyncOperation<UserConsentVerificationResult> = unsafe {
        let owner = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("STATIC"),
            w!("Pinnace"),
            WS_POPUP | WS_VISIBLE,
            GetSystemMetrics(SM_CXSCREEN) / 2,
            GetSystemMetrics(SM_CYSCREEN) / 2,
            1,
            1,
            None,
            None,
            None,
            None,
        )?;
        factory::<UserConsentVerifier, IUserConsentVerifierInterop>()?
            .RequestVerificationForWindowAsync(owner, &HSTRING::from(t(T::HelloMessage)))?
    };
    finish(&operation).map(Some)
}

/// Whether this PC has a face or fingerprint reader, or can't say.
fn reads_biometrics() -> bool {
    /// `WINBIO_TYPE_ANY`: every kind of reader.
    const ANY: u32 = 0x00FF_FFFF;
    let mut units = std::ptr::null_mut();
    let mut count = 0;
    // SAFETY: the array the call allocates is freed unread.
    unsafe {
        let listed = WinBioEnumBiometricUnits(ANY, &mut units, &mut count);
        if !units.is_null() {
            let _ = WinBioFree(units.cast());
        }
        listed.is_err() || count > 0
    }
}

/// Waits for `operation`, handling this thread's messages meanwhile, as the prompt's owner has to.
fn finish<R: RuntimeType + 'static>(operation: &IAsyncOperation<R>) -> windows::core::Result<R> {
    while operation.Status()? == AsyncStatus::Started {
        let mut message = MSG::default();
        // SAFETY: plain calls on this thread's own queue.
        unsafe {
            MsgWaitForMultipleObjects(None, false, 50, QS_ALLINPUT);
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
    operation.GetResults()
}
