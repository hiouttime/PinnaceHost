//! The cover over the PC's own monitors while a phone's display is the stage (`Hub::cover`), as the Mac host has: black,
//! saying the PC is in use from another device, or, while the stage is held for a phone whose connection dropped, that a
//! key brings the PC back. Above other windows and never active, the pointer hidden over it. Plain Win32 on a thread of
//! its own, so it is there without the panel too.

use std::sync::Weak;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BLACK_BRUSH, BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, DEFAULT_CHARSET, DEFAULT_PITCH,
    DT_CALCRECT, DT_CENTER, DT_WORDBREAK, DeleteObject, DrawTextW, EndPaint, EnumDisplayMonitors, FW_NORMAL,
    FW_SEMIBOLD, GetMonitorInfoW, GetStockObject, HBRUSH, HDC, HMONITOR, InvalidateRect, MONITORINFO, MONITORINFOEXW,
    OUT_DEFAULT_PRECIS, PAINTSTRUCT, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect,
    GetMessageW, HWND_TOPMOST, MSG, RegisterClassW, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetCursor, SetTimer, SetWindowPos,
    WM_PAINT, WM_SETCURSOR, WM_TIMER, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{BOOL, w};

use crate::hub::Hub;
use crate::i18n::{T, t};

/// Whether the covers say the phone is waited for.
static WAITING: AtomicBool = AtomicBool::new(false);

/// Covers the PC's own monitors whenever `hub` says to, looking four times a second while it is there.
pub fn start(hub: Weak<Hub>) {
    let started = std::thread::Builder::new().name("pinnace-cover".into()).spawn(move || {
        // SAFETY: windows of a class registered here, made, moved and destroyed only on this thread, which reads their
        // messages until the hub is gone.
        unsafe {
            let class = w!("PinnaceCover");
            let instance = GetModuleHandleW(None).unwrap_or_default();
            RegisterClassW(&WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(procedure),
                hInstance: instance.into(),
                hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
                lpszClassName: class,
                ..Default::default()
            });
            SetTimer(None, 0, 250, None);
            let mut covers: Vec<(String, HWND)> = Vec::new();
            let mut message = MSG::default();
            while GetMessageW(&mut message, None, 0, 0).as_bool() {
                if !message.hwnd.is_invalid() || message.message != WM_TIMER {
                    DispatchMessageW(&message);
                    continue;
                }
                let Some(wanted) = hub.upgrade().map(|hub| hub.cover()) else { return };
                let monitors = if wanted.is_some() { own_monitors() } else { Vec::new() };
                let redraw = wanted.is_some_and(|waiting| WAITING.swap(waiting, Ordering::Relaxed) != waiting);
                let (kept, gone): (Vec<_>, Vec<_>) = covers
                    .into_iter()
                    .partition(|(name, _)| monitors.iter().any(|(monitor, _)| monitor == name));
                for (_, window) in gone {
                    let _ = DestroyWindow(window);
                }
                covers = monitors
                    .into_iter()
                    .filter_map(|(name, rect)| {
                        let window = match kept.iter().find(|(cover, _)| *cover == name) {
                            Some((_, window)) => *window,
                            None => CreateWindowExW(
                                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                                class,
                                w!("Pinnace"),
                                WS_POPUP,
                                0,
                                0,
                                0,
                                0,
                                None,
                                None,
                                Some(instance.into()),
                                None,
                            )
                            .inspect_err(|error| log::warn!("A monitor of the PC's stays uncovered: {error}"))
                            .ok()?,
                        };
                        // Each look, as a window kept on top too may have come over it.
                        let _ = SetWindowPos(
                            window,
                            Some(HWND_TOPMOST),
                            rect.left,
                            rect.top,
                            rect.right - rect.left,
                            rect.bottom - rect.top,
                            SWP_NOACTIVATE | SWP_SHOWWINDOW,
                        );
                        if redraw {
                            let _ = InvalidateRect(Some(window), None, true);
                        }
                        Some((name, window))
                    })
                    .collect();
            }
        }
    });
    if let Err(error) = started {
        log::warn!("The PC's monitors aren't covered while phones show it: {error}");
    }
}

