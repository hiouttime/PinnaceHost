//! One session's video: the stage's pictures as they change, encoded and handed to the session's sender, on a thread of
//! its own. Like the Mac's `ScreenStreamer`, it sends nothing while the screen stands still, re-sends the last picture
//! as a keyframe when asked, and holds pictures back while the network is behind rather than queueing them. It takes a
//! picture from the screen only when one may go out, so that each is the newest and none is converted in vain.

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use pinnace_host_common::agents::AgentReplySink;
use pinnace_host_common::{Media, Reply, Tell};
use pinnace_protocol::codec::{
    ControlResponse, DisplaySize, Failure, Integer, ReceiverReport, StreamQuality, VideoCodec,
};
use pinnace_protocol::rate::{PictureShape, RateControl, RateStep, ShapeControl};

use crate::capture::{Duplicator, Next, Stage};
use crate::encode::{VideoEncoder, Wanted};
use crate::gpu::Converter;
use crate::session::Event;
use crate::software::Effort;

pub struct Config {
    pub stage: Stage,
    /// What the session named in `sessionReady`.
    pub codec: VideoCodec,
    /// Whether OpenH264 encodes it (`Chosen`).
    pub software: bool,
    /// Whether the phone decodes 4:4:4.
    pub full_chroma: bool,
    pub max_bitrate: i64,
    pub max_fps: i64,
    pub media: Media,
    /// Hears the quality of what is sent.
    pub reply: Reply,
    /// Hears the pointer's shape each time the screen says it changed, and why the stream ended.
    pub tell: Tell<Event>,
}

impl Config {
    fn failed(&self, detail: String) {
        self.tell.failed(Failure::Other { detail });
    }
}

struct Shared {
    stopped: AtomicBool,
    keyframe: AtomicBool,
    max_bitrate: AtomicI64,
    /// The phone's reports since the thread last looked.
    reports: Mutex<Vec<ReceiverReport>>,
}

pub struct Streamer {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Streamer {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::Relaxed);
    }
}

pub fn start(config: Config) -> Streamer {
    let shared = Arc::new(Shared {
        stopped: AtomicBool::new(false),
        keyframe: AtomicBool::new(true),
        max_bitrate: AtomicI64::new(config.max_bitrate),
        reports: Mutex::new(Vec::new()),
    });
    let thread = std::thread::Builder::new()
        .name("pinnace-stream".into())
        .spawn({
            let shared = Arc::clone(&shared);
            move || run(config, &shared)
        })
        .expect("a thread for the stream");
    Streamer { shared, thread: Some(thread) }
}

impl Streamer {
    pub fn request_keyframe(&self) {
        self.shared.keyframe.store(true, Ordering::Relaxed);
    }

    /// Follows the most the phone now allows.
    pub fn set_max_bitrate(&self, bitrate: i64) {
        self.shared.max_bitrate.store(bitrate, Ordering::Relaxed);
    }

    /// The phone's report of how video arrived, which the bitrate follows (`rate`).
    pub fn report(&self, report: ReceiverReport) {
        log::trace!(
            "Report: {} bytes in {} ms, queue {} ms, capacity {:?}",
            report.bytes.0,
            report.milliseconds.0,
            report.queue_delay.0,
            report.capacity.map(|capacity| capacity.0)
        );
        let mut reports = self.shared.reports.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if reports.len() < 64 {
            reports.push(report);
        }
    }

    /// Tells the thread to end, without waiting for it: it may be waiting for room in the video queue, which ends once
    /// the session lets go of it.
    pub fn stop(mut self) {
        self.shared.stopped.store(true, Ordering::Relaxed);
        drop(self.thread.take());
    }
}

/// How often a still screen's picture is encoded in all, and how long after the last time each pass waits.
const STILL_PASSES: u32 = 3;
const STILL_AFTER: Duration = Duration::from_millis(200);

/// What of the screen's newest picture still has to go out.
#[derive(Default)]
struct Newest {
    /// There is one.
    there: bool,
    /// It hasn't been encoded yet, or has to be once more.
    dirty: bool,
    /// How often it was encoded, and when last: a still screen gets it again, as the Mac host does, and the encoder
    /// spends those frames on its detail.
    passes: u32,
    encoded: Option<Instant>,
}

