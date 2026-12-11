//! What the host asks of Windows itself: where it keeps its files, sealing them to this user, the computer's and
//! user's names, and checking the login password.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::{CloseHandle, ERROR_ACCOUNT_RESTRICTION, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use windows::Win32::Security::{LOGON32_LOGON_INTERACTIVE, LOGON32_PROVIDER_DEFAULT, LogonUserW};
use windows::Win32::System::SystemInformation::{ComputerNamePhysicalDnsHostname, GetComputerNameExW};
use windows::Win32::System::WindowsProgramming::GetUserNameW;
use windows::core::{HSTRING, PCWSTR, PWSTR};

/// `%APPDATA%\Pinnace`, made if missing.
static DATA_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Keeps the identity and paired devices in `dir`, not the user's own, as a test run does.
pub fn use_data_dir(dir: PathBuf) {
    let _ = DATA_DIR.set(dir);
}

pub fn data_dir() -> PathBuf {
    let dir = DATA_DIR.get().cloned().unwrap_or_else(|| {
        std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(".")).join("Pinnace")
    });
    let _ = std::fs::create_dir_all(&dir);
    dir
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

/// The signed-in user's account name, which their login password goes with.
pub fn user_name() -> String {
    let mut buffer = [0u16; 257];
    let mut size = buffer.len() as u32;
    // SAFETY: `buffer` holds `size` units.
    match unsafe { GetUserNameW(Some(PWSTR(buffer.as_mut_ptr())), &mut size) } {
        Ok(()) => wide_to_string(&buffer),
        Err(_) => std::env::var("USERNAME").unwrap_or_default(),
    }
}

/// Whether the signed-in account had no password when last looked at (`note_blank_password`). Windows lets no program
/// sign such an account in, so no password could ever pass; while it has none, the pairing code alone lets a device in.
static BLANK_PASSWORD: AtomicBool = AtomicBool::new(false);

/// Looks whether the signed-in account has no password, for `is_login_password`, and says so. Called once as the host
/// starts: for an account with a password, the empty one tried is a wrong one, so it counts once toward its lockout.
pub fn note_blank_password() -> bool {
    let blank = has_blank_password();
    BLANK_PASSWORD.store(blank, Ordering::Relaxed);
    blank
}

/// Signing in with an empty password either works, or is refused because the account's password is empty: Windows
/// keeps blank passwords to its own sign-in screen. A wrong password is refused otherwise.
fn has_blank_password() -> bool {
    match logon("") {
        Ok(()) => true,
        Err(error) => error.code() == ERROR_ACCOUNT_RESTRICTION.to_hresult(),
    }
}

/// Whether `password` is the signed-in user's login password, checked the way the sign-in screen checks it. Every
/// wrong one counts toward the account's lockout policy, which is why `trust::Limiter` lets so few through.
///
/// An account without a password takes any: the pairing code was the check. It is looked at again before, so one that
/// got a password since takes only that.
///
/// Slow (it asks the security subsystem), so it runs off the async threads.
pub fn is_login_password(password: &str) -> bool {
    if logon(password).is_ok() {
        return true;
    }
    if BLANK_PASSWORD.load(Ordering::Relaxed) {
        let still = has_blank_password();
        BLANK_PASSWORD.store(still, Ordering::Relaxed);
        if still {
            log::warn!("This PC's account has no password: the device is let in on its pairing code alone");
        }
        return still;
    }
    false
}

/// Signs the signed-in user in with `password` as the sign-in screen would, and signs out again.
fn logon(password: &str) -> windows::core::Result<()> {
    let user = HSTRING::from(user_name());
    let domain = HSTRING::from(".");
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
    fn names_are_known() {
        assert!(!computer_name().is_empty());
        assert!(!user_name().is_empty());
    }

    /// Ignored by default: it is a real failed sign-in, which counts toward this account's lockout.
    #[test]
    #[ignore]
    fn a_wrong_password_is_wrong() {
        assert!(!is_login_password("certainly not the password \u{1F512} 9f3c1a"));
    }
}
