//! The PC's clipboard and the operating phone's, kept in step as text (section 5, `setPasteboard` and `pasteboard`).
//!
//! Windows says when the clipboard changes (`AddClipboardFormatListener`), so nothing polls it. What the host put there
//! itself, from the phone, isn't sent back, and neither is what an app such as a password manager marks as private.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, HWND_MESSAGE, MSG, RegisterClassW, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_CLIPBOARDUPDATE, WNDCLASSW,
};
use windows::core::{PCWSTR, w};

/// The most text either way, in UTF-8: more isn't sent, and isn't taken.
pub const MAX_TEXT: usize = 128 * 1024;

/// The clipboard's sequence number right after the host last put a phone's text there.
static OURS: AtomicU32 = AtomicU32::new(0);

/// Puts `text` on the PC's clipboard, as copying it there would. False when the clipboard stays busy, as when another
/// app holds it open, or `text` is too long. Call off the async threads.
pub fn set_text(text: &str) -> bool {
    if text.len() > MAX_TEXT {
        return false;
    }
    let units: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    let Some(_open) = Open::new() else { return false };
    // SAFETY: the clipboard is open on this thread; the memory is filled while locked and, once handed to the
    // clipboard, belongs to it, so it is freed here only when it isn't taken.
    unsafe {
        if EmptyClipboard().is_err() {
            return false;
        }
        let Ok(memory) = GlobalAlloc(GMEM_MOVEABLE, units.len() * 2) else { return false };
        let target = GlobalLock(memory) as *mut u16;
        if target.is_null() {
            let _ = GlobalFree(Some(memory));
            return false;
        }
        std::ptr::copy_nonoverlapping(units.as_ptr(), target, units.len());
        let _ = GlobalUnlock(memory);
        if SetClipboardData(u32::from(CF_UNICODETEXT.0), Some(HANDLE(memory.0))).is_err() {
            let _ = GlobalFree(Some(memory));
            return false;
        }
        OURS.store(GetClipboardSequenceNumber(), Ordering::Relaxed);
    }
    true
}

/// The clipboard's text, when it holds some of at most `MAX_TEXT`.
fn text() -> Option<String> {
    // SAFETY: a plain query.
    unsafe { IsClipboardFormatAvailable(u32::from(CF_UNICODETEXT.0)) }.ok()?;
    let _open = Open::new()?;
    if private() {
        return None;
    }
    // SAFETY: the clipboard is open on this thread, and owns the memory: it is only read, while locked, within the
    // size it has.
    unsafe {
        let data = GetClipboardData(u32::from(CF_UNICODETEXT.0)).ok()?;
        let memory = HGLOBAL(data.0);
        let source = GlobalLock(memory) as *const u16;
        if source.is_null() {
            return None;
        }
        let units = std::slice::from_raw_parts(source, GlobalSize(memory) / 2);
        let end = units.iter().position(|unit| *unit == 0).unwrap_or(units.len());
        let text = String::from_utf16_lossy(&units[..end]);
        let _ = GlobalUnlock(memory);
        (!text.is_empty() && text.len() <= MAX_TEXT).then_some(text)
    }
}

/// Whether the app that copied marked it as not for other apps to watch or keep, as password managers do: Windows'
/// own markers for clipboard monitors, clipboard history and the cloud clipboard. Call with the clipboard open.
fn private() -> bool {
    let format = |name: PCWSTR| {
        // SAFETY: registering a named format only returns its number, the same one the copying app used.
        unsafe { RegisterClipboardFormatW(name) }
    };
    let marked = |name: PCWSTR| {
        let number = format(name);
        // SAFETY: a plain query.
        number != 0 && unsafe { IsClipboardFormatAvailable(number) }.is_ok()
    };
    // Set to a zero DWORD to keep the copy out of history or the cloud.
    let refused = |name: PCWSTR| {
        let number = format(name);
        if number == 0 {
            return false;
        }
        // SAFETY: the clipboard is open on this thread and owns the memory, read while locked within its size.
        unsafe {
            let Ok(data) = GetClipboardData(number) else { return false };
            let memory = HGLOBAL(data.0);
            if GlobalSize(memory) < 4 {
                return false;
            }
            let source = GlobalLock(memory) as *const u32;
            if source.is_null() {
                return false;
            }
            let value = source.read_unaligned();
            let _ = GlobalUnlock(memory);
            value == 0
        }
    };
    marked(w!("ExcludeClipboardContentFromMonitorProcessing"))
        || marked(w!("Clipboard Viewer Ignore"))
        || refused(w!("CanIncludeInClipboardHistory"))
        || refused(w!("CanUploadToCloudClipboard"))
}

/// Hears every change to the clipboard's text on a thread of its own, for the life of the process, and hands `copied`
/// each text copied on the PC, not what `set_text` put there.
pub fn watch(copied: impl Fn(String) + Send + 'static) {
    let started = std::thread::Builder::new().name("pinnace-clipboard".into()).spawn(move || {
        // SAFETY: a message-only window of a class registered here, whose messages this thread reads until the
        // process ends.
        unsafe {
            let class = w!("PinnaceClipboard");
            let instance = GetModuleHandleW(None).unwrap_or_default();
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(procedure),
                hInstance: instance.into(),
                lpszClassName: class,
                ..Default::default()
            });
            let window = match CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                class,
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(instance.into()),
                None,
            ) {
                Ok(window) => window,
                Err(error) => return log::warn!("The clipboard isn't shared with phones: {error}"),
            };
            if let Err(error) = AddClipboardFormatListener(window) {
                return log::warn!("The clipboard isn't shared with phones: {error}");
            }
            let mut message = MSG::default();
            while GetMessageW(&mut message, None, 0, 0).as_bool() {
                if message.message == WM_CLIPBOARDUPDATE {
                    if GetClipboardSequenceNumber() == OURS.load(Ordering::Relaxed) {
                        continue;
                    }
                    if let Some(text) = text() {
                        copied(text);
                    }
                    continue;
                }
                DispatchMessageW(&message);
            }
        }
    });
    if let Err(error) = started {
        log::warn!("The clipboard isn't shared with phones: {error}");
    }
}

/// Messages the listener doesn't read off its queue itself.
unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: the system's own handling.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

/// The clipboard, open on this thread until dropped. Another app may hold it a moment, so opening tries a few times.
struct Open;

impl Open {
    fn new() -> Option<Open> {
        for _ in 0..10 {
            // SAFETY: closed when the `Open` is dropped.
            if unsafe { OpenClipboard(None) }.is_ok() {
                return Some(Open);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        None
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: opened in `new`, on this thread.
        let _ = unsafe { CloseClipboard() };
    }
}
