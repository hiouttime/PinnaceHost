//! The video's bitrate, following the phone's reports (`ReceiverReport`, every quarter second), the same on every host.
//!
//! The network queues only when the video outruns it, and then each report finds frames later than the one before did;
//! lowering the bitrate drains it again. A delay that stays put, such as Wi-Fi adds while it saves power between sparse
//! frames, is no queue however long it is, and lowering the bitrate for it would never end.
//!
//! A large frame's speed across the link overstates what it carries steadily, as Wi-Fi sends in bursts, so the bitrate
//! keeps to 70% of it, down as well as up: a bitrate above what the link carries makes every frame of a scroll larger
//! than it can cross in time, and queues them long before the delay shows it.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::codec::ReceiverReport;

pub const MINIMUM_BITRATE: i64 = 400_000;

/// How long the bitrate stays under what the link carried when it filled up. Bursts show more than the link carries, so
/// following them alone, the bitrate would fill it again every few seconds.
const REMEMBERED: Duration = Duration::from_secs(20);

/// How soon after a full link cleared it fills again when it carries less than the bitrate. Wi-Fi stands still for a
/// tenth of a second now and then, which fills a link that carries the bitrate well too, but only that once.
const REFILLS_WITHIN: Duration = Duration::from_secs(1);

/// The smallest frame whose time across the link tells its speed, as the phones time them.
const TIMED_BYTES: i64 = 16_000;

/// What a stream starts at while the phone allows `max`: 10 Mbps, climbing from there as the link shows room. A start well
/// under what a link carries keeps the first picture from queueing on a slow one before the first report can cut it.
/// Until the link is measured, motion without a queue doubles the bitrate each report, so a LAN reaches its ceiling
/// within about a second.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn initial_bitrate(max: i64) -> i64 {
    max.min(10_000_000).max(MINIMUM_BITRATE)
}

/// The frame rate to send at `bitrate`, sending at `fps` now: below about 3 Mbps 30 a second, so each picture keeps its
/// detail. It goes back to 60 only at 3 Mbps, so a bitrate around the line doesn't move it each report.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn frame_rate(fps: u32, bitrate: i64, max_fps: u32) -> u32 {
    let fast = bitrate >= if fps == 60 { 2_500_000 } else { 3_000_000 };
    max_fps.min(if fast { 60 } else { 30 })
}

/// How much of the display's size to send at `bitrate`, in percent, sending `percent` now: below 1.5 Mbps 75, below
/// 700 kbps 50, so each pixel keeps bits enough. It goes back up only at 2 Mbps and 1 Mbps, so a bitrate around a line
/// doesn't move it each report. The Mac host's `ScreenStreamer` keeps to the same lines.
pub fn picture_percent(percent: u8, bitrate: i64) -> u8 {
    let whole = if percent == 100 { 1_500_000 } else { 2_000_000 };
    let most = if percent >= 75 { 700_000 } else { 1_000_000 };
    match bitrate {
        bitrate if bitrate >= whole => 100,
        bitrate if bitrate >= most => 75,
        _ => 50,
    }
}

/// Where a report or a new ceiling took the bitrate, and why, for the log.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct RateStep {
    pub bitrate: i64,
    pub because: String,
    /// Whether the link's speed or a queue had been seen before this step. Until then the bitrate is a guess, and what
    /// follows it, such as the picture's size, may follow at once.
    pub measured: bool,
}

