//! The PC's clipboard and the operating phone's, kept in step as text (section 5, `setPasteboard` and `pasteboard`), the
//! files copied here, and those a device sends to be pasted (`copyFiles`).
//!
//! Windows says when the clipboard changes (`AddClipboardFormatListener`), so nothing polls it. What the host put there
//! itself, from the phone, isn't sent back, and neither is what an app such as a password manager marks as private.

use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use pinnace_protocol::codec::fits_pasteboard;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, S_OK, WPARAM};
use windows::Win32::System::Com::{DATADIR_GET, FORMATETC, IDataObject, TYMED_HGLOBAL};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{
    CF_HDROP, CF_UNICODETEXT, CLIPBOARD_FORMAT, OleGetClipboard, ReleaseStgMedium,
};
use windows::Win32::UI::Shell::{DROPFILES, DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, HWND_MESSAGE, MSG, RegisterClassW, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_CLIPBOARDUPDATE, WNDCLASSW,
};
use windows::core::{PCWSTR, w};

/// The clipboard's sequence number as the host last read it, or right after it put something of a phone's there.
static KNOWN: AtomicU32 = AtomicU32::new(0);

/// Puts `text` on the PC's clipboard, as copying it there would. False when the clipboard stays busy, as when another
/// app holds it open. Call off the async threads.
pub fn set_text(text: &str) -> bool {
    set(CF_UNICODETEXT, &text.encode_utf16().chain(Some(0)).flat_map(u16::to_le_bytes).collect::<Vec<_>>())
}

/// Puts the files at `paths` on the PC's clipboard, as copying them there would. As for `set_text`.
pub fn set_files(paths: &[PathBuf]) -> bool {
    set(CF_HDROP, &file_list(paths))
}

fn set(format: CLIPBOARD_FORMAT, bytes: &[u8]) -> bool {
    let Some(_open) = Open::new() else { return false };
    // SAFETY: the clipboard is open on this thread; the memory belongs to it once handed over, so it is freed here only
    // when it isn't taken.
    unsafe {
        if EmptyClipboard().is_err() {
            return false;
        }
        let Ok(memory) = global(bytes) else { return false };
        if SetClipboardData(u32::from(format.0), Some(HANDLE(memory.0))).is_err() {
            let _ = GlobalFree(Some(memory));
            return false;
        }
        KNOWN.store(GetClipboardSequenceNumber(), Ordering::Relaxed);
    }
    true
}

/// Memory of the kind programs hand each other, holding `bytes`. Whoever it isn't handed to has to free it.
pub fn global(bytes: &[u8]) -> windows::core::Result<HGLOBAL> {
    // SAFETY: filled while locked, within its size.
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
        let target = GlobalLock(memory) as *mut u8;
        if target.is_null() {
            let _ = GlobalFree(Some(memory));
            return Err(windows::core::Error::from_win32());
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), target, bytes.len());
        let _ = GlobalUnlock(memory);
        Ok(memory)
    }
}

/// `paths` as `CF_HDROP` lists them, copied or dragged: a `DROPFILES`, which says where the list begins and that it is in
/// UTF-16, and each path with its NUL, then another.
pub fn file_list(paths: &[PathBuf]) -> Vec<u8> {
    let header = [size_of::<DROPFILES>() as u32, 0, 0, 0, 1];
    let list = paths.iter().flat_map(|path| path.as_os_str().encode_wide().chain(Some(0))).chain(Some(0));
    header.into_iter().flat_map(u32::to_le_bytes).chain(list.flat_map(u16::to_le_bytes)).collect()
}

/// The files `memory` lists, as `CF_HDROP` does.
fn listed(memory: HGLOBAL) -> Vec<PathBuf> {
    let list = HDROP(memory.0);
    // SAFETY: each name is read within its size.
    let path = |number| unsafe {
        let mut path = vec![0u16; DragQueryFileW(list, number, None) as usize + 1];
        let length = DragQueryFileW(list, number, Some(&mut path)) as usize;
        OsString::from_wide(&path[..length]).into()
    };
    // SAFETY: a plain query.
    (0..unsafe { DragQueryFileW(list, u32::MAX, None) }).map(path).collect()
}

/// The files the clipboard holds, as copied in the Explorer; none when it is anything else or marked private. Only for
/// a process of the person signed in, on a thread that initialized OLE.
pub fn files() -> Vec<PathBuf> {
    if Open::new().is_none_or(|_open| private()) {
        return vec![];
    }
    // SAFETY: as above.
    unsafe { OleGetClipboard() }.map(|data| files_in(&data)).unwrap_or_default()
}

/// The files `data` holds, as a program dragging or copying them gives them; none for anything else. Asks for the
/// format the object lists itself, as one it gives a copy in another shape may not take the one made up here.
pub fn files_in(data: &IDataObject) -> Vec<PathBuf> {
    // SAFETY: enumerated and read on this thread, the medium released as it is used.
    unsafe {
        let Ok(formats) = data.EnumFormatEtc(DATADIR_GET.0 as u32) else { return vec![] };
        let mut format = FORMATETC::default();
        let mut fetched = 0u32;
        while formats.Next(std::slice::from_mut(&mut format), Some(&mut fetched)) == S_OK && fetched == 1 {
            if format.cfFormat != CF_HDROP.0 || format.tymed & TYMED_HGLOBAL.0 as u32 == 0 {
                continue;
            }
            format.tymed = TYMED_HGLOBAL.0 as u32;
            let Ok(mut medium) = data.GetData(&format) else { continue };
            let files = listed(medium.u.hGlobal);
            ReleaseStgMedium(&mut medium);
            return files;
        }
        vec![]
    }
}

/// The clipboard's text, when it holds some a host sends.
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
        fits_pasteboard(&text).then_some(text)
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

/// Hears every change to the clipboard on a thread of its own, for the life of the process, and hands `copied` the text
/// copied on the PC, none for anything else copied there, such as files or a picture, which makes the device's own copy
/// the older of the two. Not what the host put there itself.
pub fn watch(copied: impl Fn(Option<String>) + Send + 'static) {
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
                    // One copy is told of more than once.
                    let number = GetClipboardSequenceNumber();
                    if KNOWN.swap(number, Ordering::Relaxed) != number {
                        copied(text());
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_listed_as_windows_reads_them() {
        let list = file_list(&[r"C:\a".into(), r"D:\文".into()]);
        assert_eq!(list[..20], [20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0]);
        let units: Vec<u16> = list[20..].chunks(2).map(|unit| u16::from_le_bytes([unit[0], unit[1]])).collect();
        assert_eq!(String::from_utf16(&units).unwrap(), "C:\\a\0D:\\文\0\0");
    }
}
