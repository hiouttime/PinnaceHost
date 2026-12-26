use pinnace_protocol::codec::DisplayMode;

/// How a host's own screens are while phones use it, as `cover` decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cover {
    /// In view, as with no phone there.
    Open,
    /// Covered: nobody at the host sees what the phones do there.
    Covered,
    /// Covered while the stage is held for a phone whose connection dropped, which may come back to it.
    Waiting,
}

/// Whether a host covers its own screens, the same on every host, the Mac's `MacDesk` too. `shown` is how the phones
/// show the stage, when the host can cover its own screens and leave the stage in view: on Windows a stage that is a
/// display of the phone's own, on Android the device's display, whose panel goes dark while its picture is still
/// captured. They are covered unless the phones show it as extended, which leaves the host's screens in view as an
/// extended display's are; `held` covers them as waiting. `relocking`: the host was locked again, as it was when the
/// first phone came, and its lock screen isn't up yet, so its screens stay covered until it is.
pub fn cover(shown: Option<DisplayMode>, held: bool, relocking: bool) -> Cover {
    match shown {
        _ if relocking => Cover::Covered,
        None | Some(DisplayMode::Extended) => Cover::Open,
        Some(_) if held => Cover::Waiting,
        Some(_) => Cover::Covered,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covered_while_shown_other_than_extended() {
        assert_eq!(cover(None, false, false), Cover::Open);
        assert_eq!(cover(Some(DisplayMode::Windowed), false, false), Cover::Covered);
        assert_eq!(cover(Some(DisplayMode::FullScreen), false, false), Cover::Covered);
        assert_eq!(cover(Some(DisplayMode::Extended), false, false), Cover::Open);
    }

    #[test]
    fn waiting_while_held() {
        assert_eq!(cover(Some(DisplayMode::FullScreen), true, false), Cover::Waiting);
        assert_eq!(cover(Some(DisplayMode::Extended), true, false), Cover::Open);
    }

    #[test]
    fn covered_until_the_lock_screen_is_up() {
        assert_eq!(cover(None, false, true), Cover::Covered);
        assert_eq!(cover(Some(DisplayMode::Extended), false, true), Cover::Covered);
    }
}
