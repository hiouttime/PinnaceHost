//! The video's bitrate, following the phone's reports (`ReceiverReport`, every quarter second), and the pictures' shape,
//! following the bitrate, the same on every host. Each report moves the bitrate by the first of these it shows:
//!
//! - A queue cuts it. The network queues only when the video outruns it, and then each report finds frames later than the
//!   one before did; lowering the bitrate drains it again. A delay that stays put, such as Wi-Fi adds while it saves
//!   power between sparse frames, is no queue however long it is, and lowering the bitrate for it would never end.
//! - The link's speed, which a large frame shows, leads it. One frame's speed overstates what the link carries steadily,
//!   as Wi-Fi sends in bursts, so the bitrate keeps to 70% of it, down as well as up: a bitrate above what the link
//!   carries makes every frame of a scroll larger than it can cross in time, and queues them long before the delay
//!   shows it.
//! - Video that uses the bitrate without a queue raises it. Frames too small to time, or a link too fast to, show no
//!   speed, and only trying tells what more there is. Each time that fills the link, the next try waits longer.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::codec::ReceiverReport;

pub const MINIMUM_BITRATE: i64 = 400_000;

/// How long the link's speed is remembered, and the longest a bitrate that was cut waits to climb.
const REMEMBERED: Duration = Duration::from_secs(20);

/// How long the bitrate stays where a cut put it, for the queue to drain, and how long it waits to climb after the first.
const HOLD: Duration = Duration::from_secs(2);

/// How soon after a full link cleared it fills again when it carries less than the bitrate. Wi-Fi stands still for a
/// tenth of a second now and then, which fills a link that carries the bitrate well too, but only that once.
const REFILLS_WITHIN: Duration = Duration::from_secs(1);

/// The smallest frame whose time across the link tells its speed, as the phones time them.
const TIMED_BYTES: i64 = 16_000;

/// How long the bitrate stays low before the pictures get smaller or lose their chroma.
const LOW_TIME: Duration = Duration::from_secs(5);

/// What a stream starts at while the phone allows `max`: 10 Mbps, climbing from there as the link shows room. A start well
/// under what a link carries keeps the first picture from queueing on a slow one before the first report can cut it.
/// Until the link is measured, motion doubles the bitrate each report, so a LAN reaches its ceiling within about a second.
fn initial_bitrate(max: i64) -> i64 {
    max.min(10_000_000).max(MINIMUM_BITRATE)
}

/// How a stream's pictures go out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct PictureShape {
    pub fps: u32,
    /// Of the display's size.
    pub percent: u8,
    /// 4:4:4, every pixel's own color; otherwise 4:2:0.
    pub full_chroma: bool,
}

impl PictureShape {
    /// What `bitrate` leaves room for, coming from this shape: below about 3 Mbps 30 frames a second, so each keeps its
    /// detail; below 1.5 Mbps 75% of the size and below 700 kbps 50%, so each pixel keeps bits enough; and 4:4:4 from
    /// about 16 Mbps for 4 million `pixels` and up, less for fewer. Each comes back only well above where it went, so a
    /// bitrate around a line doesn't move it each report.
    fn fitting(self, bitrate: i64, max_fps: u32, pixels: Option<u64>) -> Self {
        // Under 30 frames a second, as in Picture in Picture, each has more of the bitrate, which keeps its size and
        // chroma but raises neither.
        let few = max_fps < 30;
        let budget = bitrate * 30 / i64::from(max_fps.clamp(1, 30));
        let fits = |now: bool, keeps: i64, starts: i64| budget >= if now { keeps } else { starts };
        let percent = if fits(self.percent == 100, 1_500_000, 2_000_000) {
            100
        } else if fits(self.percent >= 75, 700_000, 1_000_000) {
            75
        } else {
            50
        };
        let full_chroma = pixels.is_some_and(|pixels| {
            let area = pixels.min(4_000_000) as i64;
            fits(self.full_chroma, (area * 5 / 2).max(2_500_000), (area * 4).max(4_000_000))
        });
        PictureShape {
            fps: max_fps.min(if fits(self.fps > 30, 2_500_000, 3_000_000) { 60 } else { 30 }),
            percent: if few { percent.min(self.percent) } else { percent },
            full_chroma: full_chroma && (self.full_chroma || !few),
        }
    }
}