/// One stream's bitrate.
#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct RateControl {
    rate: Mutex<Rate>,
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl RateControl {
    /// Starts at `initial_bitrate(max)`.
    #[cfg_attr(feature = "uniffi", uniffi::constructor)]
    pub fn new(max: i64) -> Arc<Self> {
        Arc::new(RateControl { rate: Mutex::new(Rate::new(max, Instant::now())) })
    }

    pub fn bitrate(&self) -> i64 {
        self.rate().bitrate
    }

    /// The phone allows `max` from now on: the bitrate goes down to it at once, or up to `initial_bitrate(max)` from
    /// below, as a new stream starts.
    pub fn set_max(&self, max: i64) -> RateStep {
        self.rate().set_max(max)
    }

    /// A video packet of `bytes` went out, which the next report weighs a link too fast to time by.
    pub fn sent(&self, bytes: i64) {
        let mut rate = self.rate();
        rate.largest = rate.largest.max(bytes);
    }

    /// The capture started again, whose first frames come late without the network being at fault.
    pub fn restarted(&self) {
        self.rate().restarted = Instant::now();
    }

    /// The phone's report, and the sender's round trip above the path's shortest (`Connection::path_queue_ms`, `None`
    /// on the stream carrier), both as the report came.
    pub fn report(&self, report: ReceiverReport, path_queue_ms: Option<u32>) -> RateStep {
        self.rate().report(&report, path_queue_ms.map(i64::from), Instant::now())
    }
}

impl RateControl {
    /// `bytes` arrived in `took` while the host held its encoder up for a full link (the Android host does). Nothing
    /// joined them meanwhile, so that is what the link carries, known before a report shows the queue. The bitrate
    /// follows once the link fills again right after (`REFILLS_WITHIN`).
    pub fn drained(&self, bytes: i64, took: Duration) -> RateStep {
        self.rate().drained(bytes, took, Instant::now())
    }

    fn rate(&self) -> std::sync::MutexGuard<'_, Rate> {
        self.rate.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

struct Rate {
    bitrate: i64,
    max: i64,
    /// The queue delays of the last two reports that carried video, newest last.
    delays: (i64, i64),
    /// The sender's round trips above the path's shortest, of the same two reports.
    queues: (i64, i64),
    /// What the link carries steadily, 70% of its speed, as the last twelve reports that showed it did, about three
    /// seconds of motion, each with when it did.
    links: Vec<(i64, Instant)>,
    /// The largest packet sent since the last report.
    largest: i64,
    measured: bool,
    last_cut: Option<Instant>,
    /// What the link carried when it last cleared after filling up, and when that was.
    cleared: Option<(i64, Instant)>,
    /// What the link carried when filling up last cut the bitrate, and when that was.
    filled: Option<(i64, Instant)>,
    restarted: Instant,
}

impl Rate {
    fn new(max: i64, now: Instant) -> Self {
        Rate {
            bitrate: initial_bitrate(max),
            max: max.max(MINIMUM_BITRATE),
            delays: (0, 0),
            queues: (0, 0),
            links: Vec::new(),
            largest: 0,
            measured: false,
            last_cut: None,
            cleared: None,
            filled: None,
            restarted: now,
        }
    }

    fn set_max(&mut self, max: i64) -> RateStep {
        self.max = max.max(MINIMUM_BITRATE);
        let because = format!("the phone allows {} kbps", max / 1000);
        self.change(max.min(self.bitrate.max(initial_bitrate(max))), because, false)
    }

    fn drained(&mut self, bytes: i64, took: Duration, now: Instant) -> RateStep {
        if bytes < TIMED_BYTES || took < Duration::from_millis(10) {
            return self.change(self.bitrate, "a queue gone too fast to time".into(), false);
        }
        let carried = bytes * 8_000_000 / took.as_micros() as i64;
        let earlier = self
            .cleared
            .replace((carried, now))
            .filter(|(_, at)| now.duration_since(*at).saturating_sub(took) < REFILLS_WITHIN);
        let Some((earlier, _)) = earlier else {
            return self.change(self.bitrate, "a link that filled up once".into(), false);
        };
        // The link also stands still halfway through, which makes it look slower than it is, never faster.
        let carried = carried.max(earlier);
        let steady = carried * 7 / 10;
        let because = format!("a link filled up again carried {} kbps", carried / 1000);
        // One picture far larger than the others fills a link that carries the bitrate well.
        if steady >= self.bitrate {
            return self.change(self.bitrate, because, false);
        }
        self.last_cut = Some(now);
        self.filled = Some((carried, now));
        self.change(steady.max(self.bitrate / 2), because, true)
    }

