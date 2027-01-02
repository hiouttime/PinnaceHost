//! What the host asks of Windows itself: where it keeps its files, sealing them to this user, the computer's and
//! user's names, and checking the login password.

use std::io::{BufReader, PipeReader, PipeWriter};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use pinnace_protocol::codec::UnlockMethod;
use pinnace_protocol::trust::LoginPassword;
use pinnace_host_common::Vault;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCOUNT_RESTRICTION, HANDLE, HANDLE_FLAG_INHERIT, HLOCAL, LocalFree, SetHandleInformation,
};
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use windows::Win32::Security::{LOGON32_LOGON_INTERACTIVE, LOGON32_PROVIDER_DEFAULT, LogonUserW};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Registry::{HKEY, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::System::SystemInformation::{ComputerNamePhysicalDnsHostname, GetComputerNameExW};
use windows::Win32::System::Threading::PROCESS_CREATION_FLAGS;
use windows::Win32::UI::Shell::FOLDERID_RoamingAppData;
use windows::core::{BSTR, HSTRING, Interface, Owned, PCWSTR, PWSTR};

/// `%APPDATA%\Pinnace`, made if missing.
static DATA_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Keeps the identity and paired devices in `dir`, not the user's own, as a test run does (`console`).
#[cfg(feature = "probe")]
pub fn use_data_dir(dir: PathBuf) {
    let _ = DATA_DIR.set(dir);
}

pub fn data_dir() -> PathBuf {
    let dir = DATA_DIR.get().cloned().unwrap_or_else(|| roaming_app_data().join("Pinnace"));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// This account's roaming application data: the user's own, or `SYSTEM`'s for the service, which has no `APPDATA` in
/// its environment.
fn roaming_app_data() -> PathBuf {
    known_folder(&FOLDERID_RoamingAppData, None)
        .or_else(|| std::env::var_os("APPDATA").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// The roaming application data of the person using the PC, where `roaming_app_data` is `SYSTEM`'s to the host.
pub fn user_app_data() -> Option<PathBuf> {
    known_folder(&FOLDERID_RoamingAppData, Some(*person().ok()?))
}

pub fn windows_folder() -> PathBuf {
    std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
}

/// A folder Windows knows by `id`, as Program Files: `user`'s, or this process's own user's.
pub fn known_folder(id: &windows::core::GUID, user: Option<HANDLE>) -> Option<PathBuf> {
    use windows::Win32::UI::Shell::{KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    // SAFETY: a plain call; `user` lives for it.
    unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, user) }.ok().and_then(taken).map(PathBuf::from)
}

/// A text the shell allocated for its caller, freed once copied.
pub fn taken(text: PWSTR) -> Option<String> {
    // SAFETY: only given what the shell just allocated, NUL-terminated.
    unsafe {
        let copy = text.to_string().ok();
        CoTaskMemFree(Some(text.0.cast()));
        copy
    }
}

/// The text `name` holds in the machine's registry, under `key`.
pub fn registry_text(key: &str, name: &str) -> Option<String> {
    let (key, name) = (HSTRING::from(key), HSTRING::from(name));
    let mut size = 0u32;
    // SAFETY: the first call only measures the text; the second writes at most `size` bytes into a buffer that large.
    unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, &key, &name, RRF_RT_REG_SZ, None, None, Some(&mut size)).ok().ok()?;
        let mut text = vec![0u16; size as usize / 2];
        let into = Some(text.as_mut_ptr().cast());
        RegGetValueW(HKEY_LOCAL_MACHINE, &key, &name, RRF_RT_REG_SZ, None, into, Some(&mut size)).ok().ok()?;
        let length = text.iter().position(|&unit| unit == 0).unwrap_or(text.len());
        Some(String::from_utf16_lossy(&text[..length]))
    }
}

/// Whether this process runs as an administrator, as the host does: what it installs, Windows asks no one to approve.
pub fn is_elevated() -> bool {
    // SAFETY: a plain query.
    unsafe { windows::Win32::UI::Shell::IsUserAnAdmin() }.as_bool()
}

/// Runs `program` with `arguments` as an administrator, which Windows asks the person to approve unless this process is
/// one already, and waits for its exit code.
pub fn run_as_administrator(program: &std::path::Path, arguments: &str) -> anyhow::Result<u32> {
    use std::os::windows::process::CommandExt;
    use windows::Win32::Foundation::WAIT_OBJECT_0;
    use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
    use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    if is_elevated() {
        let status = std::process::Command::new(program)
            .raw_arg(arguments)
            .creation_flags(windows::Win32::System::Threading::CREATE_NO_WINDOW.0)
            .status()?;
        return Ok(status.code().unwrap_or(1) as u32);
    }
    let parameters = HSTRING::from(arguments);
    let program = HSTRING::from(program.as_os_str());
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: windows::core::w!("runas"),
        lpFile: PCWSTR(program.as_ptr()),
        lpParameters: PCWSTR(parameters.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    // SAFETY: `info` and the strings it points at live for the call; the process handle it returns is closed here.
    unsafe {
        ShellExecuteExW(&mut info).map_err(|error| anyhow::anyhow!("not approved: {}", error.message()))?;
        let process = info.hProcess;
        if process.is_invalid() {
            anyhow::bail!("it didn't start");
        }
        let waited = WaitForSingleObject(process, INFINITE);
        let mut code = 1u32;
        let _ = GetExitCodeProcess(process, &mut code);
        let _ = CloseHandle(process);
        if waited != WAIT_OBJECT_0 {
            anyhow::bail!("it didn't finish");
        }
        Ok(code)
    }
}

/// Makes the auto-reset event `name`, which `SYSTEM` and the signed-in user's own processes may set: a host running as
/// `SYSTEM` makes it for the program the person opens again, which only signals it, to reach.
pub fn shared_event(name: PCWSTR) -> windows::core::Result<HANDLE> {
    use windows::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    use windows::Win32::System::Threading::CreateEventW;
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: the descriptor the conversion allocates outlives the call that reads it, then is freed.
    unsafe {
        // `SYSTEM` may do anything with it; interactive users may wait on it and set it (SYNCHRONIZE | EVENT_MODIFY_STATE).
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            windows::core::w!("D:(A;;GA;;;SY)(A;;0x100002;;;IU)"),
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        let event = CreateEventW(Some(&attributes), false, false, name);
        LocalFree(Some(HLOCAL(descriptor.0)));
        event
    }
}

/// Sets the event `name` another process made; false when there is none.
pub fn set_event(name: PCWSTR) -> bool {
    use windows::Win32::System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent};
    // SAFETY: the handle opened is closed again.
    unsafe {
        let Ok(event) = OpenEventW(EVENT_MODIFY_STATE, false, name) else { return false };
        let set = SetEvent(event).is_ok();
        let _ = CloseHandle(event);
        set
    }
}

/// Whether a process that still runs has made the event `name`.
pub fn has_event(name: PCWSTR) -> bool {
    use windows::Win32::System::Threading::{EVENT_MODIFY_STATE, OpenEventW};
    // SAFETY: the handle opened is closed again.
    unsafe {
        let Ok(event) = OpenEventW(EVENT_MODIFY_STATE, false, name) else { return false };
        let _ = CloseHandle(event);
        true
    }
}

/// Mixed into every seal, so a blob another app sealed for this user doesn't open as one of ours.
const ENTROPY: &[u8] = b"pinnace-host-windows-v1";

fn blob(bytes: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB { cbData: bytes.len() as u32, pbData: bytes.as_ptr() as *mut u8 }
}

fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
    // SAFETY: DPAPI handed back `cbData` bytes at `pbData`, which are ours to free with LocalFree.
    unsafe {
        let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(Some(HLOCAL(out.pbData.cast())));
        bytes
    }
}