/// The PC's own monitors by GDI name, with where each is on the desktop: all but the displays this host made.
fn own_monitors() -> Vec<(String, RECT)> {
    unsafe extern "system" fn found(monitor: HMONITOR, _: HDC, _: *mut RECT, list: LPARAM) -> BOOL {
        let mut info = MONITORINFOEXW {
            monitorInfo: MONITORINFO { cbSize: size_of::<MONITORINFOEXW>() as u32, ..Default::default() },
            ..Default::default()
        };
        // SAFETY: `list` is the Vec `own_monitors` passed, alive for the enumeration; `info` is a MONITORINFOEXW, its
        // size given.
        unsafe {
            let list = &mut *(list.0 as *mut Vec<(String, RECT)>);
            if GetMonitorInfoW(monitor, &mut info.monitorInfo).as_bool() {
                let end = info.szDevice.iter().position(|unit| *unit == 0).unwrap_or(info.szDevice.len());
                list.push((String::from_utf16_lossy(&info.szDevice[..end]), info.monitorInfo.rcMonitor));
            }
        }
        true.into()
    }
    let mut list: Vec<(String, RECT)> = Vec::new();
    // SAFETY: the callback only touches `list`, which outlives the call.
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(found), LPARAM(&mut list as *mut Vec<(String, RECT)> as isize));
    }
    list.retain(|(name, _)| !crate::vdisplay::is_ours(name));
    list
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match message {
        WM_SETCURSOR => {
            // SAFETY: a plain call.
            unsafe { SetCursor(None) };
            LRESULT(1)
        }
        WM_PAINT => {
            paint(window);
            LRESULT(0)
        }
        // SAFETY: the system's own handling.
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

/// Draws an icon, a title and a detail one above the other in the middle of `window`, as the Mac host's cover does.
fn paint(window: HWND) {
    let waiting = WAITING.load(Ordering::Relaxed);
    // Text, font, size in points, weight and gray: white, softer for the icon and dimmer for the detail.
    let lines = [
        (if waiting { "\u{E701}" } else { "\u{E8EA}" }, w!("Segoe Fluent Icons"), 64, FW_NORMAL, 0xD9),
        (
            t(if waiting { T::PrivacyCoverWaitingTitle } else { T::PrivacyCoverTitle }),
            w!("Segoe UI"),
            28,
            FW_SEMIBOLD,
            0xFF,
        ),
        (
            t(if waiting { T::PrivacyCoverWaitingDetail } else { T::PrivacyCoverDetail }),
            w!("Segoe UI"),
            15,
            FW_NORMAL,
            0x99,
        ),
    ];
    let mut painting = PAINTSTRUCT::default();
    let mut client = RECT::default();
    // SAFETY: drawing on the window's own DC between BeginPaint and EndPaint; each font is made here and deleted once
    // it is no longer selected.
    unsafe {
        let dc = BeginPaint(window, &mut painting);
        let dpi = GetDpiForWindow(window) as i32;
        let pixels = |points: i32| points * dpi / 96;
        let _ = GetClientRect(window, &mut client);
        let width = (client.right - pixels(80)).min(pixels(560));
        let left = (client.right - width) / 2;
        let gap = pixels(18);
        SetBkMode(dc, TRANSPARENT);
        let measured: Vec<_> = lines
            .into_iter()
            .map(|(text, face, size, weight, gray)| {
                let font = CreateFontW(
                    -pixels(size),
                    0,
                    0,
                    0,
                    weight.0 as i32,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    CLEARTYPE_QUALITY,
                    u32::from(DEFAULT_PITCH.0),
                    face,
                );
                let mut units: Vec<u16> = text.encode_utf16().collect();
                let mut rect = RECT { left, top: 0, right: left + width, bottom: 0 };
                let previous = SelectObject(dc, font.into());
                DrawTextW(dc, &mut units, &mut rect, DT_CALCRECT | DT_WORDBREAK | DT_CENTER);
                SelectObject(dc, previous);
                (font, units, rect.bottom - rect.top, COLORREF(gray * 0x010101))
            })
            .collect();
        let height = measured.iter().map(|line| line.2).sum::<i32>() + gap * (measured.len() as i32 - 1);
        let mut top = (client.bottom - height) / 2;
        for (font, mut units, height, color) in measured {
            let previous = SelectObject(dc, font.into());
            SetTextColor(dc, color);
            let mut rect = RECT { left, top, right: left + width, bottom: top + height };
            DrawTextW(dc, &mut units, &mut rect, DT_WORDBREAK | DT_CENTER);
            SelectObject(dc, previous);
            let _ = DeleteObject(font.into());
            top += height + gap;
        }
        let _ = EndPaint(window, &painting);
    }
}
