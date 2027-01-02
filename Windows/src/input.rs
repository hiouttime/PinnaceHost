//! The phone's touches and keys, as the PC's own mouse and keyboard, through `SendInput`. One thread takes them in the
//! order they came, so a press never overtakes the move before it.
//!
//! Like the Mac host's `StagePointer`, it runs a flick's glide here rather than on the phone, so the network's jitter
//! doesn't make it stutter.
//!
//! Windows doesn't let an app's input reach a window that runs as administrator unless the app does too.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use pinnace_host_common::Files;
use pinnace_protocol::codec::{DragRequest, HOLDS_FILES, InputEvent, MagnifyPhase, ScrollPhase};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC_EX, MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE,
    MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT,
    MapVirtualKeyW, SendInput, VIRTUAL_KEY, VK_BACK, VK_CAPITAL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_HOME,
    VK_INSERT, VK_LCONTROL, VK_LEFT, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_NEXT, VK_PRIOR, VK_RCONTROL, VK_RETURN, VK_RIGHT,
    VK_RMENU, VK_RSHIFT, VK_RWIN, VK_TAB, VK_UP, VkKeyScanW,
};
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};
use windows::core::w;

use crate::capture::Stage;
use crate::clipboard;
use crate::drag::{self, Carried};
use crate::system::{screen_locked, user_setting};

/// Wheel units per point scrolled: a notch is 120, and scrolls about 60 points.
const WHEEL_PER_POINT: f64 = 2.0;
/// Ctrl+wheel units per unit of pinch: zooming in by a tenth takes about a notch.
const WHEEL_PER_MAGNIFICATION: f64 = 1200.0;
/// How long the lock screen may take to unlock once it has the password.
const UNLOCK_TIMEOUT: Duration = Duration::from_secs(5);

enum Command {
    Event(InputEvent),
    Text(String),
    /// Files the device sent to be pasted go on the clipboard.
    CopyFiles(Vec<u32>),
    Drag(DragRequest),
}

pub struct Injector {
    commands: mpsc::Sender<Command>,
}

impl Injector {
    /// `files` are the session's, which a drag is of.
    pub fn start(stage: Stage, files: Arc<Files>) -> Self {
        let (commands, received) = mpsc::channel();
        std::thread::Builder::new()
            .name("pinnace-input".into())
            .spawn(move || Pointer::new(stage, files).run(received))
            .expect("a thread for input");
        Injector { commands }
    }

    pub fn event(&self, event: InputEvent) {
        let _ = self.commands.send(Command::Event(event));
    }

    pub fn text(&self, text: String) {
        let _ = self.commands.send(Command::Text(text));
    }

    pub fn copy_files(&self, transfers: Vec<u32>) {
        let _ = self.commands.send(Command::CopyFiles(transfers));
    }

    pub fn drag(&self, request: DragRequest) {
        let _ = self.commands.send(Command::Drag(request));
    }

    /// Ends the thread, which lets go of every button and key still held first.
    pub fn stop(self) {}
}

/// How far a scroll has gone since it began, in points; `None` between scrolls.
#[derive(Default)]
struct Travel(Option<(f64, f64)>);

impl Travel {
    /// What a scroll that is now `distance` from where it began adds to what it had gone before. `Changed` and `Ended`
    /// carry the whole distance, so a `Changed` lost as a datagram is made up by the next, and one that arrives after
    /// its scroll's `Ended` goes nowhere.
    fn step(&mut self, distance: (f64, f64), phase: ScrollPhase) -> Option<(f64, f64)> {
        let gone = if phase == ScrollPhase::Began { (0.0, 0.0) } else { self.0? };
        self.0 = (phase != ScrollPhase::Ended).then_some(distance);
        Some((distance.0 - gone.0, distance.1 - gone.1))
    }
}

struct Glide {
    /// Points per second.
    velocity: (f64, f64),
    last: Instant,
}

