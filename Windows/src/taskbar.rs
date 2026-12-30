//! The PC's taskbar on the phone's display. Hidden while the phone shows a window there: the phone has a launcher of its
//! own, and the bar would only take room from the window. Shown when the display is a desktop of its own (full screen,
//! extended), as any desktop has one. Only a secondary display's bar is touched, never the primary one, which is on the
//! phone's display in full screen; and it goes with the display, so nothing has to bring it back.

use std::ffi::c_void;
use std::sync::Mutex;

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromPoint, MonitorFromWindow,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowRect, IsWindowVisible, IsZoomed, SPI_SETWORKAREA, SW_HIDE, SW_SHOWNA,
    SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOZORDER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SetWindowPos, ShowWindow,
    SystemParametersInfoW,
};
use windows::core::BOOL;

use crate::capture::Stage;

/// Explorer puts a secondary display's bar back now and then, so it is hidden again each look; the room it took is
/// given back a few times at most, in case Explorer takes it each time.
const MAX_WORK_AREA_FIXES: u32 = 5;

static FIXES: Mutex<(Option<(i32, i32, i32, i32)>, u32)> = Mutex::new((None, 0));

/// Hides the taskbar on the display `stage` is, and gives the windows the room it took.
pub fn hide_on(stage: Stage) {
    let Some((monitor, bars)) = bars_on(stage) else { return };
    for bar in bars {
        // SAFETY: plain calls on a window that may be gone, which then do nothing.
        unsafe {
            if IsWindowVisible(bar).as_bool() {
                let _ = ShowWindow(bar, SW_HIDE);
                log::info!("Hid the taskbar on the phone's display");
            }
        }
    }
    give_back_room(monitor);
}

/// Shows the taskbar `hide_on` hid on the display `stage` is, and takes its room back from the windows.
pub fn show_on(stage: Stage) {
    let Some((monitor, bars)) = bars_on(stage) else { return };
    for bar in bars {
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let mut rect = RECT::default();
        // SAFETY: plain calls on a window that may be gone, which then do nothing; `info` is a MONITORINFO, its size
        // given.
        unsafe {
            if IsWindowVisible(bar).as_bool() {
                continue;
            }
            let _ = ShowWindow(bar, SW_SHOWNA);
            log::info!("Showed the taskbar on the phone's display");
            if !GetMonitorInfoW(monitor, &mut info).as_bool() || GetWindowRect(bar, &mut rect).is_err() {
                continue;
            }
        }
        *FIXES.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = (None, 0);
        if let Err(error) = set_work_area(monitor, info.rcWork, beside(info.rcMonitor, rect)) {
            log::info!("The phone's display keeps its taskbar's room for windows: {error}");
        }
    }
}

/// The secondary taskbars on the display `stage` is, and that display. None on the primary monitor, whose bar is another
/// kind.
fn bars_on(stage: Stage) -> Option<(HMONITOR, Vec<HWND>)> {
    // SAFETY: plain queries on windows that may be gone, which then match nothing.
    unsafe {
        let monitor = MonitorFromPoint(POINT { x: stage.left + 1, y: stage.top + 1 }, MONITOR_DEFAULTTONULL);
        if monitor.is_invalid() {
            return None;
        }
        let bars = top_windows()
            .into_iter()
            .filter(|window| {
                class_name(*window) == "Shell_SecondaryTrayWnd"
                    && MonitorFromWindow(*window, MONITOR_DEFAULTTONULL) == monitor
            })
            .collect();
        Some((monitor, bars))
    }
}

/// Makes the whole of `monitor` its work area, where windows maximize, once its bar is hidden.
fn give_back_room(monitor: HMONITOR) {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    // SAFETY: `info` is a MONITORINFO, its size given.
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return;
    }
    let (work, full) = (info.rcWork, info.rcMonitor);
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
    if let Err(error) = set_work_area(monitor, work, full) {
        log::info!("The phone's display keeps its taskbar's room: {error}");
    }
}

/// Makes `to` the work area of `monitor`, `from` until now, and refits the windows maximized there.
fn set_work_area(monitor: HMONITOR, from: RECT, mut to: RECT) -> windows::core::Result<()> {
    // SAFETY: the rectangle lives for the call. Without a broadcast, which a hung window could hold up: the windows
    // maximized there are refit below instead.
    unsafe {
        SystemParametersInfoW(
            SPI_SETWORKAREA,
            0,
            Some((&raw mut to).cast::<c_void>()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )?;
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
            let fit = refit(rect, from, to);
            let _ = SetWindowPos(
                window,
                None,
                fit.left,
                fit.top,
                fit.right - fit.left,
                fit.bottom - fit.top,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
            );
        }
    }
    Ok(())
}

/// A maximized window's `rect` when its monitor's work area goes from `from` to `to`: each edge moves as far as the
/// work area's, so its frame stays past the edges as maximizing put it.
fn refit(rect: RECT, from: RECT, to: RECT) -> RECT {
    RECT {
        left: rect.left + to.left - from.left,
        top: rect.top + to.top - from.top,
        right: rect.right + to.right - from.right,
        bottom: rect.bottom + to.bottom - from.bottom,
    }
}

/// The work area of a monitor `full` with a taskbar `bar` along one of its edges.
fn beside(full: RECT, bar: RECT) -> RECT {
    let wide = bar.right - bar.left > bar.bottom - bar.top;
    if wide && bar.top > full.top {
        return RECT { bottom: bar.top, ..full };
    }
    if wide {
        return RECT { top: bar.bottom, ..full };
    }
    if bar.left > full.left {
        return RECT { right: bar.left, ..full };
    }
    RECT { left: bar.right, ..full }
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

    const FULL: RECT = RECT { left: 2560, top: 0, right: 5056, bottom: 1320 };
    const WORK: RECT = RECT { left: 2560, top: 0, right: 5056, bottom: 1224 };

    #[test]
    fn a_maximized_window_grows_into_the_bars_room_and_back() {
        // Maximized, its frame 8 pixels past each edge of the work area.
        let rect = RECT { left: 2552, top: -8, right: 5064, bottom: 1232 };
        let grown = RECT { left: 2552, top: -8, right: 5064, bottom: 1328 };
        assert_eq!(refit(rect, WORK, FULL), grown);
        assert_eq!(refit(grown, FULL, WORK), rect);
    }

    #[test]
    fn the_work_area_is_beside_the_bar() {
        assert_eq!(beside(FULL, RECT { left: 2560, top: 1224, right: 5056, bottom: 1320 }), WORK);
        assert_eq!(
            beside(FULL, RECT { left: 2560, top: 0, right: 5056, bottom: 96 }),
            RECT { top: 96, ..FULL }
        );
        assert_eq!(
            beside(FULL, RECT { left: 4960, top: 0, right: 5056, bottom: 1320 }),
            RECT { right: 4960, ..FULL }
        );
        assert_eq!(
            beside(FULL, RECT { left: 2560, top: 0, right: 2656, bottom: 1320 }),
            RECT { left: 2656, ..FULL }
        );
    }
}
