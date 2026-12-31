//! Following the desktop that takes input, as the lock screen and UAC's prompts show on a desktop of their own
//! (`Winlogon`, the secure desktop) in place of the user's (`Default`). A thread captures the screen and sends input
//! only on the desktop it is attached to, so the threads that do call `follow` first: run by the system service (see
//! `service`), the host can attach to the secure desktop, and the phone sees and works the lock screen and UAC's
//! prompts. Run as the user, it can't, and stays where it is.

use std::cell::RefCell;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::StationsAndDesktops::{
    DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS, GetUserObjectInformationW, HDESK, OpenInputDesktop, SetThreadDesktop,
    UOI_NAME,
};
use windows::core::Owned;

/// Every right on a desktop, `GENERIC_ALL`, which capturing and sending input there take.
const ALL: DESKTOP_ACCESS_FLAGS = DESKTOP_ACCESS_FLAGS(0x1000_0000);

thread_local! {
    /// The desktop this thread was last attached to, which must stay open as long, and its name.
    static ATTACHED: RefCell<Option<(Owned<HDESK>, String)>> = const { RefCell::new(None) };
}

/// The desktop that takes input, if the host may attach to it; closed as it drops.
fn open() -> Option<Owned<HDESK>> {
    // SAFETY: nothing else closes the handle.
    unsafe { Some(Owned::new(OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, ALL).ok()?)) }
}

/// Attaches this thread to the desktop that takes input, if it isn't already and may. True when it moved, so a screen
/// capture begun on the other desktop starts again. A thread that has made a window or a hook can't move.
pub fn follow() -> bool {
    let Some(desktop) = open() else { return false };
    let name = name(*desktop);
    let same = ATTACHED.with_borrow(|attached| attached.as_ref().is_some_and(|(_, current)| *current == name));
    // SAFETY: the desktop is open, and `ATTACHED` keeps it so.
    if same || unsafe { SetThreadDesktop(*desktop) }.is_err() {
        return false;
    }
    log::info!("Input now on the {name} desktop");
    ATTACHED.set(Some((desktop, name)));
    true
}

/// Does `work` on a thread of its own attached to the desktop that takes input, for a thread that can't move there.
/// `None` also when the host may not attach to it.
pub fn there<T: Send>(work: impl FnOnce() -> Option<T> + Send) -> Option<T> {
    let desktop = open()?;
    let handle = (*desktop).0 as isize;
    std::thread::scope(|scope| {
        let there = scope.spawn(move || {
            // SAFETY: the desktop is open until this thread has ended, which has made no window or hook.
            unsafe { SetThreadDesktop(HDESK(handle as *mut _)) }.ok()?;
            work()
        });
        there.join().ok()?
    })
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