impl Newest {
    fn came(&mut self) {
        *self = Newest { there: true, dirty: true, ..Newest::default() };
    }

    /// Whether to encode it at `now`, as a keyframe when `keyframe`.
    fn is_due(&mut self, keyframe: bool, now: Instant) -> bool {
        let rested = self.encoded.is_some_and(|encoded| now.duration_since(encoded) >= STILL_AFTER);
        self.dirty |= rested && (1..STILL_PASSES).contains(&self.passes);
        self.there && (self.dirty || keyframe)
    }

    /// The encoder wrote it at `now`. One it skips to keep to the bitrate stays due.
    fn went_out(&mut self, now: Instant) {
        self.dirty = false;
        self.passes += 1;
        self.encoded = Some(now);
    }
}

/// What went out since the log last said so.
struct Tally {
    since: Instant,
    pictures: u32,
    skipped: u32,
    bytes: usize,
    loading: Duration,
    encoding: Duration,
}

impl Tally {
    fn new() -> Self {
        let (loading, encoding) = (Duration::ZERO, Duration::ZERO);
        Tally { since: Instant::now(), pictures: 0, skipped: 0, bytes: 0, loading, encoding }
    }

    /// Logs what went out, every ten seconds of it.
    fn tell(&mut self) {
        let seconds = self.since.elapsed().as_secs_f64();
        if seconds < 10.0 {
            return;
        }
        let each = |time: Duration| time.as_secs_f64() * 1000.0 / f64::from(self.pictures + self.skipped).max(1.0);
        log::info!(
            "Sent {:.0} kbps in {:.1} fps, {} skipped; a picture took {:.1} ms to load and {:.1} ms to encode",
            self.bytes as f64 * 8.0 / seconds / 1000.0,
            f64::from(self.pictures) / seconds,
            self.skipped,
            each(self.loading),
            each(self.encoding)
        );
        *self = Tally::new();
    }
}

