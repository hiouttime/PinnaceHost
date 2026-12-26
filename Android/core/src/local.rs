//! What someone at the device does while its screen is covered. Its touchscreen and buttons are taken from the system
//! meanwhile: a touch would land in the app the phone uses, and a press turn the sound up or put the device to sleep.
//! They tell that someone is there instead, and holding a button is how they take the device back.

use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::Duration;

use nix::libc;
use tokio::io::unix::AsyncFd;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;

/// How many seconds a button is held to take the device back, as the cover's words say (`cover_covered_detail`).
const HOLD: u8 = 3;

// Linux's input events: their types, and the codes that matter here.
const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;
const EV_SW: u16 = 0x05;
const KEY_VOLUMEDOWN: u16 = 114;
const KEY_VOLUMEUP: u16 = 115;
const KEY_POWER: u16 = 116;
const ABS_MT_POSITION_X: u16 = 0x35;
const ABS_MT_TRACKING_ID: u16 = 0x39;
const SW_HEADPHONE_INSERT: u16 = 0x02;
const SW_MICROPHONE_INSERT: u16 = 0x04;
/// An event's size: a time of 16 bytes, its type, code and value.
const EVENT: usize = 24;

// The requests that read bits: the keys down now, and the codes a device has, by event type.
const DOWN: u16 = 0x18;
const CODES: u16 = 0x20;
const EVIOCGRAB: u32 = 0x4004_4590;

/// What someone at the device does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Local {
    /// They touched its screen, or let a button go.
    Here,
    /// They hold a button, and take the device back in this many seconds.
    Holding(u8),
    /// They held it long enough.
    Held,
}

#[derive(Clone, Copy)]
enum Press {
    Touch,
    Down,
    Up,
}

/// The volume and power buttons down, and what is left of their hold.
#[derive(Default)]
struct Hold {
    down: usize,
    left: u8,
}

impl Hold {
    fn on(&mut self, press: Press) -> Option<Local> {
        match press {
            Press::Touch => (self.down == 0).then_some(Local::Here),
            Press::Down => {
                self.down += 1;
                if self.down > 1 {
                    return None;
                }
                self.left = HOLD;
                Some(Local::Holding(HOLD))
            }
            Press::Up => {
                self.down = self.down.saturating_sub(1);
                (self.down == 0).then_some(Local::Here)
            }
        }
    }

    /// Another second with a button down.
    fn second(&mut self) -> Local {
        self.left = self.left.saturating_sub(1);
        match self.left {
            0 => Local::Held,
            left => Local::Holding(left),
        }
    }
}

/// Tells what someone at the device does while it is `covered`.
pub async fn follow(mut covered: watch::Receiver<bool>, tell: impl Fn(Local) + Send + 'static) {
    while covered.wait_for(|covered| *covered).await.is_ok() {
        let (presses, mut pressed) = mpsc::unbounded_channel();
        // Dropped once the screen is in view again, which gives the devices back to the system.
        let _taken = take(&presses);
        let mut hold = Hold::default();
        let mut seconds = tokio::time::interval(Duration::from_secs(1));
        loop {
            let local = tokio::select! {
                _ = covered.wait_for(|covered| !*covered) => break,
                Some(press) = pressed.recv() => hold.on(press),
                _ = seconds.tick(), if hold.down > 0 => Some(hold.second()),
            };
            if local == Some(Local::Holding(HOLD)) {
                seconds.reset();
            }
            if let Some(local) = local {
                tell(local);
            }
        }
    }
}

/// Takes the touchscreens, buttons and keyboards from the system for as long as the set lives.
fn take(presses: &mpsc::UnboundedSender<Press>) -> JoinSet<()> {
    let mut taken = JoinSet::new();
    let entries = std::fs::read_dir("/dev/input").into_iter().flatten().flatten();
    for path in entries.filter(|entry| entry.file_name().to_string_lossy().starts_with("event")).map(|entry| entry.path()) {
        match open(&path) {
            Ok(Some(device)) => {
                taken.spawn(listen(device, presses.clone()));
            }
            Ok(None) => {}
            Err(error) => log::warn!("Can't follow {}: {error}", path.display()),
        }
    }
    taken
}