    fn report(&mut self, report: &ReceiverReport, path_queue: Option<i64>, now: Instant) -> RateStep {
        let link = report.capacity.map(|capacity| capacity.0 * 7 / 10);
        if let Some(link) = link {
            self.links.push((link, now));
            self.links.drain(..self.links.len().saturating_sub(12));
        }
        let largest = std::mem::take(&mut self.largest);
        // The frames a restarted capture held up arrive late without the network being at fault, and a few small
        // frames held up by a busy phone or host come late without any queue, which would hold more than they do: at a
        // low bitrate, half of what it sends in a quarter second.
        let enough = TIMED_BYTES.min(self.bitrate / 64);
        if now.duration_since(self.restarted) <= Duration::from_secs(1) || report.bytes.0 < enough {
            return self.change(self.bitrate, "a report without enough video to judge by".into(), false);
        }
        let delay = report.queue_delay.0;
        let rise = delay - self.delays.1;
        // A lone late frame is a Wi-Fi hiccup rather than a queue, so a long delay has to hold for two reports.
        let growing = (delay >= 40 && rise >= 5 && self.delays.1 - self.delays.0 >= 5)
            || (delay >= 200 && self.delays.1 >= 200 && rise >= 0);
        self.delays = (self.delays.1, delay);
        // The round trip above the path's shortest rises with a queue, before the phone's frames come late behind it.
        // Only a rise counts: the shortest never resets, so a path settled at a longer round trip after a route change
        // would otherwise cut again every report.
        let queued = path_queue.is_some_and(|queue| {
            let step = queue - self.queues.1;
            let growing = queue >= 40 && step >= 5 && self.queues.1 - self.queues.0 >= 5;
            self.queues = (self.queues.1, queue);
            growing
        });
        if growing || queued {
            self.last_cut = Some(now);
            // Frames queued behind one another arrive at the link's own speed, which the bitrate goes straight to. A
            // large frame after a pause can also be held back by TCP starting slowly again and seem slower than the
            // link, so one report never takes more than half. Without a frame large enough to tell, it steps down by a
            // little.
            let because = format!(
                "a queue: delay {} then {} ms, round trip {} over its shortest, link {}",
                self.delays.0,
                self.delays.1,
                path_queue.map_or("not shown".into(), |queue| format!("{queue} ms")),
                link.map_or("not shown".into(), |link| format!("{} kbps", link / 1000))
            );
            let target = link.unwrap_or(self.bitrate).max(self.bitrate / 2).min(self.bitrate * 85 / 100);
            return self.change(target, because, true);
        }
        if rise >= 10 || self.last_cut.is_some_and(|cut| now.duration_since(cut) <= Duration::from_secs(2)) {
            return self.change(self.bitrate, "holding after a cut or a rising delay".into(), false);
        }
        // A bitrate still above what a full link carried was cut for a link that only stood still a moment.
        let ceiling = match self.filled {
            Some((carried, at)) if self.bitrate < carried && now.duration_since(at) < REMEMBERED => {
                self.bitrate.max(carried * 85 / 100)
            }
            _ => self.max,
        };
        // On Wi-Fi one report's link speed can be eight times the next one's (541 then 62 Mbps); followed as it came,
        // it moved the bitrate by a quarter or more every other report. So the bitrate follows the lower third of
        // `links`, which keeps most frames within their spread when the link dips, and holds for a move under a
        // tenth. It goes down by at most half a report, and up by a quarter: a burst can show far more than the link
        // carries (202 Mbps one second, about 6 Mbps two seconds later).
        if let (Some(link), Some(steady)) = (link, lower_third(self.links.iter().map(|(link, _)| *link))) {
            let followed = steady.max(self.bitrate / 2).min(self.bitrate * 5 / 4).min(ceiling);
            let target = if (followed - self.bitrate).abs() < self.bitrate / 10 { self.bitrate } else { followed };
            let because = format!("the link showed {} kbps, steadily {} kbps", link / 1000, steady / 1000);
            return self.change(target, because, true);
        }
        // A link too fast for any frame to take measurably long, as on a LAN (where frames finish in < 1.5 ms so
        // `capacity` is absent), shows room only by what it carried. Before any link speed or queue has been seen,
        // motion arriving without a queue doubles the bitrate each report, so a fast scroll reaches the ceiling within
        // half a second. After that it takes a frame that would have shown the link's speed unless the link carries a
        // quarter more, one taking 1.5 ms at 1.8 times the bitrate, and climbs by a quarter: a still screen's small
        // frames show nothing, and climbing on them lifted the bitrate a quarter a report until the next scroll's
        // speed cut it by a third.
        let delivered = report.bytes.0 * 8000 / report.milliseconds.0.max(1);
        // A bitrate cut low makes only frames too small to time, and would stay there. Motion that fills it without a
        // queue climbs back, as far as the link showed lately.
        let recent = self.links.iter().filter(|(_, at)| now.duration_since(*at) < REMEMBERED).map(|(link, _)| *link);
        let shown = lower_third(recent).filter(|_| largest < TIMED_BYTES && delivered >= self.bitrate * 3 / 4);
        if let Some(steady) = shown {
            let target = (self.bitrate * 5 / 4).min(steady).min(ceiling).max(self.bitrate);
            let because = format!("video filled it without a queue, and the link showed {} kbps", steady / 1000);
            return self.change(target, because, false);
        }
        let room = if self.measured {
            largest >= self.bitrate / 3000 && largest >= TIMED_BYTES
        } else {
            delivered >= self.bitrate / 10
        };
        let because = match (room, self.measured) {
            (false, _) => "nothing to go by".into(),
            (true, true) => format!("a {} KB frame crossed too fast to time", largest >> 10),
            (true, false) => "video flowing without a queue".into(),
        };
        let climbed = (self.bitrate * if self.measured { 5 } else { 8 } / 4).min(ceiling);
        let target = if room { climbed } else { self.bitrate };
        self.change(target, because, false)
    }

