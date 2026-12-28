//! How much of a stream a device asks for: by the level its person picked, what the way to the host costs, and where the
//! picture is seen. The one place that says so, for the apps to agree on it.

use serde::{Deserialize, Serialize};

use super::NetworkLink;
use crate::codec::{Integer, PortholeView, StreamOptions};

/// The rate a stream out of sight, or in a floating window, is held to.
const UNSEEN_BITRATE: i64 = 1_000_000;
const FLOATING_BITRATE: i64 = 1_500_000;
/// The most frames a second while the device, or its data, is saved: half as many cost about half as much.
const SAVING_FPS: i64 = 30;

/// How much the video may use, from saving data to sharper pictures. Each level spans a floor and a ceiling: where the
/// data costs nothing the host chases the ceiling, as far as the link carries it, and on a metered link it keeps to the
/// floor. Automatic sets no bounds of its own, so it is the most a phone decodes on one and the least that still reads
/// well on the other. A still screen sends next to nothing at any level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, uniffi::Enum)]
pub enum StreamLevel {
    DataSaver,
    Economy,
    Automatic,
    Quality,
    Highest,
}

impl StreamLevel {
    fn floor(self) -> i64 {
        // The least, 1.5 Mbps, still carries the full picture at 30 frames a second: below it the picture shrinks and
        // text blurs.
        match self {
            StreamLevel::DataSaver | StreamLevel::Automatic => 1_500_000,
            StreamLevel::Economy => 2_000_000,
            StreamLevel::Quality => 5_000_000,
            StreamLevel::Highest => 10_000_000,
        }
    }

    fn ceiling(self) -> i64 {
        match self {
            StreamLevel::DataSaver => 3_000_000,
            StreamLevel::Economy => 10_000_000,
            StreamLevel::Quality => 60_000_000,
            StreamLevel::Automatic | StreamLevel::Highest => 150_000_000,
        }
    }

    /// Up to automatic a fast scroll blurs rather than lags; the sharper levels let it come late to stay sharp.
    fn frame_spread(self) -> i64 {
        match self {
            StreamLevel::DataSaver | StreamLevel::Economy | StreamLevel::Automatic => 1,
            StreamLevel::Quality => 2,
            StreamLevel::Highest => 4,
        }
    }
}

/// What a person gives the stream to a host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum StreamBudget {
    Level { level: StreamLevel },
    /// Limits of their own. `frame_spread` is `StreamOptions.frame_spread`.
    Custom { max_bitrate: Integer, max_fps: Integer, frame_spread: Integer },
}

/// `StreamOptions`' fields of these names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct StreamLimits {
    pub max_bitrate: Integer,
    pub max_fps: Option<Integer>,
    pub frame_spread: Integer,
    pub fits_content: bool,
}

#[uniffi::export]
impl StreamBudget {
    /// What it comes to over `link`; on a metered one the least of it while `saves_data`, which of a custom bitrate is a
    /// quarter.
    pub fn limits(&self, link: NetworkLink, saves_data: bool) -> StreamLimits {
        let saving = saves_data && link == NetworkLink::Metered;
        let (floor, ceiling, max_fps, frame_spread, fits_content) = match *self {
            StreamBudget::Level { level } => {
                (level.floor(), level.ceiling(), None, level.frame_spread(), level < StreamLevel::Automatic)
            }
            StreamBudget::Custom { max_bitrate, max_fps, frame_spread } => {
                ((max_bitrate.0 / 4).max(1_000_000), max_bitrate.0, Some(max_fps.0), frame_spread.0, false)
            }
        };
        StreamLimits {
            max_bitrate: Integer(if saving { floor } else { ceiling }),
            max_fps: if saving { saved(max_fps) } else { max_fps }.map(Integer),
            frame_spread: Integer(frame_spread),
            fits_content: fits_content || saving,
        }
    }
}

fn saved(max_fps: Option<i64>) -> Option<i64> {
    Some(max_fps.map_or(SAVING_FPS, |fps| fps.min(SAVING_FPS)))
}