/// Seals `data` to this Windows user with DPAPI: only a process running as this user can open it.
pub fn seal(data: &[u8]) -> anyhow::Result<Vec<u8>> {
    let mut out = CRYPT_INTEGER_BLOB::default();
    let entropy = blob(ENTROPY);
    // SAFETY: the input blobs point at live slices for the call; `out` is filled by DPAPI.
    unsafe {
        CryptProtectData(&blob(data), PCWSTR::null(), Some(&entropy), None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)?;
    }
    Ok(take(out))
}

/// Opens what `seal` sealed; fails for anything else.
pub fn unseal(sealed: &[u8]) -> anyhow::Result<Vec<u8>> {
    let mut out = CRYPT_INTEGER_BLOB::default();
    let entropy = blob(ENTROPY);
    // SAFETY: as in `seal`.
    unsafe {
        CryptUnprotectData(&blob(sealed), None, Some(&entropy), None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)?;
    }
    Ok(take(out))
}

/// Reads and opens a sealed file in the data directory; `None` if it is missing or doesn't open.
pub fn read_sealed(name: &str) -> Option<Vec<u8>> {
    let sealed = std::fs::read(data_dir().join(name)).ok()?;
    match unseal(&sealed) {
        Ok(data) => Some(data),
        Err(error) => {
            log::error!("{name} doesn't open for this user ({error}); ignoring it");
            None
        }
    }
}

