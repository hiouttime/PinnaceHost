//! The video's bitrate, following the phone's reports (`ReceiverReport`, every quarter second), and the pictures' shape,
//! following the bitrate, the same on every host.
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

/// Below this hardly any frame is large enough to time (`TIMED_BYTES`), so the link's speed never shows again, and a
/// bitrate that a few slow seconds cut this low has to try for more by itself.
const UNTIMED_BITRATE: i64 = 4_000_000;

/// How long after a cut the bitrate tries for more, without having seen the link's speed again. It doubles up to
/// `REMEMBERED` each time trying filled the link, so a link that is that slow isn't filled over and over.
const TRY_AFTER: Duration = Duration::from_secs(2);

/// How long the bitrate stays low before the pictures get smaller or lose their chroma.
const LOW_TIME: Duration = Duration::from_secs(5);

/// What a stream starts at while the phone allows `max`: 10 Mbps, climbing from there as the link shows room. A start well
/// under what a link carries keeps the first picture from queueing on a slow one before the first report can cut it.
/// Until the link is measured, motion without a queue doubles the bitrate each report, so a LAN reaches its ceiling
/// within about a second.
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
    /// seconds of motion, each with when it did, none longer ago than `REMEMBERED`.
    links: Vec<(i64, Instant)>,
    /// The largest packet sent since the last report.
    largest: i64,
    measured: bool,
    last_cut: Option<Instant>,
    /// What the link carried when it last cleared after filling up, and when that was.
    cleared: Option<(i64, Instant)>,
    /// What the link carried when filling up last cut the bitrate, and when that was.
    filled: Option<(i64, Instant)>,
    /// When the bitrate last tried for more without having seen the link's speed, and how long after a cut it does.
    tried: Option<Instant>,
    try_after: Duration,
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
            tried: None,
            try_after: TRY_AFTER,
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
        self.links.retain(|(_, at)| now.duration_since(*at) < REMEMBERED);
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
            // The cuts that drain one queue count once.
            if let Some(tried) = self.tried.take() {
                let soon = now.duration_since(tried) <= TRY_AFTER;
                self.try_after = if soon { (self.try_after * 2).min(REMEMBERED) } else { TRY_AFTER };
            }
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
        // At a low bitrate no frame is large enough to time, and the speeds seen last may be from a few seconds in which
        // the link all but stood still. Only trying tells that it carries more again: moving pictures show the queue at
        // once if it doesn't, and a still screen tries nothing.
        let waited = self.last_cut.is_none_or(|cut| now.duration_since(cut) > self.try_after);
        let most = UNTIMED_BITRATE.min(ceiling);
        if self.measured && self.bitrate < most && waited && delivered >= self.bitrate / 4 {
            let target = (self.bitrate * 5 / 4).min(most);
            self.tried = Some(now);
            self.links.retain(|(link, _)| *link >= target);
            return self.change(target, "trying for more, as no queue came since the last cut".into(), false);
        }
        // A bitrate cut low makes only frames too small to time, and would stay there. Motion that fills it without a
        // queue climbs back, as far as the link showed lately.
        let shown = lower_third(self.links.iter().map(|(link, _)| *link))
            .filter(|_| largest < TIMED_BYTES && delivered >= self.bitrate * 3 / 4);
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
                rate.largest = 5_000;
                let bytes = rate.bitrate / 64;
                bitrate = rate.report(&report(bytes, 0, None), Some(0), cut + Duration::from_millis(250) * tick).bitrate;
            }
            bitrate
        };
        assert_eq!(after(1..=8), MINIMUM_BITRATE);
        assert_eq!(after(9..=24), UNTIMED_BITRATE);
        // From there a frame is timed, and the slow seconds' speeds don't hold it down.
        let timed = rate.report(&report(100_000, 0, Some(50_000_000)), Some(0), cut + Duration::from_millis(6_250));
        assert_eq!(timed.bitrate, UNTIMED_BITRATE * 5 / 4);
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
            if step.because.starts_with("a queue") && cuts.last().is_none_or(|last| now - *last > TRY_AFTER) {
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