struct Pointer {
    stage: Stage,
    buttons: u8,
    /// What scrolling has moved that didn't make a whole wheel unit yet.
    residual: (f64, f64),
    /// Whether Windows turns the wheel round, looked up as a scroll or pinch begins.
    wheel_reversed: bool,
    travel: Travel,
    glide: Option<Glide>,
    pinching: bool,
    keys: Keys,
    files: Arc<Files>,
    /// The files the device carries over the stage, with the left button held down for them.
    carried: Option<Carried>,
    /// Whether the device was told of what its press drags, if that is files.
    told: bool,
}

impl Pointer {
    fn new(stage: Stage, files: Arc<Files>) -> Self {
        Pointer {
            stage,
            buttons: 0,
            residual: (0.0, 0.0),
            wheel_reversed: false,
            travel: Travel::default(),
            glide: None,
            pinching: false,
            keys: Keys::default(),
            files,
            carried: None,
            told: false,
        }
    }

    fn run(mut self, commands: mpsc::Receiver<Command>) {
        loop {
            let command = match self.glide {
                Some(_) => commands.recv_timeout(Duration::from_millis(8)),
                None => commands.recv().map_err(RecvTimeoutError::from),
            };
            match command {
                Ok(Command::Event(event)) => self.event(event),
                Ok(Command::Text(text)) => self.keys.type_text(&text),
                Ok(Command::CopyFiles(transfers)) => {
                    if !self.files.pasted(&transfers).is_some_and(|paths| clipboard::set_files(&paths)) {
                        log::warn!("The device's files aren't on the clipboard");
                    }
                }
                Ok(Command::Drag(request)) => self.drag(request),
                Err(RecvTimeoutError::Timeout) => self.glide_on(),
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        self.release();
    }

    /// The point at fractions `x`, `y` of the stage, kept inside it, as `SendInput`'s 0–65535 over the virtual desktop.
    fn absolute(&self, x: f64, y: f64) -> (i32, i32) {
        let stage = self.stage;
        let px = f64::from(stage.left) + x.clamp(0.0, 1.0) * f64::from(stage.width - 1);
        let py = f64::from(stage.top) + y.clamp(0.0, 1.0) * f64::from(stage.height - 1);
        // SAFETY: plain metrics queries.
        let (left, top, width, height) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN).max(2),
                GetSystemMetrics(SM_CYVIRTUALSCREEN).max(2),
            )
        };
        (
            ((px - f64::from(left)) * 65535.0 / f64::from(width - 1)).round() as i32,
            ((py - f64::from(top)) * 65535.0 / f64::from(height - 1)).round() as i32,
        )
    }

    fn move_to(&self, x: f64, y: f64) -> INPUT {
        let (dx, dy) = self.absolute(x, y);
        mouse(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK, dx, dy, 0)
    }

    fn event(&mut self, event: InputEvent) {
        match event {
            // Nothing but the files moves while the device carries them, and they move nothing once it let go.
            InputEvent::Pointer { x, y, buttons } if self.carried.is_some() || buttons & HOLDS_FILES != 0 => {
                if self.carried.is_some() && buttons & HOLDS_FILES != 0 {
                    send(&[self.move_to(x, y)]);
                }
            }
            InputEvent::Pointer { x, y, buttons } => {
                let mut inputs = vec![self.move_to(x, y)];
                for (bit, down, up) in [
                    (1, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
                    (2, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
                    (4, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
                ] {
                    match (self.buttons & bit != 0, buttons & bit != 0) {
                        (false, true) => inputs.push(mouse(down, 0, 0, 0)),
                        (true, false) => inputs.push(mouse(up, 0, 0, 0)),
                        _ => {}
                    }
                }
                self.buttons = buttons;
                send(&inputs);
                self.look();
                if log::log_enabled!(log::Level::Debug) {
                    let mut cursor = POINT::default();
                    // SAFETY: an out-parameter that lives for the call.
                    let _ = unsafe { GetCursorPos(&mut cursor) };
                    log::debug!("Pointer ({x:.4}, {y:.4}) buttons {buttons} put the cursor at ({}, {})", cursor.x, cursor.y);
                }
            }
            InputEvent::Scroll { x, y, dx, dy, phase } => {
                let points = self.stage.points();
                let delta = (dx * points.width.0 as f64, dy * points.height.0 as f64);
                match phase {
                    ScrollPhase::MomentumBegan => {
                        self.glide = Some(Glide { velocity: delta, last: Instant::now() });
                        send(&[self.move_to(x, y)]);
                    }
                    ScrollPhase::MomentumEnded => self.glide = None,
                    ScrollPhase::Momentum => self.scroll(delta),
                    ScrollPhase::Began | ScrollPhase::Changed | ScrollPhase::Ended => {
                        let Some(step) = self.travel.step(delta, phase) else { return };
                        if phase == ScrollPhase::Began {
                            self.glide = None;
                            self.wheel_reversed = wheel_reversed();
                        }
                        send(&[self.move_to(x, y)]);
                        self.scroll(step);
                    }
                }
            }
            InputEvent::Magnify { x, y, amount, phase } => {
                if !self.pinching {
                    self.pinching = true;
                    self.wheel_reversed = wheel_reversed();
                    send(&[self.move_to(x, y), key(VK_LCONTROL, true)]);
                }
                self.wheel(amount * WHEEL_PER_MAGNIFICATION, 0.0);
                if phase == MagnifyPhase::Ended {
                    self.pinching = false;
                    send(&[key(VK_LCONTROL, false)]);
                }
            }
            InputEvent::Key { keysym, down } => self.keys.key(keysym, down),
            // Touches are for a porthole's picture, and this host has none.
            InputEvent::Touch { .. } => {}
        }
    }

    /// Tells the device once its press drags files, for it to go on with them past the picture. Nothing tells of a drag
    /// beginning.
    fn look(&mut self) {
        if self.buttons & 1 == 0 {
            self.told = false;
        } else if !self.told && drag::under_way() {
            self.told = true;
            let files = Arc::clone(&self.files);
            // Beside the pointer, which goes on meanwhile.
            std::thread::spawn(move || {
                if let Err(error) = drag::look(&files) {
                    log::warn!("What the device's pointer drags can't be told: {error}");
                }
            });
        }
    }

    fn drag(&mut self, request: DragRequest) {
        match request {
            DragRequest::Enter { .. } if screen_locked() => {}
            DragRequest::Enter { x, y, items, .. } => {
                self.release();
                send(&[self.move_to(x, y)]);
                self.carried = Carried::begin(items, &self.files, || send(&[mouse(MOUSEEVENTF_LEFTDOWN, 0, 0, 0)]));
                if self.carried.is_none() {
                    send(&[mouse(MOUSEEVENTF_LEFTUP, 0, 0, 0)]);
                }
            }
            DragRequest::Drop { x, y } => {
                let Some(carried) = self.carried.take() else { return };
                send(&[self.move_to(x, y)]);
                // What is there has to see them come before it can take them, and doesn't tell.
                std::thread::sleep(Duration::from_millis(50));
                carried.drop();
                send(&[mouse(MOUSEEVENTF_LEFTUP, 0, 0, 0)]);
            }
            DragRequest::Leave {} => self.release(),
        }
    }

    /// Scrolls by `delta` points: content following a finger that moves down scrolls up, as on a phone.
    fn scroll(&mut self, delta: (f64, f64)) {
        self.wheel(delta.1 * WHEEL_PER_POINT, -delta.0 * WHEEL_PER_POINT);
    }

    fn wheel(&mut self, vertical: f64, horizontal: f64) {
        let sign = if self.wheel_reversed { -1.0 } else { 1.0 };
        let total = (self.residual.0 + sign * vertical, self.residual.1 + sign * horizontal);
        self.residual = (total.0.fract(), total.1.fract());
        let mut inputs = Vec::new();
        for (wheel, units) in [(MOUSEEVENTF_WHEEL, total.0 as i32), (MOUSEEVENTF_HWHEEL, total.1 as i32)] {
            if units != 0 {
                inputs.push(mouse(wheel, 0, 0, units));
            }
        }
        send(&inputs);
    }

    /// One step of a flick's glide: UIScrollView's normal deceleration, which the phone also follows, keeping 0.998 of
    /// the velocity every millisecond, until it slows to a stop.
    fn glide_on(&mut self) {
        let Some(Glide { velocity, last }) = self.glide.take() else { return };
        let now = Instant::now();
        let elapsed = now.duration_since(last).as_secs_f64();
        let kept = 0.998f64.powf(elapsed * 1000.0);
        let velocity = (velocity.0 * kept, velocity.1 * kept);
        if velocity.0.hypot(velocity.1) <= 20.0 {
            return;
        }
        self.glide = Some(Glide { velocity, last: now });
        self.scroll((velocity.0 * elapsed, velocity.1 * elapsed));
    }

    /// Lets go of whatever is held: a phone gone mid-drag would leave it held, and the PC's own clicks with it. Files are
    /// dropped nowhere, as they would be in the folder that happens to be under the pointer.
    fn release(&mut self) {
        let mut inputs = Vec::new();
        if let Some(carried) = self.carried.take() {
            carried.leave();
            inputs.push(mouse(MOUSEEVENTF_LEFTUP, 0, 0, 0));
        } else if self.buttons & 1 != 0 && drag::under_way() {
            send(&[key(VK_ESCAPE, true), key(VK_ESCAPE, false)]);
            for _ in 0..50 {
                if !drag::under_way() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        for (bit, up) in [(1, MOUSEEVENTF_LEFTUP), (2, MOUSEEVENTF_RIGHTUP), (4, MOUSEEVENTF_MIDDLEUP)] {
            if self.buttons & bit != 0 {
                inputs.push(mouse(up, 0, 0, 0));
            }
        }
        if self.pinching {
            inputs.push(key(VK_LCONTROL, false));
        }
        send(&inputs);
        self.buttons = 0;
        self.keys.release();
    }
}

/// Moves the pointer a little, and back, for what is under it to be seen.
pub fn nudge() {
    for step in [1, -1, 1, -1] {
        send(&[mouse(MOUSEEVENTF_MOVE, step, 0, 0)]);
        std::thread::sleep(Duration::from_millis(15));
    }
}

/// Whether the person using the PC has the wheel's direction reversed in Windows' settings. Windows then reverses
/// `SendInput`'s wheel too, and has no public call that tells.
fn wheel_reversed() -> bool {
    user_setting(w!(r"Control Panel\Mouse"), w!("ReverseMouseWheelDirection")).is_some_and(|reversed| reversed != 0)
}

/// Keys by X11 keysym (section 8), with modifiers held across them.
///
/// The phone's characters go in as the characters themselves (`KEYEVENTF_UNICODE`), not as the PC's keys: the phone
/// composed them with its own keyboard, so neither the PC's Caps Lock nor its input method may change them, and
/// Microsoft Pinyin, in Chinese, would take letters typed on keys as pinyin and spaces as picking a word. Only a
/// shortcut, a character with Ctrl, Alt or the Windows key held, presses the character's own key, which is what shortcuts read.
#[derive(Default)]
struct Keys {
    /// What each key held down pressed, so its release lets go of the same.
    held: HashMap<u32, Vec<INPUT>>,
    /// When a character last went in as itself, for `send_paced`.
    last_character: Option<Instant>,
}

/// The least time between two halves of characters typed as themselves (see `send_paced`).
const CHARACTER_GAP: Duration = Duration::from_millis(8);

/// The modifier keys.
fn modifier(keysym: u32) -> Option<VIRTUAL_KEY> {
    Some(match keysym {
        0xFFE1 => VK_LSHIFT,
        0xFFE2 => VK_RSHIFT,
        0xFFE3 => VK_LCONTROL,
        0xFFE4 => VK_RCONTROL,
        0xFFE7 | 0xFFE9 => VK_LMENU,
        0xFFE8 | 0xFFEA => VK_RMENU,
        0xFFEB => VK_LWIN,
        0xFFEC => VK_RWIN,
        0xFFE5 => VK_CAPITAL,
        _ => return None,
    })
}

fn named(keysym: u32) -> Option<VIRTUAL_KEY> {
    Some(match keysym {
        0xFF08 => VK_BACK,
        0xFF09 => VK_TAB,
        0xFF0D | 0xFF8D => VK_RETURN,
        0xFF1B => VK_ESCAPE,
        0xFFFF => VK_DELETE,
        0xFF63 => VK_INSERT,
        0xFF50 => VK_HOME,
        0xFF57 => VK_END,
        0xFF55 => VK_PRIOR,
        0xFF56 => VK_NEXT,
        0xFF51 => VK_LEFT,
        0xFF52 => VK_UP,
        0xFF53 => VK_RIGHT,
        0xFF54 => VK_DOWN,
        0xFFBE..=0xFFC9 => VIRTUAL_KEY(VK_F1.0 + (keysym - 0xFFBE) as u16),
        _ => return None,
    })
}

/// The character a keysym types: Latin-1 as itself, anything else as `0x0100_0000 | scalar`.
fn character(keysym: u32) -> Option<char> {
    let value = if keysym & 0x0100_0000 != 0 { keysym & 0x00FF_FFFF } else { keysym };
    match value {
        0x20..=0x7E | 0xA0..=0xFF => char::from_u32(value),
        0x0100.. if keysym & 0x0100_0000 != 0 => char::from_u32(value),
        _ => None,
    }
}

impl Keys {
    fn key(&mut self, keysym: u32, down: bool) {
        if !down {
            if let Some(pressed) = self.held.remove(&keysym) {
                let released: Vec<INPUT> = pressed.iter().rev().map(released).collect();
                self.send_paced(&released);
            }
            return;
        }
        if self.held.contains_key(&keysym) {
            // A repeat of a key already down: press its key again, as holding it would.
            if let Some(pressed) = self.held.get(&keysym) {
                let again = pressed.iter().filter(|input| !is_shift(input)).copied().collect::<Vec<_>>();
                self.send_paced(&again);
            }
            return;
        }
        let pressed = if let Some(vk) = modifier(keysym).or_else(|| named(keysym)) {
            vec![key(vk, true)]
        } else if let Some(character) = character(keysym) {
            if self.shortcut_held() { self.shortcut_down(character) } else { unicode_down(character) }
        } else {
            log::debug!("No key for keysym {keysym:#x}");
            return;
        };
        self.send_paced(&pressed);
        self.held.insert(keysym, pressed);
    }

    /// Sends `inputs`, a moment after the last character typed as itself: an app reading
    /// through the Text Services Framework, as Notepad does, takes a quicker run of such characters in out of order,
    /// or as copies of one, as it does from a burst.
    fn send_paced(&mut self, inputs: &[INPUT]) {
        let characters = inputs.iter().any(is_character);
        // Any key right after a character waits too, so that Enter doesn't overtake the word before it.
        if let Some(last) = self.last_character {
            std::thread::sleep(CHARACTER_GAP.saturating_sub(last.elapsed()));
        }
        send(inputs);
        if characters {
            self.last_character = Some(Instant::now());
        }
    }

    fn shift_held(&self) -> bool {
        self.held.contains_key(&0xFFE1) || self.held.contains_key(&0xFFE2)
    }

    /// Ctrl, Alt or the Windows key down: the next key is a shortcut, not typing.
    fn shortcut_held(&self) -> bool {
        [0xFFE3, 0xFFE4, 0xFFE7, 0xFFE8, 0xFFE9, 0xFFEA, 0xFFEB, 0xFFEC].iter().any(|keysym| self.held.contains_key(keysym))
    }

    /// Presses the character's own key, as the shortcut it is part of reads it: Ctrl+W, never Ctrl+Shift+W,
    /// whatever the letter's case or the PC's Caps Lock. Shift comes only from the phone's own Shift key, or for a sign
    /// that needs it, as Ctrl++ does. A character the layout has no key for goes in as itself.
    fn shortcut_down(&self, character: char) -> Vec<INPUT> {
        let mut units = [0u16; 2];
        let encoded = character.encode_utf16(&mut units);
        if encoded.len() == 1 {
            // SAFETY: a plain layout query.
            let scan = unsafe { VkKeyScanW(encoded[0]) };
            let (vk, shift_state) = ((scan & 0xFF) as u16, ((scan >> 8) & 0xFF) as u8);
            // -1 is no key; a key that needs Ctrl or Alt to type the character (AltGr layouts) goes in as the character.
            if scan != -1 && shift_state & !1 == 0 {
                let cased = character.is_alphabetic() && character.to_lowercase().ne(character.to_uppercase());
                let mut inputs = Vec::new();
                if shift_state & 1 != 0 && !cased && !self.shift_held() {
                    inputs.push(key(VK_LSHIFT, true));
                }
                inputs.push(key(VIRTUAL_KEY(vk), true));
                return inputs;
            }
        }
        unicode_down(character)
    }

    /// Types `text` as characters, whatever the keyboard layout, a character at a time (see `send_paced`). A line
    /// break is Enter.
    fn type_text(&mut self, text: &str) {
        for character in text.chars() {
            let pressed =
                if character == '\n' || character == '\r' { vec![key(VK_RETURN, true)] } else { unicode_down(character) };
            self.send_paced(&pressed);
            self.send_paced(&pressed.iter().map(released).collect::<Vec<_>>());
        }
    }

    fn release(&mut self) {
        let held: Vec<_> = self.held.drain().flat_map(|(_, pressed)| pressed.into_iter().rev()).collect();
        // Caps Lock is a toggle the phone set on purpose, so it stays: releasing its key doesn't change it.
        send(&held.iter().map(released).collect::<Vec<_>>());
    }
}

/// Types `password` into the lock screen, then Enter, and says whether that unlocked it, which takes seconds: first
/// Ctrl, which lifts the lock screen's picture to show the field without typing into it, then, once it shows, the
/// password a character at a time. The field takes the PIN or the account's password, whichever Windows asks for.
/// An account without a password has a button in the field's place, which the Enter presses.
/// Only `SYSTEM` can reach the lock screen (`input_desktop`), on a thread that ends with it.
pub fn type_into_lock_screen(mut password: String) -> bool {
    send(&[key(VK_LCONTROL, true), key(VK_LCONTROL, false)]);
    std::thread::sleep(Duration::from_millis(900));
    type_characters(&password, screen_locked);
    // Don't leave the password lying in freed memory.
    // SAFETY: zeroes are valid UTF-8.
    unsafe { password.as_bytes_mut().fill(0) };
    // A PIN of the right length may need no Enter, which would then go to the app in front.
    std::thread::sleep(Duration::from_millis(300));
    if screen_locked() {
        press_enter();
    }
    let until = Instant::now() + UNLOCK_TIMEOUT;
    while screen_locked() {
        if Instant::now() > until {
            // A wrong one leaves a message with an OK button in the field's place, which the next try needs back.
            press_enter();
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    true
}

/// Types `text` a character at a time, as long as `may` says so before each; whether it typed all of it.
pub fn type_characters(text: &str, may: impl Fn() -> bool) -> bool {
    text.chars().all(|character| {
        if !may() {
            return false;
        }
        let pressed = unicode_down(character);
        send(&pressed);
        send(&pressed.iter().map(released).collect::<Vec<_>>());
        std::thread::sleep(Duration::from_millis(15));
        true
    })
}

pub fn press_enter() {
    send(&[key(VK_RETURN, true), key(VK_RETURN, false)]);
}

/// The presses that type `character` as itself.
fn unicode_down(character: char) -> Vec<INPUT> {
    let mut units = [0u16; 2];
    character.encode_utf16(&mut units).iter().map(|unit| unicode(*unit, true)).collect()
}

fn is_character(input: &INPUT) -> bool {
    // SAFETY: the union is read as the keyboard input its type says it is.
    input.r#type == INPUT_KEYBOARD && unsafe { input.Anonymous.ki.dwFlags } & KEYEVENTF_UNICODE == KEYEVENTF_UNICODE
}

fn is_shift(input: &INPUT) -> bool {
    // SAFETY: every INPUT these keep is a keyboard one.
    input.r#type == INPUT_KEYBOARD && unsafe { input.Anonymous.ki.wVk } == VK_LSHIFT
}

/// The release of a key press.
fn released(input: &INPUT) -> INPUT {
    let mut release = *input;
    // SAFETY: every INPUT these keep is a keyboard one.
    unsafe {
        release.Anonymous.ki.dwFlags |= KEYEVENTF_KEYUP;
    }
    release
}

fn mouse(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: 0 },
        },
    }
}

/// A key by its virtual key, with its scan code too, which games and remote sessions read rather than the virtual key.
fn key(vk: VIRTUAL_KEY, down: bool) -> INPUT {
    // SAFETY: a plain layout query.
    let scan = unsafe { MapVirtualKeyW(u32::from(vk.0), MAPVK_VK_TO_VSC_EX) };
    let mut flags = if down { KEYBD_EVENT_FLAGS(0) } else { KEYEVENTF_KEYUP };
    // The arrows, Home, End, Page Up and Down, Insert, Delete, the right-hand Ctrl and Alt and the Windows keys are
    // extended keys.
    if scan & 0xFF00 == 0xE000
        || [
            VK_LEFT, VK_RIGHT, VK_UP, VK_DOWN, VK_HOME, VK_END, VK_PRIOR, VK_NEXT, VK_INSERT, VK_DELETE, VK_RCONTROL, VK_RMENU,
            VK_LWIN, VK_RWIN,
        ]
        .contains(&vk)
    {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: vk, wScan: (scan & 0xFF) as u16, dwFlags: flags, time: 0, dwExtraInfo: 0 },
        },
    }
}

fn unicode(unit: u16, down: bool) -> INPUT {
    let flags = if down { KEYEVENTF_UNICODE } else { KEYEVENTF_UNICODE | KEYEVENTF_KEYUP };
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0), wScan: unit, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

fn send(inputs: &[INPUT]) {
    if inputs.is_empty() {
        return;
    }
    // Onto the lock screen or a UAC prompt, when they show and the host may reach them.
    crate::input_desktop::follow();
    // SAFETY: `inputs` is a live slice of initialized INPUTs.
    let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent as usize != inputs.len() {
        // Blocked by UIPI: the window in front runs as administrator, or the secure desktop shows.
        log::debug!("Windows took {sent} of {} input events", inputs.len());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keysyms_name_their_keys() {
        assert_eq!(modifier(0xFFE3), Some(VK_LCONTROL));
        assert_eq!(modifier(0xFFEB), Some(VK_LWIN), "Super is the Windows key");
        assert_eq!(modifier(0xFFE7), Some(VK_LMENU), "⌥ is Alt");
        assert_eq!(named(0xFFBE), Some(VK_F1));
        assert_eq!(named(0xFFC9), Some(VIRTUAL_KEY(VK_F1.0 + 11)));
        assert_eq!(character(0x61), Some('a'));
        assert_eq!(character(0xE9), Some('é'));
        assert_eq!(character(0x0100_4E2D), Some('中'));
        assert_eq!(character(0x1F), None);
    }

    #[test]
    fn a_scroll_goes_as_far_as_the_finger() {
        let mut travel = Travel::default();
        let mut gone = (0.0, 0.0);
        // One is lost before the finger's 45 points, and it turns back at the end.
        for (distance, phase) in [
            ((0.0, 0.0), ScrollPhase::Began),
            ((0.0, 10.0), ScrollPhase::Changed),
            ((2.0, 45.0), ScrollPhase::Changed),
            ((2.0, 30.0), ScrollPhase::Changed),
            ((2.0, 30.0), ScrollPhase::Ended),
        ] {
            let step = travel.step(distance, phase).expect("a step of the scroll");
            gone = (gone.0 + step.0, gone.1 + step.1);
            assert_eq!(gone, distance);
        }
        assert_eq!(travel.step((2.0, 45.0), ScrollPhase::Changed), None, "one that comes late goes nowhere");
        assert_eq!(travel.step((0.0, 0.0), ScrollPhase::Began), Some((0.0, 0.0)), "the next starts anew");
    }

    #[test]
    fn releases_mirror_presses() {
        let press = key(VK_LEFT, true);
        let release = released(&press);
        // SAFETY: keyboard inputs.
        unsafe {
            assert_eq!(release.Anonymous.ki.dwFlags & KEYEVENTF_KEYUP, KEYEVENTF_KEYUP);
            assert_eq!(release.Anonymous.ki.dwFlags & KEYEVENTF_EXTENDEDKEY, KEYEVENTF_EXTENDEDKEY);
        }
    }
}