/// Seals `data` and writes it to the data directory, replacing the file whole.
pub fn write_sealed(name: &str, data: &[u8]) -> anyhow::Result<()> {
    let dir = data_dir();
    let temporary = dir.join(format!("{name}.tmp"));
    std::fs::write(&temporary, seal(data)?)?;
    std::fs::rename(&temporary, dir.join(name))?;
    Ok(())
}

/// The data directory as the shared host keeps its files there, the device key and the paired devices, sealed to this
/// user as the rest are.
pub struct Sealed;

impl Vault for Sealed {
    fn read(&self, name: &str) -> Option<Vec<u8>> {
        read_sealed(name)
    }

    fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
        if bytes.is_empty() {
            let _ = std::fs::remove_file(data_dir().join(name));
            return Ok(());
        }
        write_sealed(name, bytes).map_err(std::io::Error::other)
    }
}

fn wide_to_string(buffer: &[u16]) -> String {
    let end = buffer.iter().position(|unit| *unit == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}

/// The computer's name, as people see it in Settings › System › About.
pub fn computer_name() -> String {
    let mut buffer = [0u16; 256];
    let mut size = buffer.len() as u32;
    // SAFETY: `buffer` holds `size` units.
    let named = unsafe {
        GetComputerNameExW(ComputerNamePhysicalDnsHostname, Some(PWSTR(buffer.as_mut_ptr())), &mut size)
    };
    match named {
        Ok(()) => wide_to_string(&buffer[..size as usize]),
        Err(_) => std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows PC".into()),
    }
}

/// The account name of the person signed in to this session, which their login password goes with; empty while no one
/// is.
pub fn user_name() -> String {
    account().1
}

/// The account of the person signed in to this session: the computer's name for a local account (a Microsoft account
/// included), the domain's for a domain account, so its password is checked where it lives, and its own name.
fn account() -> (String, String) {
    use windows::Win32::System::RemoteDesktop::{
        WTS_CURRENT_SESSION, WTS_INFO_CLASS, WTSDomainName, WTSFreeMemory, WTSQuerySessionInformationW, WTSUserName,
    };
    let query = |class: WTS_INFO_CLASS| {
        let mut buffer = PWSTR::null();
        let mut bytes = 0u32;
        // SAFETY: the buffer the call allocates is a NUL-terminated string, read before it is freed.
        unsafe {
            WTSQuerySessionInformationW(None, WTS_CURRENT_SESSION, class, &mut buffer, &mut bytes).ok()?;
            let text = buffer.to_string().ok();
            WTSFreeMemory(buffer.0.cast());
            text
        }
    };
    (query(WTSDomainName).unwrap_or_default(), query(WTSUserName).unwrap_or_default())
}

/// Opens `target` (an app, a page or a file) for the user, by asking the shell to. Explorer runs as the person signed
/// in, so what it opens is theirs, where what the host itself started would be `SYSTEM`'s. The shell's own object is
/// asked, the one behind the desktop, as Microsoft's "Execute in Explorer" sample does: starting `explorer.exe` with
/// `target` opens it too, but only the first 259 characters of it, a path's length.
pub fn open_for_user(target: &str) -> Result<(), String> {
    use windows::Win32::System::Com::{CLSCTX_LOCAL_SERVER, CoCreateInstance, IDispatch, IServiceProvider};
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Shell::{
        IShellBrowser, IShellDispatch2, IShellFolderViewDual, IShellWindows, SID_STopLevelBrowser, SVGIO_BACKGROUND,
        SWC_DESKTOP, SWFO_NEEDDISPATCH, ShellWindows,
    };
    let _com = crate::hardware::Com::new();
    let none = VARIANT::default();
    let open = || -> windows::core::Result<()> {
        // SAFETY: COM calls, each on the object the one before it gave; all are released before COM is.
        unsafe {
            let shell_windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)?;
            let mut window = 0;
            let desktop = shell_windows.FindWindowSW(&none, &none, SWC_DESKTOP, &mut window, SWFO_NEEDDISPATCH)?;
            let browser: IShellBrowser = desktop.cast::<IServiceProvider>()?.QueryService(&SID_STopLevelBrowser)?;
            let background: IDispatch = browser.QueryActiveShellView()?.GetItemObject(SVGIO_BACKGROUND)?;
            let shell: IShellDispatch2 = background.cast::<IShellFolderViewDual>()?.Application()?.cast()?;
            shell.ShellExecute(&BSTR::from(target), &none, &none, &none, &none)
        }
    };
    open().map_err(|error| error.message())
}