/// One stream's shape.
#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct ShapeControl {
    shaping: Mutex<Shaping>,
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl ShapeControl {
    /// `fixed_fps` where the encoder keeps the frame rate it was made with, so fewer frames wait as smaller ones do.
    #[cfg_attr(feature = "uniffi", uniffi::constructor)]
    pub fn new(fixed_fps: bool) -> Arc<Self> {
        Arc::new(ShapeControl { shaping: Mutex::new(Shaping::new(fixed_fps)) })
    }

    /// The shape to send in at `bitrate` from now on, in at most `max_fps` frames a second, and in 4:4:4 only when
    /// given how many `pixels` the whole picture has. Smaller pictures and 4:2:0 start the encoder or the capture again
    /// and look worse for longer than a short dip in the network, so when it `waits` they come only once the bitrate has
    /// stayed low for `LOW_TIME`. Going back up is at once.
    pub fn follow(&self, bitrate: i64, max_fps: u32, pixels: Option<u64>, waits: bool) -> PictureShape {
        let mut shaping = self.shaping.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        shaping.follow(bitrate, max_fps, pixels, waits.then(Instant::now))
    }
}

struct Shaping {
    shape: PictureShape,
    fixed_fps: bool,
    /// Since when the bitrate has been too low for `shape`.
    low_since: Option<Instant>,
}

impl Shaping {
    fn new(fixed_fps: bool) -> Self {
        Shaping { shape: PictureShape { fps: 30, percent: 100, full_chroma: false }, fixed_fps, low_since: None }
    }

    /// `now` is `None` when nothing waits.
    fn follow(&mut self, bitrate: i64, max_fps: u32, pixels: Option<u64>, now: Option<Instant>) -> PictureShape {
        let running = self.shape;
        let fitting = running.fitting(bitrate, max_fps, pixels);
        let kept = PictureShape {
            fps: if self.fixed_fps { fitting.fps.max(running.fps.min(max_fps)) } else { fitting.fps },
            percent: fitting.percent.max(running.percent),
            full_chroma: fitting.full_chroma || running.full_chroma && pixels.is_some(),
        };
        self.low_since = now.filter(|_| fitting != kept).and_then(|now| {
            let since = self.low_since.unwrap_or(now);
            (now.duration_since(since) < LOW_TIME).then_some(since)
        });
        self.shape = if self.low_since.is_some() { kept } else { fitting };
        self.shape
    }
}

/// Where a report or a new ceiling took the bitrate, and why, for the log.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct RateStep {
    pub bitrate: i64,
    pub because: String,
    /// Whether the link's speed or a queue had been seen before this step. Until then the bitrate is a guess, and the
    /// pictures' shape needn't wait to follow it (`ShapeControl::follow`).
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
    /// How late the phone found the frames, and the sender's round trip above the path's shortest.
    delay: Trend,
    round_trip: Trend,
    /// What the link carries steadily, 70% of its speed, as the last twelve reports that showed it did since the last
    /// cut, about three seconds of motion, each with when it did, none longer ago than `REMEMBERED`.
    links: Vec<(i64, Instant)>,
    measured: bool,
    last_cut: Option<Instant>,
    /// How long after the last cut the bitrate may climb again.
    wait: Duration,
    /// What the link carried when it last cleared after filling up, and when that was.
    cleared: Option<(i64, Instant)>,
    restarted: Instant,
}

impl Rate {
    fn new(max: i64, now: Instant) -> Self {
        Rate {
            bitrate: initial_bitrate(max),
            max: max.max(MINIMUM_BITRATE),
            delay: Trend::default(),
            round_trip: Trend::default(),
            links: Vec::new(),
            measured: false,
            last_cut: None,
            wait: HOLD,
            cleared: None,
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
            return self.stay("a queue gone too fast to time");
        }
        let carried = bytes * 8_000_000 / took.as_micros() as i64;
        let earlier = self
            .cleared
            .replace((carried, now))
            .filter(|(_, at)| now.duration_since(*at).saturating_sub(took) < REFILLS_WITHIN);
        let Some((earlier, _)) = earlier else { return self.stay("a link that filled up once") };
        // The link also stands still halfway through, which makes it look slower than it is, never faster.
        let carried = carried.max(earlier);
        let steady = carried * 7 / 10;
        // One picture far larger than the others fills a link that carries the bitrate well.
        if steady >= self.bitrate {
            return self.stay("a link that carries the bitrate filled up again");
        }
        self.cut(Some(steady), format!("a link filled up again carried {} kbps", carried / 1000), now)
    }