/// Where the picture of a session is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum StreamSight {
    Screen,
    /// In a floating window.
    Pip,
    /// Nowhere, as with the app in the background or its window behind others.
    Unseen,
}

/// What decides a session's stream, the way to the host aside.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct StreamChoice {
    pub budget: StreamBudget,
    pub saves_data: bool,
    /// The device saves power, or is hot enough to slow itself down.
    pub saves_power: bool,
    pub sight: StreamSight,
    pub audio: bool,
    pub porthole: Option<PortholeView>,
}

impl StreamChoice {
    /// Out of sight and floating, the host sends a frame a second, so the picture is current when the person looks again.
    pub fn options(&self, link: NetworkLink) -> StreamOptions {
        let limits = self.budget.limits(link, self.saves_data);
        let fps = limits.max_fps.map(|fps| fps.0);
        let (max_bitrate, max_fps) = match self.sight {
            StreamSight::Screen if self.saves_power => (limits.max_bitrate.0, saved(fps)),
            StreamSight::Screen => (limits.max_bitrate.0, fps),
            StreamSight::Pip => (limits.max_bitrate.0.min(FLOATING_BITRATE), Some(1)),
            StreamSight::Unseen => (limits.max_bitrate.0.min(UNSEEN_BITRATE), Some(1)),
        };
        StreamOptions {
            max_bitrate: Integer(max_bitrate),
            max_fps: max_fps.map(Integer),
            frame_spread: limits.frame_spread,
            fits_content: limits.fits_content,
            audio: self.audio,
            porthole: self.porthole.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn level(level: StreamLevel) -> StreamBudget {
        StreamBudget::Level { level }
    }

    fn choice(budget: StreamBudget) -> StreamChoice {
        StreamChoice { budget, saves_data: true, saves_power: false, sight: StreamSight::Screen, audio: true, porthole: None }
    }

    fn rate(choice: &StreamChoice, link: NetworkLink) -> (i64, Option<i64>) {
        let options = choice.options(link);
        (options.max_bitrate.0, options.max_fps.map(|fps| fps.0))
    }

    #[test]
    fn a_metered_link_takes_the_floor_only_to_save_data() {
        let mut choice = choice(level(StreamLevel::Quality));
        assert_eq!(rate(&choice, NetworkLink::Local), (60_000_000, None));
        assert_eq!(rate(&choice, NetworkLink::Metered), (5_000_000, Some(30)));
        assert!(choice.options(NetworkLink::Metered).fits_content);
        choice.saves_data = false;
        assert_eq!(rate(&choice, NetworkLink::Metered), (60_000_000, None));
        assert!(!choice.options(NetworkLink::Metered).fits_content);
    }

    #[test]
    fn custom_limits_keep_a_quarter_to_save_data() {
        let custom = |bitrate, fps| StreamBudget::Custom {
            max_bitrate: Integer(bitrate),
            max_fps: Integer(fps),
            frame_spread: Integer(4),
        };
        assert_eq!(rate(&choice(custom(20_000_000, 60)), NetworkLink::Internet), (20_000_000, Some(60)));
        assert_eq!(rate(&choice(custom(20_000_000, 60)), NetworkLink::Metered), (5_000_000, Some(30)));
        assert_eq!(rate(&choice(custom(2_000_000, 15)), NetworkLink::Metered), (1_000_000, Some(15)));
    }

    #[test]
    fn a_picture_nobody_watches_costs_next_to_nothing() {
        let mut choice = choice(level(StreamLevel::Automatic));
        choice.sight = StreamSight::Pip;
        assert_eq!(rate(&choice, NetworkLink::Local), (1_500_000, Some(1)));
        choice.sight = StreamSight::Unseen;
        assert_eq!(rate(&choice, NetworkLink::Local), (1_000_000, Some(1)));
    }

    #[test]
    fn saving_power_halves_the_frames() {
        let mut choice = choice(level(StreamLevel::Automatic));
        choice.saves_power = true;
        assert_eq!(rate(&choice, NetworkLink::Local), (150_000_000, Some(30)));
    }
}
