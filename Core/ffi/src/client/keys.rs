//! Keys go by the habits of the system in the person's hands: what copies there copies on the host, whichever keys the
//! host itself takes for it. They are turned into the host's own here, so a host takes every key for what it is.

use serde::{Deserialize, Serialize};

use super::live::ESCAPE;

const TAB: u32 = 0xFF09;
const SHIFT: u32 = 0xFFE1;
const CONTROL: u32 = 0xFFE3;
const CONTROL_RIGHT: u32 = 0xFFE4;
const ALT: u32 = 0xFFE9;
/// ⌘, the Windows key or Meta.
pub(crate) const COMMAND: u32 = 0xFFEB;
const COMMAND_RIGHT: u32 = 0xFFEC;

/// This device gives its shortcuts with ⌘, as Apple's do, where any other does with Ctrl.
pub(crate) const BY_COMMAND: bool = cfg!(target_vendor = "apple");

/// The host's key for `keysym` on this device, by whether each gives its shortcuts with ⌘. That key and Ctrl stand for
/// one another between the two, so a Mac's ⌃, which its terminals need, is the Windows key or Meta elsewhere. A PC has
/// nothing for ⌃ but the same Ctrl.
pub(crate) fn host_key(keysym: u32, by_command: bool, host_by_command: bool) -> u32 {
    match keysym {
        _ if by_command == host_by_command => keysym,
        COMMAND | COMMAND_RIGHT => keysym - COMMAND + CONTROL,
        CONTROL | CONTROL_RIGHT if host_by_command => keysym - CONTROL + COMMAND,
        _ => keysym,
    }
}

/// A key press that a button beside the camera cutout sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, uniffi::Enum)]
pub enum Shortcut {
    Copy,
    Paste,
    Cut,
    Undo,
    Redo,
    SelectAll,
    Find,
    Save,
    NewTab,
    CloseWindow,
    PreviousApp,
    Escape,
}

#[uniffi::export]
impl Shortcut {
    /// The keys as this device writes them: "⇧⌘Z" on Apple's, "Ctrl+Shift+Z" on any other.
    pub fn symbol(&self) -> String {
        self.written(BY_COMMAND)
    }
}

impl Shortcut {
    /// The key, and those held down with it, on a system that gives its shortcuts with ⌘ or with Ctrl.
    pub(crate) fn keys(self, by_command: bool) -> (u32, &'static [u32]) {
        let letter = |letter: char| (u32::from(letter), if by_command { &[COMMAND][..] } else { &[CONTROL] });
        match self {
            Shortcut::Copy => letter('c'),
            Shortcut::Paste => letter('v'),
            Shortcut::Cut => letter('x'),
            Shortcut::Undo => letter('z'),
            Shortcut::Redo => (u32::from('z'), if by_command { &[SHIFT, COMMAND] } else { &[CONTROL, SHIFT] }),
            Shortcut::SelectAll => letter('a'),
            Shortcut::Find => letter('f'),
            Shortcut::Save => letter('s'),
            Shortcut::NewTab => letter('t'),
            Shortcut::CloseWindow => letter('w'),
            Shortcut::PreviousApp => (TAB, if by_command { &[COMMAND] } else { &[ALT] }),
            Shortcut::Escape => (ESCAPE, &[]),
        }
    }

    fn written(self, by_command: bool) -> String {
        let (key, held) = self.keys(by_command);
        held.iter()
            .chain([&key])
            .map(|keysym| match *keysym {
                COMMAND => "⌘".into(),
                CONTROL => "Ctrl+".into(),
                ALT => "Alt+".into(),
                SHIFT => if by_command { "⇧" } else { "Shift+" }.into(),
                TAB => if by_command { "⇥" } else { "Tab" }.into(),
                ESCAPE => if by_command { "esc" } else { "Esc" }.into(),
                letter => char::from_u32(letter).unwrap_or_default().to_uppercase().to_string(),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPTION: u32 = 0xFFE7;

    #[test]
    fn what_copies_on_this_device_copies_on_the_host() {
        // An Apple device and a PC or an Android device: ⌘ and ⌃ are both Ctrl there.
        assert_eq!([COMMAND, COMMAND_RIGHT, CONTROL].map(|key| host_key(key, true, false)), [CONTROL, CONTROL_RIGHT, CONTROL]);
        // An Android device and a Mac: Ctrl is ⌘, and Meta the ⌃ that is left.
        assert_eq!([CONTROL, CONTROL_RIGHT, COMMAND].map(|key| host_key(key, false, true)), [COMMAND, COMMAND_RIGHT, CONTROL]);
        for by_command in [true, false] {
            assert_eq!([COMMAND, CONTROL].map(|key| host_key(key, by_command, by_command)), [COMMAND, CONTROL]);
            assert_eq!([SHIFT, OPTION, 0x63].map(|key| host_key(key, by_command, !by_command)), [SHIFT, OPTION, 0x63]);
        }
    }

    #[test]
    fn shortcuts_are_the_systems_own() {
        assert_eq!(Shortcut::Copy.keys(true), (0x63, &[COMMAND][..]));
        assert_eq!(Shortcut::Copy.keys(false), (0x63, &[CONTROL][..]));
        assert_eq!(Shortcut::PreviousApp.keys(false), (TAB, &[ALT][..]));
        let written = |by_command| {
            [Shortcut::Copy, Shortcut::Redo, Shortcut::PreviousApp, Shortcut::Escape].map(|shortcut| shortcut.written(by_command))
        };
        assert_eq!(written(true), ["⌘C", "⇧⌘Z", "⌘⇥", "esc"]);
        assert_eq!(written(false), ["Ctrl+C", "Ctrl+Shift+Z", "Alt+Tab", "Esc"]);
    }
}