    fn report(&mut self, report: &ReceiverReport, path_queue: Option<i64>, now: Instant) -> RateStep {
        // The Mac's encoder keeps each frame to half of its share of the bitrate, so video in full motion uses less than
        // that; a still screen uses next to nothing.
        let used = report.bytes.0 * 8000 / report.milliseconds.0.max(1) >= self.bitrate / 4;
        // The frames a restarted capture held up arrive late without the network being at fault, and a few small
        // frames held up by a busy phone or host come late without any queue, which would hold more than they do.
        let enough = used || report.bytes.0 >= TIMED_BYTES;
        if !enough || now.duration_since(self.restarted) <= Duration::from_secs(1) {
            return self.stay("a report without enough video to judge by");
        }
        let link = report.capacity.map(|capacity| capacity.0 * 7 / 10);
        let (late, rise) = (self.delay.last, report.queue_delay.0 - self.delay.last);
        // A lone late frame is a Wi-Fi hiccup rather than a queue, so a long delay has to hold for two reports.
        let stuck = late >= 200 && rise >= 0;
        // The round trip rises with a queue before the phone's frames come late behind it. Only a rise counts: the
        // shortest never resets, so a path settled at a longer round trip after a route change would otherwise cut again
        // every report.
        let queued = path_queue.is_some_and(|queue| self.round_trip.grows(queue));
        if self.delay.grows(report.queue_delay.0) || stuck || queued {
            let because = format!(
                "a queue: delay {late} then {} ms, round trip {} over its shortest, link {}",
                late + rise,
                path_queue.map_or("not shown".into(), |queue| format!("{queue} ms")),
                link.map_or("not shown".into(), |link| format!("{} kbps", link / 1000))
            );
            return self.cut(link, because, now);
        }

        self.links.extend(link.map(|link| (link, now)));
        self.links.drain(..self.links.len().saturating_sub(12));
        self.links.retain(|(_, at)| now.duration_since(*at) < REMEMBERED);
        let since_cut = self.last_cut.map(|cut| now.duration_since(cut));
        if rise >= 10 || since_cut.is_some_and(|since| since <= HOLD) {
            return self.stay("holding after a cut or a rising delay");
        }
        let steady = lower_third(&self.links);
        let (target, because) = match (link, steady) {
            // On Wi-Fi one report's link speed can be eight times the next one's (541 then 62 Mbps); followed as it
            // came, it moved the bitrate by a quarter or more every other report. So the bitrate follows the lower
            // third, which keeps most frames within their spread when the link dips, and holds for a move under a tenth.
            (Some(link), Some(steady)) => {
                let near = (steady - self.bitrate).abs() < self.bitrate / 10;
                let because = format!("the link showed {} kbps, steadily {} kbps", link / 1000, steady / 1000);
                (if near { self.bitrate } else { steady }, because)
            }
            // No further than the link showed lately, or the next scroll would only bring it down again.
            _ if used => (steady.unwrap_or(self.max).max(self.bitrate), "video flowing without a queue".into()),
            _ => return self.stay("nothing to go by"),
        };
        // Down by at most half a report, and up by a quarter once the link was measured: a burst can show far more than
        // the link carries (202 Mbps one second, about 6 Mbps two seconds later).
        let most = match since_cut {
            Some(since) if since <= self.wait => self.bitrate,
            _ if self.measured || link.is_some() => self.bitrate * 5 / 4,
            _ => self.bitrate * 2,
        };
        self.change(target.max(self.bitrate / 2).min(most), because, link.is_some())
    }

    /// Lowers the bitrate for a queue: to what the `link` carries, which frames queued behind one another arrive at, or
    /// by a little without a frame large enough to tell. A large frame after a pause can also be held back by TCP starting
    /// slowly again and seem slower than the link, so one cut never takes more than half.
    fn cut(&mut self, link: Option<i64>, because: String, now: Instant) -> RateStep {
        let since = self.last_cut.replace(now).map(|cut| now.duration_since(cut));
        self.wait = match since {
            // Still the same queue.
            Some(since) if since <= HOLD => self.wait,
            // It climbed right into this one.
            Some(since) if since > self.wait && since <= self.wait + HOLD => (self.wait * 2).min(REMEMBERED),
            _ => HOLD,
        };
        // The link isn't what it was when it showed these.
        self.links.clear();
        self.change(link.unwrap_or(self.bitrate).clamp(self.bitrate / 2, self.bitrate * 85 / 100), because, true)
    }