    fn change(&mut self, bitrate: i64, because: String, measures: bool) -> RateStep {
        let step = RateStep { bitrate: bitrate.clamp(MINIMUM_BITRATE, self.max), because, measured: self.measured };
        self.bitrate = step.bitrate;
        self.measured |= measures;
        step
    }
}

/// The highest of the lower third of `links`; `None` without any.
fn lower_third(links: impl Iterator<Item = i64>) -> Option<i64> {
    let mut links: Vec<i64> = links.collect();
    links.sort_unstable();
    links.get(links.len() / 3).copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::Integer;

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
        let mut rate = Rate::new(150_000_000, start);
        assert_eq!(rate.bitrate, 10_000_000);
        let mut now = start + Duration::from_secs(2);
        for _ in 0..4 {
            now += Duration::from_millis(250);
            rate.report(&report(1_000_000, 0, None), None, now);
        }
        assert_eq!(rate.bitrate, 150_000_000);
    }

    #[test]
    fn once_measured_only_a_large_frame_shows_room() {
        let start = Instant::now();
        let mut rate = Rate::new(150_000_000, start);
        rate.bitrate = 40_000_000;
        let now = start + Duration::from_secs(2);
        rate.report(&report(100_000, 0, Some(40_000_000)), None, now);
        assert_eq!(rate.bitrate, 28_000_000);
        // A still screen's small frames climb nothing.
        rate.report(&report(100_000, 0, None), None, now + Duration::from_millis(250));
        assert_eq!(rate.bitrate, 28_000_000);
        rate.largest = 20_000;
        let step = rate.report(&report(100_000, 0, None), None, now + Duration::from_millis(500));
        assert_eq!((step.bitrate, step.measured), (35_000_000, true));
    }

