//! Screenshots through GDI, apart from any session's duplication: the still of the PC's main monitor the phone shows in
//! its list of computers (`fetchPreview`, section 8), and a session's opening picture, which a duplication doesn't give
//! while the screen stands still.

use jpeg_encoder::{ColorType, Encoder};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleBitmap, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GetDC, GetDIBits, HALFTONE, ReleaseDC, SRCCOPY, SelectObject, SetStretchBltMode, StretchBlt,
};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

use crate::capture::Stage;

/// The widest a preview is.
const WIDTH: i32 = 1280;

/// Physical pixels on this thread while it lives, whatever the process says, as DXGI counts them.
struct PhysicalPixels(DPI_AWARENESS_CONTEXT);

impl PhysicalPixels {
    fn new() -> Self {
        // SAFETY: changes this thread's awareness only; Drop puts the old one back.
        PhysicalPixels(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })
    }
}

impl Drop for PhysicalPixels {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: as above.
            unsafe {
                SetThreadDpiAwarenessContext(self.0);
            }
        }
    }
}

/// The screen's rectangle at `left, top` of `source` size, scaled to `width × height`: BGRA rows top to bottom, `width
/// * 4` bytes apart. `None` when it can't be captured, as on the secure desktop.
fn stretch(left: i32, top: i32, source: (i32, i32), width: i32, height: i32) -> Option<Vec<u8>> {
    if source.0 <= 0 || source.1 <= 0 || width <= 0 || height <= 0 {
        return None;
    }
    // SAFETY: GDI objects made here are released below on every path; the buffer outlives GetDIBits.
    unsafe {
        let screen = GetDC(None);
        let memory = CreateCompatibleDC(Some(screen));
        let bitmap = CreateCompatibleBitmap(screen, width, height);
        let previous = SelectObject(memory, bitmap.into());
        SetStretchBltMode(memory, HALFTONE);
        let copied = StretchBlt(memory, 0, 0, width, height, Some(screen), left, top, source.0, source.1, SRCCOPY);
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                // Negative: rows top to bottom.
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bgra = vec![0u8; width as usize * height as usize * 4];
        let rows = GetDIBits(memory, bitmap, 0, height as u32, Some(bgra.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS);
        SelectObject(memory, previous);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(memory);
        ReleaseDC(None, screen);
        (copied.as_bool() && rows == height).then_some(bgra)
    }
}

/// The main monitor, at most `WIDTH` wide, as JPEG.
pub fn jpeg() -> Option<Vec<u8>> {
    let _physical = PhysicalPixels::new();
    // SAFETY: plain queries.
    let (screen_width, screen_height) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    let width = screen_width.min(WIDTH);
    let height = (i64::from(screen_height) * i64::from(width) / i64::from(screen_width.max(1))).max(1) as i32;
    let bgra = stretch(0, 0, (screen_width, screen_height), width, height)?;
    let mut jpeg = Vec::new();
    Encoder::new(&mut jpeg, 80).encode(&bgra, width as u16, height as u16, ColorType::Bgra).ok()?;
    Some(jpeg)
}

/// The stage as it is now, scaled to `width × height`: BGRA rows top to bottom, `width * 4` bytes apart.
pub fn grab(stage: Stage, width: u32, height: u32) -> Option<Vec<u8>> {
    let _physical = PhysicalPixels::new();
    stretch(stage.left, stage.top, (stage.width as i32, stage.height as i32), width as i32, height as i32)
}