/// Opens an input device that someone touches or presses: `None` for any other. A headphone jack's is left to the
/// system too: its plug comes as a switch of the same device as its buttons.
fn open(path: &Path) -> io::Result<Option<File>> {
    let file = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(path)?;
    let switches = bits(&file, CODES + EV_SW)?;
    let headphones = has(&switches, SW_HEADPHONE_INSERT) || has(&switches, SW_MICROPHONE_INSERT);
    let buttons = bits(&file, CODES + EV_KEY)?.iter().any(|byte| *byte != 0);
    let touch = has(&bits(&file, CODES + EV_ABS)?, ABS_MT_POSITION_X);
    Ok(((buttons || touch) && !headphones).then_some(file))
}

async fn listen(file: File, presses: mpsc::UnboundedSender<Press>) {
    // Taken with a finger or button down, the system would never see it come up.
    while bits(&file, DOWN).is_ok_and(|down| down.iter().any(|byte| *byte != 0)) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // SAFETY: the request takes a number, not a pointer. Closing the file gives the device back, also when the host dies.
    if unsafe { libc::ioctl(file.as_raw_fd(), EVIOCGRAB as _, 1 as libc::c_long) } == -1 {
        log::warn!("Can't take an input device from the system: {}", io::Error::last_os_error());
    }
    // SAFETY: a file keeps the one descriptor it has open for as long as it lives.
    let Ok(device) = (unsafe { AsyncFd::register(file) }) else { return };
    let mut events = [0u8; EVENT * 64];
    while let Ok(mut ready) = device.readable().await {
        let read = match ready.try_io(|device| device.get_ref().read(&mut events)) {
            Ok(Ok(read)) => read,
            // Unplugged.
            Ok(Err(_)) => return,
            Err(_) => continue,
        };
        for event in events[..read].chunks_exact(EVENT) {
            let number = |at: usize| u16::from_ne_bytes([event[at], event[at + 1]]);
            let value = i32::from_ne_bytes([event[20], event[21], event[22], event[23]]);
            let press = match (number(16), number(18), value) {
                (EV_KEY, KEY_VOLUMEDOWN | KEY_VOLUMEUP | KEY_POWER, 1) => Press::Down,
                (EV_KEY, KEY_VOLUMEDOWN | KEY_VOLUMEUP | KEY_POWER, 0) => Press::Up,
                (EV_KEY, _, 1) | (EV_ABS, ABS_MT_TRACKING_ID, 0..) => Press::Touch,
                _ => continue,
            };
            presses.send(press).ok();
        }
    }
}

/// What the `EVIOCG…` request `number` reads: a bit for each code.
fn bits(file: &File, number: u16) -> io::Result<[u8; 96]> {
    let mut bits = [0u8; 96];
    let request = 2u32 << 30 | (bits.len() as u32) << 16 | u32::from(b'E') << 8 | u32::from(number);
    // SAFETY: the kernel writes at most the 96 bytes the request names.
    match unsafe { libc::ioctl(file.as_raw_fd(), request as _, bits.as_mut_ptr()) } {
        -1 => Err(io::Error::last_os_error()),
        _ => Ok(bits),
    }
}

fn has(bits: &[u8; 96], code: u16) -> bool {
    bits[usize::from(code / 8)] & (1 << (code % 8)) != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_button_held_counts_down_and_takes_the_device_back() {
        let mut hold = Hold::default();
        assert_eq!(hold.on(Press::Down), Some(Local::Holding(3)));
        assert_eq!(hold.second(), Local::Holding(2));
        assert_eq!(hold.on(Press::Touch), None);
        assert_eq!(hold.second(), Local::Holding(1));
        assert_eq!(hold.second(), Local::Held);
    }

    #[test]
    fn letting_the_last_button_go_starts_the_hold_over() {
        let mut hold = Hold::default();
        assert_eq!(hold.on(Press::Down), Some(Local::Holding(3)));
        assert_eq!(hold.on(Press::Down), None);
        assert_eq!(hold.second(), Local::Holding(2));
        assert_eq!(hold.on(Press::Up), None);
        assert_eq!(hold.on(Press::Up), Some(Local::Here));
        assert_eq!(hold.on(Press::Down), Some(Local::Holding(3)));
    }

    #[test]
    fn a_touch_alone_says_someone_is_there() {
        assert_eq!(Hold::default().on(Press::Touch), Some(Local::Here));
    }
}
