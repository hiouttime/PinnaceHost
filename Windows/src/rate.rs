//! The video's bitrate, following the phone's reports, as the Mac host's `ScreenStreamer.report` moves it.
//!
//! The network queues only when the video outruns it, and then each report finds frames later than the one before did;
//! lowering the bitrate drains it again. A delay that stays put, such as Wi-Fi adds while it saves power between sparse
//! frames, is no queue however long it is, and lowering the bitrate for it would never end.
//!
//! A large frame's speed across the link overstates what it carries steadily, as Wi-Fi sends in bursts, so the bitrate
//! keeps to 70% of it.

use std::time::{Duration, Instant};

use pinnace_ffi::codec::ReceiverReport;

pub const MINIMUM_BITRATE: i64 = 400_000;

pub struct RateControl {
    bitrate: i64,
    max: i64,
    /// The last two reports' queue delays, in milliseconds.
    delays: (i64, i64),
    /// A ceiling was felt: a queue, or a frame slow enough to show the link's speed.
    measured: bool,
    last_cut: Option<Instant>,
    /// When the capture last started, whose first frames come late without the network being at fault.
    started: Instant,
}

impl RateControl {
    pub fn new(bitrate: i64, max: i64, now: Instant) -> Self {
        RateControl { bitrate, max: max.max(MINIMUM_BITRATE), delays: (0, 0), measured: false, last_cut: None, started: now }
    }

    pub fn bitrate(&self) -> i64 {
        self.bitrate
    }

    /// The phone allows `max` from now on. The new bitrate when it has to change.
    pub fn set_max(&mut self, max: i64) -> Option<i64> {
        self.max = max.max(MINIMUM_BITRATE);
        self.change(self.bitrate)
    }

    /// The capture started again, as on another stage.
    pub fn restarted(&mut self, now: Instant) {
        self.started = now;
    }

    /// Moves the bitrate with the phone's latest report. The new bitrate when it changes.
    pub fn report(&mut self, report: &ReceiverReport, now: Instant) -> Option<i64> {
        let link = report.capacity.map(|capacity| capacity.0 * 7 / 10).filter(|link| *link > 0);
        // A few small frames held up by a busy phone or PC come late without any queue.
        if now.duration_since(self.started) <= Duration::from_secs(1) || report.bytes.0 < 16_000 {
            return None;
        }
        let delay = report.queue_delay.0;
        let rise = delay - self.delays.1;
        // A lone late frame is a Wi-Fi hiccup rather than a queue, so a long delay has to hold for two reports.
        let growing = (delay >= 40 && rise >= 5 && self.delays.1 - self.delays.0 >= 5)
            || (delay >= 200 && self.delays.1 >= 200 && rise >= 0);
        self.delays = (self.delays.1, delay);
        if growing {
            self.last_cut = Some(now);
            self.measured = true;
            // Frames queued behind one another arrive at the link's own speed, which the bitrate goes straight to. One
            // report never takes more than half; without a frame large enough to tell, it steps down by a little.
            let target = link.unwrap_or(self.bitrate).max(self.bitrate / 2).min(self.bitrate * 85 / 100);
            log::info!("A queue: delay {} then {} ms; bitrate {} kbps", self.delays.0, self.delays.1, target / 1000);
            return self.change(target);
        }
        if rise >= 10 || self.last_cut.is_some_and(|cut| now.duration_since(cut) <= Duration::from_secs(2)) {
            return None;
        }
        // Motion that kept arriving without a queue building shows room too, though not how much: on a LAN frames
        // arrive too fast to time. Before any ceiling was felt, each report doubles it; after, it probes up by a quarter.
        let flowing = report.bytes.0 * 8000 / report.milliseconds.0.max(1) >= self.bitrate / 10;
        let blind = if self.measured { self.bitrate * 5 / 4 } else { self.bitrate * 2 };
        let target = link.unwrap_or(if flowing { blind } else { self.bitrate });
        let target = if self.measured { target.max(self.bitrate) } else { target };
        self.measured |= link.is_some();
        self.change(target)
    }

    fn change(&mut self, bitrate: i64) -> Option<i64> {
        let clamped = bitrate.clamp(MINIMUM_BITRATE, self.max);
        if clamped == self.bitrate {
            return None;
        }
        self.bitrate = clamped;
        Some(clamped)
    }
}

/// The frame rate to send at `bitrate`: below about 3 Mbps 30 a second, as on the Mac, so each picture keeps its
/// detail.
pub fn fps_for(bitrate: i64, max_fps: u32) -> u32 {
    if bitrate >= 2_500_000 { max_fps } else { max_fps.min(30) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pinnace_ffi::codec::Integer;

    fn report(bytes: i64, delay: i64, capacity: Option<i64>) -> ReceiverReport {
        ReceiverReport {
            bytes: Integer(bytes),
            milliseconds: Integer(250),
            queue_delay: Integer(delay),
            capacity: capacity.map(Integer),
        }
    }

    #[test]
    fn video_flowing_on_a_lan_climbs_to_the_ceiling() {
        let start = Instant::now();
        let mut rate = RateControl::new(20_000_000, 150_000_000, start);
        let mut now = start + Duration::from_secs(2);
        for _ in 0..4 {
            now += Duration::from_millis(250);
            rate.report(&report(1_000_000, 0, None), now);
        }
        assert_eq!(rate.bitrate(), 150_000_000);
    }

    #[test]
    fn a_growing_queue_cuts_to_the_link() {
        let start = Instant::now();
        let mut rate = RateControl::new(40_000_000, 150_000_000, start);
        let now = start + Duration::from_secs(2);
        rate.report(&report(100_000, 10, None), now);
        rate.report(&report(100_000, 20, None), now + Duration::from_millis(250));
        let cut = rate.report(&report(100_000, 60, Some(20_000_000)), now + Duration::from_millis(500));
        // 70% of the link's 20 Mbps, but never below half of what it was.
        assert_eq!(cut, Some(20_000_000));
        // It holds for two seconds after a cut.
        assert_eq!(rate.report(&report(1_000_000, 60, None), now + Duration::from_secs(1)), None);
    }

    #[test]
    fn a_delay_that_stays_put_is_no_queue() {
        let start = Instant::now();
        let mut rate = RateControl::new(10_000_000, 10_000_000, start);
        let now = start + Duration::from_secs(2);
        for step in 0..8 {
            assert_eq!(rate.report(&report(100_000, 120, None), now + Duration::from_millis(250 * step)), None);
        }
        assert_eq!(rate.bitrate(), 10_000_000);
    }

    #[test]
    fn the_phones_ceiling_holds() {
        let start = Instant::now();
        let mut rate = RateControl::new(20_000_000, 150_000_000, start);
        assert_eq!(rate.set_max(8_000_000), Some(8_000_000));
        assert_eq!(fps_for(1_000_000, 60), 30);
        assert_eq!(fps_for(8_000_000, 60), 60);
    }
}