/// The person signed in to this process's session, which only `SYSTEM`, as the host runs, may ask for, or who this thread
/// became (`become_person`).
pub fn person() -> windows::core::Result<Owned<HANDLE>> {
    use windows::Win32::Security::{TOKEN_IMPERSONATE, TOKEN_QUERY};
    use windows::Win32::System::RemoteDesktop::{ProcessIdToSessionId, WTSQueryUserToken};
    use windows::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThread, OpenThreadToken};
    let mut token = HANDLE::default();
    // SAFETY: the token either call gives is closed as it drops.
    unsafe {
        if OpenThreadToken(GetCurrentThread(), TOKEN_QUERY | TOKEN_IMPERSONATE, true, &mut token).is_ok() {
            return Ok(Owned::new(token));
        }
        let mut session = 0u32;
        ProcessIdToSessionId(GetCurrentProcessId(), &mut session)?;
        let asked = WTSQueryUserToken(session, &mut token);
        // A test's host is run by that person.
        #[cfg(any(test, feature = "probe"))]
        let asked = asked.or_else(|_| {
            use windows::Win32::Security::TOKEN_ALL_ACCESS;
            use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
            OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut token)
        });
        asked?;
        Ok(Owned::new(token))
    }
}

/// Makes this thread the person signed in until it ends: what it reads and writes is what they may, in their name. Done
/// again, it is whoever is signed in by then.
pub fn become_person() -> windows::core::Result<()> {
    use windows::Win32::Security::{ImpersonateLoggedOnUser, RevertToSelf};
    // SAFETY: both change only this thread, which goes on as `SYSTEM` for `person` to work.
    unsafe {
        RevertToSelf()?;
        ImpersonateLoggedOnUser(*person()?)
    }
}

/// Starts this program again as the person signed in, its first argument `argument`, and gives the pipes to and from it.
/// Reading ends when that run does.
pub fn start_own(argument: &str) -> anyhow::Result<(PipeWriter, BufReader<PipeReader>)> {
    let (their_input, to) = std::io::pipe()?;
    let (from, their_output) = std::io::pipe()?;
    let program = std::env::current_exe()?;
    let command = format!("\"{}\" {argument}", program.display());
    start_as(*person()?, &program, &command, PROCESS_CREATION_FLAGS(0), Some((&their_input, &their_output)))?;
    Ok((to, BufReader::new(from)))
}

/// The registry of the person using the PC, where `HKEY_CURRENT_USER` is `SYSTEM`'s to the host.
pub fn user_registry() -> windows::core::Result<Owned<HKEY>> {
    use windows::Win32::Security::{ImpersonateLoggedOnUser, RevertToSelf};
    use windows::Win32::System::Registry::{KEY_QUERY_VALUE, KEY_SET_VALUE, RegOpenCurrentUser};
    let person = person()?;
    let mut key = HKEY::default();
    // SAFETY: the thread is the user only for the call that opens their registry; the key is closed as it drops.
    unsafe {
        ImpersonateLoggedOnUser(*person)?;
        let opened = RegOpenCurrentUser((KEY_QUERY_VALUE | KEY_SET_VALUE).0, &mut key).ok();
        RevertToSelf()?;
        opened?;
        Ok(Owned::new(key))
    }
}

/// A number Windows keeps in the registry of the person using the PC, as its settings are.
pub fn user_setting(key: PCWSTR, name: PCWSTR) -> Option<u32> {
    use windows::Win32::System::Registry::RRF_RT_REG_DWORD;
    let user = user_registry().ok()?;
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    let into = Some((&raw mut value).cast());
    // SAFETY: at most `size` bytes are written into a value that large.
    unsafe { RegGetValueW(*user, key, name, RRF_RT_REG_DWORD, None, into, Some(&mut size)) }.ok().ok()?;
    Some(value)
}