    #[test]
    fn a_growing_queue_cuts_to_the_link() {
        let start = Instant::now();
        let mut rate = Rate::new(150_000_000, start);
        rate.bitrate = 40_000_000;
        let now = start + Duration::from_secs(2);
        rate.report(&report(100_000, 10, None), None, now);
        rate.report(&report(100_000, 20, None), None, now + Duration::from_millis(250));
        let cut = rate.report(&report(100_000, 60, Some(20_000_000)), None, now + Duration::from_millis(500));
        // 70% of the link's 20 Mbps, but never below half of what it was.
        assert_eq!(cut.bitrate, 20_000_000);
        // It holds for two seconds after a cut.
        let held = rate.report(&report(1_000_000, 60, None), None, now + Duration::from_secs(1));
        assert_eq!(held.bitrate, 20_000_000);
    }

    #[test]
    fn a_link_that_fills_again_cuts_and_is_remembered() {
        let start = Instant::now();
        let mut rate = Rate::new(150_000_000, start);
        rate.bitrate = 25_000_000;
        let filled = start + Duration::from_secs(2);
        // 150 KB in 60 ms are 20 Mbps, of which the bitrate keeps to 70%.
        let took = Duration::from_millis(60);
        assert_eq!(rate.drained(150_000, took, filled - Duration::from_millis(300)).bitrate, 25_000_000);
        assert_eq!(rate.drained(150_000, took, filled).bitrate, 14_000_000);
        // Bursts show 200 Mbps, but the bitrate stays under what the link carried.
        for tick in 1..79 {
            let now = filled + Duration::from_millis(250 * tick);
            let step = rate.report(&report(1_000_000, 0, Some(200_000_000)), None, now);
            assert!(step.bitrate <= 17_000_000, "{} after {tick} reports", step.bitrate);
        }
        assert_eq!(rate.bitrate, 17_000_000);
        let later = rate.report(&report(1_000_000, 0, Some(200_000_000)), None, filled + REMEMBERED);
        assert_eq!(later.bitrate, 21_250_000);
    }

    #[test]
    fn a_full_link_takes_no_more_than_half_at_once() {
        let start = Instant::now();
        let mut rate = Rate::new(150_000_000, start);
        rate.bitrate = 40_000_000;
        let took = Duration::from_millis(100);
        rate.drained(40_000, took, start);
        assert_eq!(rate.drained(40_000, took, start + Duration::from_millis(500)).bitrate, 20_000_000);
        // Above what it carried then, so the link was only standing still if nothing fills it again.
        let now = start + Duration::from_secs(3);
        assert_eq!(rate.report(&report(1_000_000, 0, Some(200_000_000)), None, now).bitrate, 25_000_000);
    }

    #[test]
    fn a_link_that_only_stood_still_cuts_nothing() {
        let start = Instant::now();
        let mut rate = Rate::new(150_000_000, start);
        rate.bitrate = 20_000_000;
        let took = Duration::from_millis(150);
        assert_eq!(rate.drained(40_000, took, start).bitrate, 20_000_000);
        assert_eq!(rate.drained(40_000, took, start + Duration::from_secs(3)).bitrate, 20_000_000);
        // Once more right after, but it carried 40 Mbps the time before.
        let fast = start + Duration::from_secs(6);
        rate.drained(200_000, Duration::from_millis(40), fast);
        assert_eq!(rate.drained(40_000, took, fast + Duration::from_millis(500)).bitrate, 20_000_000);
    }

