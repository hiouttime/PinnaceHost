//! The PC's taskbar on the phone's display, hidden: the phone has a launcher of its own, and the bar would only take
//! room from the windows shown there. Only a secondary display's bar is touched, never the one on the PC's own
//! monitor, and it goes with the display, so nothing has to bring it back.

use std::ffi::c_void;
use std::sync::Mutex;

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromPoint, MonitorFromWindow,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowRect, IsWindowVisible, IsZoomed, SPI_SETWORKAREA, SW_HIDE,
    SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOZORDER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SetWindowPos, ShowWindow,
    SystemParametersInfoW,
};
use windows::core::BOOL;

use crate::capture::Stage;

/// Explorer puts a secondary display's bar back now and then, so it is hidden again each look; the room it took is
/// given back a few times at most, in case Explorer takes it each time.
const MAX_WORK_AREA_FIXES: u32 = 5;

static FIXES: Mutex<(Option<(i32, i32, i32, i32)>, u32)> = Mutex::new((None, 0));

/// Hides the taskbar on the display `stage` is, and gives the windows the room it took. Does nothing on the PC's own
/// monitor, whose bar is the primary one.
pub fn hide_on(stage: Stage) {
    // SAFETY: plain queries and calls on windows that may be gone, which then do nothing.
    unsafe {
        let monitor = MonitorFromPoint(POINT { x: stage.left + 1, y: stage.top + 1 }, MONITOR_DEFAULTTONULL);
        if monitor.is_invalid() {
            return;
        }
        for bar in top_windows().into_iter().filter(|window| class_name(*window) == "Shell_SecondaryTrayWnd") {
            if MonitorFromWindow(bar, MONITOR_DEFAULTTONULL) == monitor && IsWindowVisible(bar).as_bool() {
                let _ = ShowWindow(bar, SW_HIDE);
                log::info!("Hid the taskbar on the phone's display");
            }
        }
        give_back_room(monitor);
    }
}

/// Makes the whole of `monitor` its work area, where windows maximize, once its bar is hidden.
unsafe fn give_back_room(monitor: HMONITOR) {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    // SAFETY: `info` is a MONITORINFO, its size given.
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return;
    }
    let (work, mut full) = (info.rcWork, info.rcMonitor);
    if work == full {
        return;
    }
    {
        let mut fixes = FIXES.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let key = Some((full.left, full.top, full.right, full.bottom));
        if fixes.0 != key {
            *fixes = (key, 0);
        }
        if fixes.1 >= MAX_WORK_AREA_FIXES {
            return;
        }
        fixes.1 += 1;
        if fixes.1 == MAX_WORK_AREA_FIXES {
            log::info!("Windows keeps taking room on the phone's display; leaving it");
        }
    }
    // SAFETY: the rectangle lives for the call. Without a broadcast, which a hung window could hold up: the windows
    // maximized there grow below instead.
    let set = unsafe {
        SystemParametersInfoW(
            SPI_SETWORKAREA,
            0,
            Some((&raw mut full).cast::<c_void>()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    if let Err(error) = set {
        log::info!("The phone's display keeps its taskbar's room: {error}");
        return;
    }
    for window in top_windows() {
        // SAFETY: plain queries and an asynchronous move, which a hung window can't hold up.
        unsafe {
            if !IsWindowVisible(window).as_bool()
                || !IsZoomed(window).as_bool()
                || MonitorFromWindow(window, MONITOR_DEFAULTTONULL) != monitor
            {
                continue;
            }
            let mut rect = RECT::default();
            if GetWindowRect(window, &mut rect).is_err() {
                continue;
            }
            let grown = grown(rect, work, full);
            let _ = SetWindowPos(
                window,
                None,
                grown.left,
                grown.top,
                grown.right - grown.left,
                grown.bottom - grown.top,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
            );
        }
    }
}

/// A maximized window's `rect` when its monitor's work area grows from `work` to `full`: each edge moves as far as the
/// work area's, so its frame stays past the edges as maximizing put it.
fn grown(rect: RECT, work: RECT, full: RECT) -> RECT {
    RECT {
        left: rect.left + full.left - work.left,
        top: rect.top + full.top - work.top,
        right: rect.right + full.right - work.right,
        bottom: rect.bottom + full.bottom - work.bottom,
    }
}

fn top_windows() -> Vec<HWND> {
    unsafe extern "system" fn found(window: HWND, list: LPARAM) -> BOOL {
        // SAFETY: `list` is the Vec `top_windows` passed, alive for the enumeration.
        let list = unsafe { &mut *(list.0 as *mut Vec<HWND>) };
        list.push(window);
        true.into()
    }
    let mut list: Vec<HWND> = Vec::new();
    // SAFETY: the callback only touches `list`, which outlives the call.
    unsafe {
        let _ = EnumWindows(Some(found), LPARAM(&mut list as *mut Vec<HWND> as isize));
    }
    list
}

fn class_name(window: HWND) -> String {
    let mut buffer = [0u16; 64];
    // SAFETY: the buffer's length bounds what is written.
    let length = unsafe { GetClassNameW(window, &mut buffer) };
    String::from_utf16_lossy(&buffer[..length.max(0) as usize])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_maximized_window_grows_into_the_bars_room() {
        let full = RECT { left: 2560, top: 0, right: 5056, bottom: 1320 };
        let work = RECT { left: 2560, top: 0, right: 5056, bottom: 1224 };
        // Maximized, its frame 8 pixels past each edge of the work area.
        let rect = RECT { left: 2552, top: -8, right: 5064, bottom: 1232 };
        assert_eq!(grown(rect, work, full), RECT { left: 2552, top: -8, right: 5064, bottom: 1328 });
    }
}