/// Starts `program` with the command line `command` as `token`'s user, on the desktop of the token's session and with
/// that user's environment, and gives its process. It reads the first of `pipes` as its standard input and writes the
/// second as its output.
pub fn start_as(
    token: HANDLE,
    program: &Path,
    command: &str,
    flags: PROCESS_CREATION_FLAGS,
    pipes: Option<(&PipeReader, &PipeWriter)>,
) -> windows::core::Result<Owned<HANDLE>> {
    use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
    use windows::Win32::System::Threading::{
        CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW, PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOW,
    };
    let mut command: Vec<u16> = command.encode_utf16().chain(Some(0)).collect();
    let mut startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        lpDesktop: PWSTR(windows::core::w!("winsta0\\default").as_ptr() as *mut u16),
        ..Default::default()
    };
    let mut process = PROCESS_INFORMATION::default();
    // SAFETY: strings, pipes and the environment outlive the calls that read them; both handles it gives are closed.
    unsafe {
        if let Some((input, output)) = pipes {
            startup.dwFlags = STARTF_USESTDHANDLES;
            startup.hStdInput = HANDLE(input.as_raw_handle());
            startup.hStdOutput = HANDLE(output.as_raw_handle());
            for pipe in [startup.hStdInput, startup.hStdOutput] {
                SetHandleInformation(pipe, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT)?;
            }
        }
        let mut environment = std::ptr::null_mut();
        CreateEnvironmentBlock(&mut environment, Some(token), false)?;
        let created = CreateProcessAsUserW(
            Some(token),
            &HSTRING::from(program.as_os_str()),
            Some(PWSTR(command.as_mut_ptr())),
            None,
            None,
            pipes.is_some(),
            CREATE_UNICODE_ENVIRONMENT | flags,
            Some(environment),
            PCWSTR::null(),
            &startup,
            &mut process,
        );
        let _ = DestroyEnvironmentBlock(environment);
        created?;
        let _ = CloseHandle(process.hThread);
        Ok(Owned::new(process.hProcess))
    }
}

/// Whether `password` is the signed-in user's login password, checked the way the sign-in screen checks it. Every
/// wrong one counts toward the account's lockout policy, which is why the core's `PairingGate` lets so few through.
///
/// The empty one is the password of an account that has none (`login_method`).
///
/// One of digits alone is taken for the user's Windows Hello PIN where Windows can be asked for that (`hello`), as it
/// can with the screen unlocked.
///
/// Slow (it asks the security subsystem, or shows a prompt), so it runs off the async threads.
pub fn is_login_password(password: &str) -> bool {
    if password.is_empty() {
        return login_method() == UnlockMethod::Nothing;
    }
    let may_be_pin = !screen_locked() && password.bytes().all(|byte| byte.is_ascii_digit());
    may_be_pin.then(|| crate::hello::verify(password)).flatten().unwrap_or_else(|| logon(password).is_ok())
}

/// How the signed-in account's password is given: typed, or not at all by an account that has none, so that a device
/// is asked for none. Windows tells only by a sign-in with the empty one, which works or is refused for being empty: it
/// keeps blank passwords to its own sign-in screen. On an account that has a password it is a wrong one and counts
/// toward the lockout, so that account is remembered and not tried again. A domain's account is never tried: it has a
/// password, and the domain counts the wrong ones.
pub fn login_method() -> UnlockMethod {
    static HAS_ONE: Mutex<Option<(String, String)>> = Mutex::new(None);
    let account = account();
    let mut has_one = HAS_ONE.lock().unwrap_or_else(PoisonError::into_inner);
    if has_one.as_ref() == Some(&account) {
        return UnlockMethod::Password;
    }
    let domain = &account.0;
    let local = std::env::var("COMPUTERNAME").is_ok_and(|name| name.eq_ignore_ascii_case(domain));
    let refused_as_empty = |error: windows::core::Error| error.code() == ERROR_ACCOUNT_RESTRICTION.to_hresult();
    if local && logon("").map_or_else(refused_as_empty, |()| true) {
        return UnlockMethod::Nothing;
    }
    *has_one = Some(account);
    UnlockMethod::Password
}