    fn stay(&mut self, because: &str) -> RateStep {
        self.change(self.bitrate, because.into(), false)
    }

    fn change(&mut self, bitrate: i64, because: String, measures: bool) -> RateStep {
        let step = RateStep { bitrate: bitrate.clamp(MINIMUM_BITRATE, self.max), because, measured: self.measured };
        self.bitrate = step.bitrate;
        self.measured |= measures;
        step
    }
}

/// How a delay went over the last reports that carried video, in milliseconds.
#[derive(Default)]
struct Trend {
    last: i64,
    /// Whether it rose to `last`.
    rose: bool,
}

impl Trend {
    /// Takes the newest delay, and says whether it grows as behind a queue: long, and up twice in a row.
    fn grows(&mut self, delay: i64) -> bool {
        let rises = delay - self.last >= 5;
        let grows = delay >= 40 && rises && self.rose;
        *self = Trend { last: delay, rose: rises };
        grows
    }
}

/// The highest of the lower third of `links`; `None` without any.
fn lower_third(links: &[(i64, Instant)]) -> Option<i64> {
    let mut speeds: Vec<i64> = links.iter().map(|(link, _)| *link).collect();
    speeds.sort_unstable();
    speeds.get(speeds.len() / 3).copied()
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
    fn once_measured_the_video_climbs_no_further_than_the_link_showed() {
        let start = Instant::now();
        let mut rate = Rate::new(150_000_000, start);
        rate.bitrate = 40_000_000;
        let shown = start + Duration::from_secs(2);
        rate.report(&report(100_000, 0, Some(40_000_000)), None, shown);
        assert_eq!(rate.bitrate, 28_000_000);
        rate.report(&report(400_000, 0, None), None, shown + Duration::from_secs(1));
        assert_eq!(rate.bitrate, 28_000_000);
        // Once that was too long ago, video that uses the bitrate tries for more, and a still screen doesn't.
        rate.report(&report(100_000, 0, None), None, shown + REMEMBERED);
        assert_eq!(rate.bitrate, 28_000_000);
        let step = rate.report(&report(400_000, 0, None), None, shown + REMEMBERED);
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
    fn a_link_that_climbing_fills_again_is_left_alone_for_longer() {
        let start = Instant::now();
        let mut rate = Rate::new(150_000_000, start);
        rate.bitrate = 25_000_000;
        // 150 KB in 60 ms are 20 Mbps, of which the bitrate keeps to 70%. Bursts show 200 Mbps.
        let took = Duration::from_millis(60);
        let burst = report(1_000_000, 0, Some(200_000_000));
        let mut filled = start + Duration::from_secs(2);
        assert_eq!(rate.drained(150_000, took, filled - Duration::from_millis(300)).bitrate, 25_000_000);
        assert_eq!(rate.drained(150_000, took, filled).bitrate, 14_000_000);
        for wait in [2, 4, 8, 16, 20, 20].map(Duration::from_secs) {
            assert_eq!(rate.report(&burst, None, filled + wait).bitrate, 14_000_000, "{wait:?}");
            let climbs = filled + wait + Duration::from_millis(250);
            assert_eq!(rate.report(&burst, None, climbs).bitrate, 17_500_000, "{wait:?}");
            rate.drained(150_000, took, climbs + Duration::from_millis(250));
            filled = climbs + Duration::from_millis(500);
            assert_eq!(rate.drained(150_000, took, filled).bitrate, 14_000_000);
        }
    }

    /// Wi-Fi that carries the video well but stands still now and then.
    #[test]
    fn a_queue_now_and_then_keeps_the_bitrate_up() {
        let start = Instant::now();
        let mut rate = Rate::new(80_000_000, start);
        for tick in 8..1200 {
            let delay = [0, 60, 120].get(tick as usize % 40).copied().unwrap_or(0);
            let now = start + Duration::from_millis(250) * tick;
            rate.report(&report(600_000, delay, Some(60_000_000)), None, now);
            assert!(tick < 40 || rate.bitrate >= 30_000_000, "{} after {tick} reports", rate.bitrate);
        }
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
        assert_eq!(next(3_000), 400_000);
        assert_eq!(next(12_500), 500_000);
        assert_eq!((0..20).map(|_| next(200_000)).last(), Some(7_000_000));
    }

    /// The link all but stands still for a few seconds, which cuts the bitrate to the lowest, and then carries 50 Mbps.
    fn cut_to_the_lowest(start: Instant) -> (Rate, Instant) {
        let mut rate = Rate::new(80_000_000, start);
        let mut now = start + Duration::from_secs(2);
        for delay in (0..).step_by(300).take(16) {
            now += Duration::from_millis(250);
            rate.report(&report(16_000, delay, Some(500_000)), None, now);
        }
        assert_eq!(rate.bitrate, MINIMUM_BITRATE);
        (rate, now)
    }

    #[test]
    fn a_link_that_recovered_is_found_by_trying() {
        let (mut rate, cut) = cut_to_the_lowest(Instant::now());
        // Pictures that take half of the bitrate, as the Mac's encoder keeps them to, none large enough to time.
        let mut after = |ticks: std::ops::RangeInclusive<u32>| {
            let mut bitrate = 0;
            for tick in ticks {
                let bytes = rate.bitrate / 64;
                bitrate = rate.report(&report(bytes, 0, None), Some(0), cut + Duration::from_millis(250) * tick).bitrate;
            }
            bitrate
        };
        assert_eq!(after(1..=8), MINIMUM_BITRATE);
        assert!(after(9..=24) > 10_000_000);
        // From there a frame is timed, and the slow seconds' speeds don't hold it down.
        let timed = rate.report(&report(200_000, 0, Some(50_000_000)), Some(0), cut + Duration::from_millis(6_250));
        assert!(timed.bitrate > 15_000_000, "{}", timed.bitrate);
    }

    #[test]
    fn a_still_screen_tries_nothing() {
        let (mut rate, cut) = cut_to_the_lowest(Instant::now());
        for tick in 1..=400 {
            let step = rate.report(&report(1_500, 0, None), Some(0), cut + Duration::from_millis(250 * tick));
            assert_eq!(step.bitrate, MINIMUM_BITRATE);
        }
    }

    #[test]
    fn a_link_that_stays_slow_is_tried_ever_less() {
        let (mut rate, mut now) = cut_to_the_lowest(Instant::now());
        let (mut queued, mut cuts) = (0, Vec::new());
        // It carries 600 kbps: what is sent beyond that waits, and the next pictures come behind it.
        for _ in 0..480 {
            now += Duration::from_millis(250);
            let before = rate.bitrate;
            queued = (queued + before / 32 - 600_000 / 32).max(0);
            let step = rate.report(&report(before.min(600_000) / 32, queued * 8_000 / 600_000, None), None, now);
            if step.because.starts_with("a queue") && cuts.last().is_none_or(|last| now - *last > HOLD) {
                cuts.push(now);
            }
        }
        let gaps: Vec<Duration> = cuts.windows(2).map(|pair| pair[1] - pair[0]).collect();
        assert!(gaps.len() >= 4 && gaps[0] < Duration::from_secs(8), "{gaps:?}");
        assert!(gaps[3..].iter().all(|gap| *gap > Duration::from_secs(16)), "{gaps:?}");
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
    }

    const WHOLE: PictureShape = PictureShape { fps: 60, percent: 100, full_chroma: false };
    const FULL_HD: Option<u64> = Some(1920 * 1080);

    #[test]
    fn frames_get_fewer_with_the_bitrate_and_come_back_later() {
        let fps = |fps, bitrate, max_fps| PictureShape { fps, ..WHOLE }.fitting(bitrate, max_fps, None).fps;
        assert_eq!(fps(60, 2_500_000, 60), 60);
        assert_eq!(fps(60, 2_400_000, 60), 30);
        assert_eq!(fps(30, 2_800_000, 60), 30);
        assert_eq!(fps(30, 3_000_000, 60), 60);
        assert_eq!(fps(30, 8_000_000, 50), 50);
    }

    #[test]
    fn the_picture_shrinks_with_the_bitrate_and_grows_back_later() {
        let percent = |percent, bitrate| PictureShape { percent, ..WHOLE }.fitting(bitrate, 60, None).percent;
        assert_eq!(percent(100, 1_500_000), 100);
        assert_eq!(percent(100, 1_400_000), 75);
        assert_eq!(percent(75, 1_900_000), 75);
        assert_eq!(percent(75, 2_000_000), 100);
        assert_eq!(percent(75, 600_000), 50);
        assert_eq!(percent(50, 900_000), 50);
        assert_eq!(percent(50, 1_000_000), 75);
        assert_eq!(percent(50, 8_000_000), 100);
    }

    #[test]
    fn full_chroma_starts_well_above_where_it_stops() {
        let chroma = |full_chroma, bitrate, pixels| {
            PictureShape { full_chroma, ..WHOLE }.fitting(bitrate, 60, pixels).full_chroma
        };
        assert!(chroma(false, 10_000_000, FULL_HD));
        assert!(!chroma(false, 8_000_000, FULL_HD));
        assert!(chroma(true, 8_000_000, FULL_HD));
        assert!(!chroma(true, 5_000_000, FULL_HD));
        // More pixels need more, up to 4 million of them.
        assert!(!chroma(false, 15_000_000, Some(3840 * 2160)));
        assert!(chroma(false, 16_000_000, Some(3840 * 2160)));
        assert!(!chroma(true, 50_000_000, None));
    }

    #[test]
    fn few_frames_keep_their_size_and_chroma_at_a_lower_bitrate() {
        let sharp = PictureShape { full_chroma: true, ..WHOLE };
        assert_eq!(sharp.fitting(400_000, 1, FULL_HD), PictureShape { fps: 1, ..sharp });
        // Nor do they start either at any.
        let small = PictureShape { fps: 30, percent: 75, full_chroma: false };
        assert_eq!(small.fitting(50_000_000, 15, FULL_HD), PictureShape { fps: 15, ..small });
    }

    #[test]
    fn a_smaller_shape_waits_until_the_bitrate_has_stayed_low() {
        let start = Instant::now();
        let mut shaping = Shaping::new(false);
        let mut at = |seconds, bitrate| shaping.follow(bitrate, 60, FULL_HD, Some(start + Duration::from_secs(seconds)));
        let sharp = PictureShape { full_chroma: true, ..WHOLE };
        assert_eq!(at(0, 10_000_000), sharp);
        // The frame rate doesn't.
        assert_eq!(at(1, 600_000), PictureShape { fps: 30, ..sharp });
        assert_eq!(at(5, 600_000), PictureShape { fps: 30, ..sharp });
        // The dip was over before five seconds were, so the next one counts from its own start.
        assert_eq!(at(6, 10_000_000), sharp);
        assert_eq!(at(7, 600_000), PictureShape { fps: 30, ..sharp });
        assert_eq!(at(11, 600_000), PictureShape { fps: 30, ..sharp });
        assert_eq!(at(12, 800_000), PictureShape { fps: 30, percent: 75, full_chroma: false });
        // So does the next step down.
        assert_eq!(at(13, 600_000).percent, 75);
        assert_eq!(at(18, 600_000).percent, 50);
        assert_eq!(at(19, 1_000_000).percent, 75);
        assert_eq!(at(19, 10_000_000), sharp);
    }

    #[test]
    fn without_a_wait_the_shape_follows_at_once() {
        let mut shaping = Shaping::new(true);
        assert_eq!(shaping.follow(10_000_000, 60, None, None), WHOLE);
        assert_eq!(shaping.follow(600_000, 60, None, None), PictureShape { fps: 30, percent: 50, full_chroma: false });
    }

    #[test]
    fn a_fixed_frame_rate_waits_too_unless_the_phone_asks_for_less() {
        let start = Instant::now();
        let mut shaping = Shaping::new(true);
        let mut at = |seconds, bitrate, max_fps| {
            shaping.follow(bitrate, max_fps, None, Some(start + Duration::from_secs(seconds))).fps
        };
        assert_eq!(at(0, 10_000_000, 60), 60);
        assert_eq!(at(1, 2_000_000, 60), 60);
        assert_eq!(at(6, 2_000_000, 60), 30);
        assert_eq!(at(7, 10_000_000, 60), 60);
        assert_eq!(at(8, 10_000_000, 1), 1);
    }
}
