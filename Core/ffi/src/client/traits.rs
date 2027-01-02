//! What there is to use on a host's screen, by the kind of device it is. The one place that says so: the apps lay out
//! their controls and ask for a display by these, and never tell the platforms apart themselves.

use crate::codec::DeviceKind;

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct HostTraits {
    /// The screen is a desktop: windows side by side, at any size asked for, shown in any of the display modes. Without
    /// one it is a phone's or a tablet's, which shows one app at a time.
    pub has_desktop: bool,
    /// The app in front has its menus in a menu bar. Without one there is only its name, with its shortcuts behind it.
    pub has_menu_bar: bool,
    /// There is a Dock or a taskbar. Without one the device's own controls stand in its place.
    pub has_dock: bool,
    /// It is Windows' taskbar, and goes by that name.
    pub has_taskbar: bool,
    /// It is used with Back, Home and Recents.
    pub has_navigation_keys: bool,
    /// The screen takes fingers as they are.
    pub is_touchscreen: bool,
    /// It gives its shortcuts with ⌘. Without one it does with Ctrl.
    pub has_command_key: bool,
    /// Files sent to it can be pasted there, or dropped where the person lets go of them.
    pub places_files: bool,
}

/// A host that hasn't said what it is counts as a computer.
#[uniffi::export]
pub fn host_traits(kind: Option<DeviceKind>) -> HostTraits {
    let is_android = kind == Some(DeviceKind::Android);
    HostTraits {
        has_desktop: !is_android,
        has_menu_bar: !is_android,
        has_dock: !is_android,
        has_taskbar: kind == Some(DeviceKind::Pc),
        has_navigation_keys: is_android,
        is_touchscreen: is_android,
        has_command_key: kind == Some(DeviceKind::Mac),
        places_files: matches!(kind, Some(DeviceKind::Mac | DeviceKind::Pc)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_computer_has_a_desktop_with_its_bars() {
        for kind in [Some(DeviceKind::Mac), Some(DeviceKind::Pc), None] {
            let traits = host_traits(kind);
            assert!(traits.has_desktop && traits.has_menu_bar && traits.has_dock, "{kind:?}");
            assert!(!traits.has_navigation_keys && !traits.is_touchscreen, "{kind:?}");
            assert_eq!(traits.has_taskbar, kind == Some(DeviceKind::Pc), "{kind:?}");
            assert_eq!(traits.has_command_key, kind == Some(DeviceKind::Mac), "{kind:?}");
            assert_eq!(traits.places_files, kind.is_some(), "{kind:?}");
        }
    }

    #[test]
    fn an_android_device_has_its_keys_and_takes_fingers() {
        let traits = host_traits(Some(DeviceKind::Android));
        assert!(!traits.has_desktop && !traits.has_menu_bar && !traits.has_dock);
        assert!(traits.has_navigation_keys && traits.is_touchscreen);
    }
}
