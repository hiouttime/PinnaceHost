//! The display a client asks for, by the area it shows the stream in and what the host has. The one place that says so,
//! for the apps to agree on it.

use crate::codec::{DisplayMode, DisplayRequest, DisplaySize, Integer};

/// How many more points More Content puts in the same pixels, each way.
const MORE_CONTENT: f64 = 1.5;

/// What a client shows the stream in.
#[derive(Debug, Clone, Copy, PartialEq, uniffi::Record)]
pub struct StreamArea {
    /// Its size in the client's own points.
    pub width: f64,
    pub height: f64,
    /// The client's screen pixels per point.
    pub scale: f64,
    /// It is on a phone's screen, where a whole desktop is too small to touch and is used with a trackpad.
    pub is_phone: bool,
}

impl StreamArea {
    fn times(&self, factor: f64) -> DisplaySize {
        let points = |length: f64| Integer(((length * factor).round() as i64).max(2));
        DisplaySize { width: points(self.width), height: points(self.height) }
    }
}

/// Whether the area is large enough to offer More Content in: a computer's display always takes it, an Android device's
/// only as a tablet's, which it makes for an area as large, not as its own screen as it is.
#[uniffi::export]
pub fn has_room_for_more(area: StreamArea, mode: DisplayMode, has_desktop: bool) -> bool {
    area.times(1.0).is_large() && (has_desktop || mode == DisplayMode::Windowed)
}

/// The display to ask a host for. A large area has a point of it to each of its own, comfortable to touch, or More
/// Content. In a smaller one a computer's windows get more points on a finer screen, and an Android device hears the
/// area as it is, to take its shape. A phone shows a whole desktop at least 1280 points wide: held upright one of 16:10
/// over the trackpad, sideways one of the area's shape.
#[uniffi::export]
pub fn display_request(area: StreamArea, mode: DisplayMode, has_desktop: bool, more_content: bool) -> DisplayRequest {
    let comfortable = (area.scale / 2.0).max(1.0);
    if has_desktop && area.is_phone && mode != DisplayMode::Windowed {
        if area.width < area.height {
            let size = DisplaySize { width: Integer(1280), height: Integer(800) };
            return DisplayRequest { size, mode, scale: (area.width * area.scale / 1280.0).max(1.5) };
        }
        let factor = comfortable.max(1280.0 / area.width.max(1.0));
        return DisplayRequest { size: area.times(factor), mode, scale: (area.scale / factor).max(1.5) };
    }
    let factor = match has_room_for_more(area, mode, has_desktop) {
        true if more_content => MORE_CONTENT,
        false if has_desktop => comfortable,
        _ => 1.0,
    };
    DisplayRequest { size: area.times(factor), mode, scale: area.scale / factor }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PHONE: StreamArea = StreamArea { width: 400.0, height: 700.0, scale: 3.0, is_phone: true };
    const TABLET: StreamArea = StreamArea { width: 1000.0, height: 700.0, scale: 2.0, is_phone: false };

    fn asked(area: StreamArea, mode: DisplayMode, has_desktop: bool, more_content: bool) -> (i64, i64, f64) {
        let request = display_request(area, mode, has_desktop, more_content);
        assert_eq!(request.mode, mode);
        (request.size.width.0, request.size.height.0, request.scale)
    }

    #[test]
    fn a_large_area_takes_more_content_in_the_same_pixels() {
        for has_desktop in [true, false] {
            assert!(has_room_for_more(TABLET, DisplayMode::Windowed, has_desktop));
            assert_eq!(asked(TABLET, DisplayMode::Windowed, has_desktop, false), (1000, 700, 2.0));
            assert_eq!(asked(TABLET, DisplayMode::Windowed, has_desktop, true), (1500, 1050, 2.0 / 1.5));
        }
        assert_eq!(asked(TABLET, DisplayMode::Extended, true, true), (1500, 1050, 2.0 / 1.5));
    }

    #[test]
    fn an_android_devices_own_screen_has_no_more_content() {
        assert!(!has_room_for_more(TABLET, DisplayMode::FullScreen, false));
        assert_eq!(asked(TABLET, DisplayMode::FullScreen, false, true), (1000, 700, 2.0));
    }

    #[test]
    fn a_small_area_leaves_more_content_out() {
        for has_desktop in [true, false] {
            assert!(!has_room_for_more(PHONE, DisplayMode::Windowed, has_desktop));
        }
        assert_eq!(asked(PHONE, DisplayMode::Windowed, true, true), (600, 1050, 2.0));
        assert_eq!(asked(PHONE, DisplayMode::Windowed, false, true), (400, 700, 3.0));
    }

    #[test]
    fn a_phone_shows_a_whole_desktop_wide_enough_to_use() {
        assert_eq!(asked(PHONE, DisplayMode::FullScreen, true, false), (1280, 800, 1.5));
        let sideways = StreamArea { width: 800.0, height: 400.0, ..PHONE };
        assert_eq!(asked(sideways, DisplayMode::FullScreen, true, false), (1280, 640, 1.875));
    }
}