/// The password devices pair and unlock with, as the shared host asks for it: the Windows account's
/// (`is_login_password`), or a test run's, checked off the async threads as it blocks.
pub struct PasswordCheck(pub fn(&str) -> bool);

#[async_trait::async_trait]
impl LoginPassword for PasswordCheck {
    async fn is_right(&self, password: String) -> bool {
        let check = self.0;
        tokio::task::spawn_blocking(move || check(&password)).await.unwrap_or(false)
    }

    /// The lock screen says: no call checks a PIN, and Windows Hello's prompt doesn't show over it.
    async fn unlocks(&self, password: String) -> bool {
        let (done, unlocked) = tokio::sync::oneshot::channel();
        let typing = move || {
            let _ = done.send(crate::input::type_into_lock_screen(password));
        };
        if let Err(error) = std::thread::Builder::new().name("pinnace-unlock".into()).spawn(typing) {
            log::error!("No thread to unlock with: {error}");
        }
        unlocked.await.unwrap_or(false)
    }
}

/// Signs the signed-in user in with `password` as the sign-in screen would, and signs out again.
fn logon(password: &str) -> windows::core::Result<()> {
    let (domain, user) = account();
    let (user, domain) = (HSTRING::from(user), HSTRING::from(domain));
    let mut password: Vec<u16> = password.encode_utf16().chain(Some(0)).collect();
    let mut token = HANDLE::default();
    // SAFETY: every string is NUL-terminated and outlives the call; `token` is closed below when set.
    let result = unsafe {
        LogonUserW(
            &user,
            &domain,
            PCWSTR(password.as_ptr()),
            LOGON32_LOGON_INTERACTIVE,
            LOGON32_PROVIDER_DEFAULT,
            &mut token,
        )
    };
    // Don't leave the password lying in freed memory.
    password.iter_mut().for_each(|unit| *unit = 0);
    if result.is_ok() {
        // SAFETY: a token LogonUserW returned.
        unsafe {
            let _ = CloseHandle(token);
        }
    }
    result
}

/// Whether this user's session is locked: the lock screen shows, which no app may capture or type into.
pub fn screen_locked() -> bool {
    use windows::Win32::System::RemoteDesktop::{
        WTS_CURRENT_SESSION, WTS_SESSIONSTATE_LOCK, WTSFreeMemory, WTSINFOEXW, WTSQuerySessionInformationW,
        WTSSessionInfoEx,
    };
    let mut buffer = PWSTR::null();
    let mut bytes = 0u32;
    // SAFETY: the buffer the call allocates holds a WTSINFOEXW, read before it is freed.
    unsafe {
        if WTSQuerySessionInformationW(None, WTS_CURRENT_SESSION, WTSSessionInfoEx, &mut buffer, &mut bytes).is_err()
            || buffer.is_null()
        {
            return false;
        }
        let info = &*(buffer.0 as *const WTSINFOEXW);
        let locked = info.Level == 1 && info.Data.WTSInfoExLevel1.SessionFlags == WTS_SESSIONSTATE_LOCK as i32;
        WTSFreeMemory(buffer.0.cast());
        locked
    }
}

/// When this session last had keyboard or mouse input, as Windows' millisecond tick count. Input a phone sends counts
/// too.
pub fn last_input() -> u32 {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    let mut info = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    // SAFETY: `info` is a LASTINPUTINFO, its size given.
    let _ = unsafe { GetLastInputInfo(&mut info) };
    info.dwTime
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_session_is_not_locked_while_tests_run() {
        assert!(!screen_locked());
    }

    #[test]
    fn sealing_round_trips_and_refuses_tampering() {
        let sealed = seal(b"approved phones").unwrap();
        assert_ne!(sealed, b"approved phones");
        assert_eq!(unseal(&sealed).unwrap(), b"approved phones");
        let mut tampered = sealed.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 1;
        assert!(unseal(&tampered).is_err());
    }

    #[test]
    fn the_computer_has_a_name() {
        assert!(!computer_name().is_empty());
    }

    /// Ignored by default: it is a real failed sign-in, which counts toward this account's lockout.
    #[test]
    #[ignore]
    fn a_wrong_password_is_wrong() {
        assert!(!is_login_password("certainly not the password \u{1F512} 9f3c1a"));
    }
}