    #[test]
    fn a_bitrate_cut_low_climbs_back_to_what_the_link_showed() {
        let start = Instant::now();
        let mut rate = Rate::new(150_000_000, start);
        let mut now = start + Duration::from_secs(2);
        rate.report(&report(100_000, 0, Some(10_000_000)), None, now);
        rate.bitrate = MINIMUM_BITRATE;
        let mut next = |bytes| {
            now += Duration::from_millis(250);
            rate.report(&report(bytes, 0, None), None, now).bitrate
        };
        // A still screen's small frames climb nothing.
        assert_eq!(next(7_000), 400_000);
        assert_eq!(next(12_500), 500_000);
        assert_eq!((0..20).map(|_| next(200_000)).last(), Some(7_000_000));
        // Nor does motion once that was too long ago.
        now += REMEMBERED;
        rate.bitrate = MINIMUM_BITRATE;
        assert_eq!(rate.report(&report(12_500, 0, None), None, now).bitrate, 400_000);
    }

    #[test]
    fn a_large_picture_on_a_fast_link_cuts_nothing() {
        let start = Instant::now();
        let mut rate = Rate::new(150_000_000, start);
        assert_eq!(rate.drained(200_000, Duration::from_millis(20), start).bitrate, 10_000_000);
        assert_eq!(rate.drained(10_000, Duration::from_millis(100), start).bitrate, 10_000_000);
        assert_eq!(rate.drained(200_000, Duration::ZERO, start).bitrate, 10_000_000);
    }

    #[test]
    fn a_delay_that_stays_put_is_no_queue() {
        let start = Instant::now();
        let mut rate = Rate::new(10_000_000, start);
        let now = start + Duration::from_secs(2);
        for step in 0..8 {
            assert_eq!(rate.report(&report(100_000, 120, None), None, now + Duration::from_millis(250 * step)).bitrate, 10_000_000);
        }
    }

    #[test]
    fn a_rising_round_trip_cuts_before_the_phone_reports_a_queue() {
        let start = Instant::now();
        let mut rate = Rate::new(150_000_000, start);
        rate.bitrate = 40_000_000;
        let now = start + Duration::from_secs(2);
        rate.report(&report(100_000, 0, None), Some(10), now);
        rate.report(&report(100_000, 0, None), Some(30), now + Duration::from_millis(250));
        let cut = rate.report(&report(100_000, 0, None), Some(60), now + Duration::from_millis(500));
        assert_eq!(cut.bitrate, 34_000_000);
    }

    #[test]
    fn a_round_trip_that_stays_long_is_no_queue() {
        let start = Instant::now();
        let mut rate = Rate::new(150_000_000, start);
        rate.bitrate = 40_000_000;
        let now = start + Duration::from_secs(2);
        for tick in 0..8 {
            let step = rate.report(&report(100_000, 0, None), Some(120), now + Duration::from_millis(250 * tick));
            assert_eq!(step.bitrate, 40_000_000);
        }
    }

    #[test]
    fn the_phones_ceiling_holds() {
        let mut rate = Rate::new(150_000_000, Instant::now());
        assert_eq!(rate.set_max(8_000_000).bitrate, 8_000_000);
        // A higher ceiling lifts it to where a new stream starts.
        assert_eq!(rate.set_max(80_000_000).bitrate, 10_000_000);
        assert_eq!(frame_rate(30, 1_000_000, 60), 30);
        assert_eq!(frame_rate(30, 2_800_000, 60), 30);
        assert_eq!(frame_rate(60, 2_800_000, 60), 60);
        assert_eq!(frame_rate(30, 8_000_000, 50), 50);
    }

    #[test]
    fn the_picture_shrinks_with_the_bitrate_and_grows_back_later() {
        assert_eq!(picture_percent(100, 1_500_000), 100);
        assert_eq!(picture_percent(100, 1_400_000), 75);
        assert_eq!(picture_percent(75, 1_900_000), 75);
        assert_eq!(picture_percent(75, 2_000_000), 100);
        assert_eq!(picture_percent(75, 600_000), 50);
        assert_eq!(picture_percent(50, 900_000), 50);
        assert_eq!(picture_percent(50, 1_000_000), 75);
        assert_eq!(picture_percent(50, 8_000_000), 100);
    }
}
