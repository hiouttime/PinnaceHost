//! Windows' sounds for a device plugged in and out, kept off while the phone's display or microphone comes or goes:
//! Windows takes them for hardware being plugged in or out, each time the phone connects, turns or leaves.
//!
//! Windows looks each sound up in the user's sound scheme as it plays it, so they are emptied there for a few seconds,
//! and every other sound plays on. What they were is kept beside them, as the host may be ended meanwhile: they are
//! put back once it runs again.

use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::Security::{ImpersonateLoggedOnUser, RevertToSelf};
use windows::Win32::System::Registry::{
    HKEY, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ, REG_VALUE_TYPE, RegDeleteValueW, RegOpenCurrentUser, RegOpenKeyExW,
    RegQueryValueExW, RegSetValueExW,
};
use windows::core::{Owned, PCWSTR, w};

use crate::system;

const SOUNDS: [PCWSTR; 2] = [
    w!(r"AppEvents\Schemes\Apps\.Default\DeviceConnect\.Current"),
    w!(r"AppEvents\Schemes\Apps\.Default\DeviceDisconnect\.Current"),
];
/// A sound's file is its key's default value.
const SOUND: PCWSTR = PCWSTR::null();
/// The value that keeps a sound's file while the sound is off.
const KEPT: PCWSTR = w!("PinnaceHost");

/// How long the sounds stay off after a device came or went: Windows plays them a third of a second on, later on a
/// busy PC.
pub const LASTS: Duration = Duration::from_secs(3);

/// When the sounds are to be put back; `None` once they are.
static OFF_UNTIL: Mutex<Option<Instant>> = Mutex::new(None);

fn off_until() -> MutexGuard<'static, Option<Instant>> {
    OFF_UNTIL.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Keeps the sounds off for the next few seconds: called just before a device comes or goes.
pub fn hush() {
    let mut off_until = off_until();
    match user_registry() {
        Ok(user) => each_sound(*user, turn_off),
        Err(error) => log::debug!("No one's plug sounds to turn off: {error}"),
    }
    if off_until.replace(Instant::now() + LASTS).is_none() {
        std::thread::spawn(put_back_when_due);
    }
}

/// Puts back sounds that a host ended meanwhile left off: called as the host starts.
pub fn put_back_left_off() {
    if off_until().replace(Instant::now()).is_none() {
        std::thread::spawn(put_back_when_due);
    }
}

fn put_back_when_due() {
    loop {
        let mut off_until = off_until();
        let Some(until) = *off_until else { return };
        let mut left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            if let Ok(user) = user_registry() {
                each_sound(*user, put_back);
                *off_until = None;
                return;
            }
            // No one is signed in, as when the host starts with Windows: once someone is.
            left = LASTS;
        }
        drop(off_until);
        std::thread::sleep(left);
    }
}

/// The registry of the person using the PC, which isn't `HKEY_CURRENT_USER` to the service's host.
fn user_registry() -> windows::core::Result<Owned<HKEY>> {
    let user = if system::is_agent() { Some(system::console_user()?) } else { None };
    let mut key = HKEY::default();
    // SAFETY: the thread is the user only for the call that opens their registry; the key is closed as it drops.
    unsafe {
        if let Some(user) = &user {
            ImpersonateLoggedOnUser(**user)?;
        }
        let opened = RegOpenCurrentUser((KEY_QUERY_VALUE | KEY_SET_VALUE).0, &mut key).ok();
        if user.is_some() {
            RevertToSelf()?;
        }
        opened?;
        Ok(Owned::new(key))
    }
}

fn each_sound(user: HKEY, change: fn(HKEY) -> windows::core::Result<()>) {
    for sound in SOUNDS {
        let mut key = HKEY::default();
        // SAFETY: the key is closed as it drops.
        let opened = unsafe {
            RegOpenKeyExW(user, sound, None, KEY_QUERY_VALUE | KEY_SET_VALUE, &mut key).ok().map(|()| Owned::new(key))
        };
        match opened.and_then(|key| change(*key)) {
            // The user has no such sound, or none was left off.
            Err(error) if error.code() == ERROR_FILE_NOT_FOUND.to_hresult() => {}
            Err(error) => log::warn!("A plug sound stays as it is: {error}"),
            Ok(()) => {}
        }
    }
}

fn turn_off(sound: HKEY) -> windows::core::Result<()> {
    let (kind, file) = value(sound, SOUND)?;
    // Off already: by the user, or since the last display came or went.
    if file.iter().all(|&byte| byte == 0) {
        return Ok(());
    }
    // SAFETY: the values live for the calls.
    unsafe {
        RegSetValueExW(sound, KEPT, None, kind, Some(&file)).ok()?;
        RegSetValueExW(sound, SOUND, None, REG_SZ, Some(&[0, 0])).ok()
    }
}

fn put_back(sound: HKEY) -> windows::core::Result<()> {
    let (kind, file) = value(sound, KEPT)?;
    // SAFETY: the value lives for the call.
    unsafe {
        RegSetValueExW(sound, SOUND, None, kind, Some(&file)).ok()?;
        RegDeleteValueW(sound, KEPT).ok()
    }
}

/// A value as it is, paths in it not expanded.
fn value(key: HKEY, name: PCWSTR) -> windows::core::Result<(REG_VALUE_TYPE, Vec<u8>)> {
    let mut kind = REG_VALUE_TYPE::default();
    let mut bytes = vec![0u8; 2048];
    let mut size = bytes.len() as u32;
    // SAFETY: at most `size` bytes are written into a buffer that large.
    unsafe { RegQueryValueExW(key, name, None, Some(&mut kind), Some(bytes.as_mut_ptr()), Some(&mut size)).ok()? };
    bytes.truncate(size as usize);
    Ok((kind, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_EXPAND_SZ, REG_OPTION_VOLATILE, RegCreateKeyExW, RegDeleteKeyW,
    };

    #[test]
    fn a_sound_is_turned_off_and_put_back_as_it_was() {
        let path = w!(r"Software\PinnaceHostPlugSoundTest");
        let mut key = HKEY::default();
        let access = KEY_QUERY_VALUE | KEY_SET_VALUE;
        // SAFETY: a key of this test's own, closed as it drops.
        let key = unsafe {
            RegCreateKeyExW(HKEY_CURRENT_USER, path, None, None, REG_OPTION_VOLATILE, access, None, &mut key, None)
                .ok()
                .expect("a key");
            Owned::new(key)
        };
        let file: Vec<u8> = r"%SystemRoot%\media\In.wav".encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
        // SAFETY: the value lives for the call.
        unsafe { RegSetValueExW(*key, SOUND, None, REG_EXPAND_SZ, Some(&file)).ok().expect("a sound") };
        // A second display comes or goes while the sounds are off.
        turn_off(*key).expect("off");
        turn_off(*key).expect("still off");
        assert_eq!(value(*key, SOUND).expect("a value"), (REG_SZ, vec![0, 0]));
        put_back(*key).expect("back");
        assert_eq!(value(*key, SOUND).expect("a value"), (REG_EXPAND_SZ, file));
        let nothing_kept = put_back(*key).expect_err("nothing is kept");
        assert_eq!(nothing_kept.code(), ERROR_FILE_NOT_FOUND.to_hresult());
        // SAFETY: a plain call on this test's own key.
        let _ = unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, path) };
    }
}
