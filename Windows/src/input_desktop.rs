//! Following the desktop that takes input, as the lock screen and UAC's prompts show on a desktop of their own
//! (`Winlogon`, the secure desktop) in place of the user's (`Default`). A thread captures the screen and sends input
//! only on the desktop it is attached to, so the threads that do call `follow` first: run by the system service (see
//! `service`), the host can attach to the secure desktop, and the phone sees and works the lock screen and UAC's
//! prompts. Run as the user, it can't, and stays where it is.

use std::cell::RefCell;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_ACCESS_FLAGS, GetUserObjectInformationW, HDESK, OpenInputDesktop,
    SetThreadDesktop, UOI_NAME,
};

/// Every right on a desktop, `GENERIC_ALL`, which capturing and sending input there take.
const ALL: DESKTOP_ACCESS_FLAGS = DESKTOP_ACCESS_FLAGS(0x1000_0000);

thread_local! {
    /// The desktop this thread was last attached to, and its name.
    static ATTACHED: RefCell<Option<(HDESK, String)>> = const { RefCell::new(None) };
}

/// Attaches this thread to the desktop that takes input, if it isn't already and may. True when it moved, so a screen
/// capture begun on the other desktop starts again. A thread that has made a window or a hook can't move.
pub fn follow() -> bool {
    // SAFETY: the handle is closed below unless kept.
    let Ok(desktop) = (unsafe { OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, ALL) }) else {
        return false;
    };
    let name = name(desktop);
    let same = ATTACHED.with(|attached| attached.borrow().as_ref().is_some_and(|(_, current)| *current == name));
    // SAFETY: `desktop` was opened above; a thread's desktop must stay open while it is attached.
    unsafe {
        if same || SetThreadDesktop(desktop).is_err() {
            let _ = CloseDesktop(desktop);
            return false;
        }
    }
    log::info!("Input now on the {name} desktop");
    if let Some((previous, _)) = ATTACHED.with(|attached| attached.borrow_mut().replace((desktop, name))) {
        // SAFETY: no longer this thread's desktop.
        unsafe {
            let _ = CloseDesktop(previous);
        }
    }
    true
}

fn name(desktop: HDESK) -> String {
    let mut buffer = [0u16; 64];
    let mut needed = 0u32;
    // SAFETY: `buffer` holds as many bytes as said.
    let read = unsafe {
        GetUserObjectInformationW(
            HANDLE(desktop.0),
            UOI_NAME,
            Some(buffer.as_mut_ptr().cast()),
            size_of_val(&buffer) as u32,
            Some(&mut needed),
        )
    };
    if read.is_err() {
        return String::new();
    }
    let end = buffer.iter().position(|&unit| unit == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}