fn run(config: Config, shared: &Shared) {
    let stage = config.stage;
    // As on the Mac: the capture gives at most 60.
    let max_fps = config.max_fps.clamp(1, 60) as u32;
    let mut max_bitrate = shared.max_bitrate.load(Ordering::Relaxed);
    let rate = RateControl::new(max_bitrate);
    let shapes = ShapeControl::new(false);
    let mut effort = Effort::new();
    // The whole picture's, while it may go out in 4:4:4: no longer once it turned out that this PC can't.
    let mut pixels = (config.full_chroma && config.codec == VideoCodec::Hevc)
        .then(|| u64::from(stage.width) * u64::from(stage.height));
    // What the link has room for, and what goes out, which is smaller where this PC can't keep up with that.
    let mut fitting = shapes.follow(rate.bitrate(), max_fps, pixels, false);
    let mut shape = fitting;
    let open = |bitrate: i64, shape: PictureShape| {
        let (codec, software, bitrate) = (config.codec, config.software, bitrate as u32);
        VideoEncoder::open(&Wanted { codec, software, stage, max_fps, bitrate, shape })
    };
    let mut encoder = match open(rate.bitrate(), shape) {
        Ok(encoder) => encoder,
        Err(error) => return config.failed(format!("the {:?} encoder won't start: {error}", config.codec)),
    };
    let tell_quality = |encoder: &VideoEncoder, shape: PictureShape| {
        let (width, height) = encoder.size();
        config.reply.control(ControlResponse::Quality(StreamQuality {
            bitrate: Integer(i64::from(encoder.bitrate())),
            fps: Integer(i64::from(shape.fps.min(encoder.fps()))),
            full_chroma: encoder.full_chroma(),
            scale: f64::from(encoder.percent()) / 100.0,
            hdr: false,
            size: DisplaySize { width: Integer(width as i64), height: Integer(height as i64) },
        }));
    };
    let starts = |encoder: &VideoEncoder, shape: PictureShape| {
        let (width, height) = encoder.size();
        log::info!(
            "Streaming {}x{} at {width}x{height}, {} fps, {} kbps, {}",
            stage.width,
            stage.height,
            shape.fps.min(encoder.fps()),
            encoder.bitrate() / 1000,
            encoder.describe()
        );
        tell_quality(encoder, shape);
    };
    starts(&encoder, shape);

    let mut newest = Newest::default();
    let mut duplicator: Option<Duplicator> = None;
    let mut unavailable_since: Option<Instant> = None;
    let mut next_due = Instant::now();
    let mut tally = Tally::new();

    while !shared.stopped.load(Ordering::Relaxed) {
        let Some(screen) = duplicator.as_mut() else {
            if shape.full_chroma && !encoder.full_chroma() {
                pixels = None;
                fitting.full_chroma = false;
                shape.full_chroma = false;
            }
            // A duplication is of the desktop taking input: the lock screen's or a UAC prompt's while they show, when
            // the host may reach them.
            crate::input_desktop::follow();
            match Duplicator::new(stage, encoder.converter().map(|converter| &converter.device)) {
                Ok(new) => {
                    duplicator = Some(new);
                    rate.restarted();
                    unavailable_since = None;
                    // A duplication gives nothing until the screen changes, so the opening picture is a screenshot,
                    // taken after the duplication began so that no change falls between the two. The phone gets it as
                    // a keyframe.
                    let (width, height) = encoder.size();
                    if let Some(bgra) = crate::preview::grab(stage, width as u32, height as u32) {
                        if let Err(error) = encoder.load_screenshot(bgra) {
                            return config.failed(format!("the screen's picture can't be converted: {error}"));
                        }
                        newest.came();
                    }
                    shared.keyframe.store(true, Ordering::Relaxed);
                }
                Err(error) if encoder.converter().is_some_and(Converter::lost) => {
                    log::warn!("The GPU was reset, so the encoder starts over: {error}");
                    match open(rate.bitrate(), shape) {
                        Ok(opened) => {
                            encoder = opened;
                            newest = Newest::default();
                            starts(&encoder, shape);
                        }
                        Err(error) => return config.failed(format!("the GPU was reset: {error}")),
                    }
                }
                Err(error) => {
                    // The secure desktop (UAC, the lock screen) can't be captured; it ends, and the picture comes back.
                    if unavailable_since.is_none() {
                        log::info!("The screen can't be captured for now: {error}");
                        unavailable_since = Some(Instant::now());
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
            }
            continue;
        };

        let before = rate.bitrate();
        // More than the encoder sends at would only have to come down again before a slow link shows.
        let latest_max = shared.max_bitrate.load(Ordering::Relaxed).min(encoder.max_bitrate().into());
        let ceiling = (latest_max != max_bitrate).then(|| rate.set_max(latest_max));
        max_bitrate = latest_max;
        let reports = std::mem::take(&mut *shared.reports.lock().unwrap_or_else(|poisoned| poisoned.into_inner()));
        let path_queue = config.media.path.path_queue_ms();
        let reported = reports.into_iter().map(|report| rate.report(report, path_queue));
        let latest = ceiling.into_iter().chain(reported).fold(None, |last: Option<RateStep>, step| {
            if step.bitrate != last.map_or(before, |last| last.bitrate) {
                log::info!("Bitrate {} kbps: {}", step.bitrate / 1000, step.because);
            }
            Some(step)
        });
        if let Some(RateStep { bitrate, measured, .. }) = latest {
            fitting = shapes.follow(bitrate, max_fps, pixels, measured);
        }
        let bitrate = rate.bitrate();
        let wanted = PictureShape { percent: fitting.percent.min(effort.percent()), ..fitting };
        let last = std::mem::replace(&mut shape, wanted);
        if (shape.percent, shape.full_chroma) != (last.percent, last.full_chroma) {
            match open(bitrate, shape) {
                Ok(opened) => {
                    encoder = opened;
                    starts(&encoder, shape);
                    // The new encoder's device takes the screen over, and has no picture yet.
                    duplicator = None;
                    newest = Newest::default();
                    continue;
                }
                Err(error) => log::warn!("Stays with {}: {error}", encoder.describe()),
            }
        }
        if bitrate != before && let Err(error) = encoder.set_bitrate(bitrate as u32) {
            log::error!("The encoder won't take {bitrate} bps: {error}");
        }
        if bitrate != before || shape != last {
            tell_quality(&encoder, shape);
        }

        // Until the next picture may go out, the screen keeps it.
        let early = next_due.saturating_duration_since(Instant::now());
        if !early.is_zero() {
            std::thread::sleep(early.min(Duration::from_millis(100)));
            continue;
        }
        // The network is behind: the newest goes out once it catches up.
        if config.media.path.video_in_flight() > config.media.path.video_room(encoder.bitrate().into()) {
            std::thread::sleep(Duration::from_millis(4));
            continue;
        }
        let wants_keyframe = || shared.keyframe.load(Ordering::Relaxed);
        let wait = if newest.is_due(wants_keyframe(), Instant::now()) { 0 } else { 50 };
        let changed = screen.next(wait, |next| match next {
            Next::Picture(captured) => {
                let started = Instant::now();
                encoder.load(captured).map(|()| Some(started.elapsed()))
            }
            Next::Unchanged => Ok(None),
        });
        if let Some(png) = screen.pointer.take() {
            config.tell.event(Event::Pointer(png));
        }
        let loading = match changed {
            Ok(loading) => loading,
            Err(error) => {
                log::info!("Screen capture restarts: {error}");
                duplicator = None;
                continue;
            }
        };
        if loading.is_some() {
            newest.came();
        }
        let started = Instant::now();
        if !newest.is_due(wants_keyframe(), started) {
            continue;
        }

        let keyframe = shared.keyframe.swap(false, Ordering::Relaxed);
        // From when this one was due, so that going out a little late doesn't add up to a lower frame rate.
        next_due = started.max(next_due + Duration::from_secs_f64(1.0 / f64::from(shape.fps.min(encoder.fps()))));
        let encoded = match encoder.encode(keyframe) {
            Ok(encoded) => encoded,
            Err(error) => return config.failed(format!("encoding failed: {error}")),
        };
        let (loading, encoding) = (loading.unwrap_or_default(), started.elapsed());
        tally.loading += loading;
        tally.encoding += encoding;
        let Some(encoded) = encoded else {
            tally.skipped += 1;
            shared.keyframe.fetch_or(keyframe, Ordering::Relaxed);
            continue;
        };
        newest.went_out(Instant::now());
        if !encoder.is_hardware() {
            effort.took(encoder.percent(), loading + encoding);
        }
        // A streamer stopped for another, which may already be sending, numbers nothing more: its picture would come
        // between the new one's.
        if shared.stopped.load(Ordering::Relaxed) {
            return;
        }
        if !config.media.send_video(encoded.keyframe, &encoded.units) {
            // The session is gone.
            return;
        }
        rate.sent(encoded.units.len() as i64);
        tally.bytes += encoded.units.len();
        tally.pictures += 1;
        tally.tell();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_skipped_picture_stays_due_until_it_went_out() {
        let start = Instant::now();
        let at = |milliseconds| start + Duration::from_millis(milliseconds);
        let mut newest = Newest::default();
        assert!(!newest.is_due(true, at(0)), "there is none yet, not even for a keyframe");
        newest.came();
        assert!(newest.is_due(false, at(0)));
        // The encoder skipped it, and the screen stands still.
        assert!(newest.is_due(false, at(33)));
        newest.went_out(at(40));
        assert!(!newest.is_due(false, at(60)));
        assert!(newest.is_due(true, at(60)), "a keyframe is the same picture again");
    }

    #[test]
    fn a_still_picture_goes_out_three_times() {
        let start = Instant::now();
        let at = |milliseconds| start + Duration::from_millis(milliseconds);
        let mut newest = Newest::default();
        newest.came();
        newest.went_out(at(0));
        assert!(!newest.is_due(false, at(199)));
        assert!(newest.is_due(false, at(200)));
        newest.went_out(at(210));
        assert!(newest.is_due(false, at(410)));
        newest.went_out(at(420));
        assert!(!newest.is_due(false, at(5000)));
        // Another one starts anew.
        newest.came();
        assert!(newest.is_due(false, at(5001)));
        newest.went_out(at(5010));
        assert!(newest.is_due(false, at(5210)));
    }
}
