//! One session's video: the stage's pictures as they change, encoded and handed to the session's sender, on a thread of
//! its own. Like the Mac's `ScreenStreamer`, it sends nothing while the screen stands still, re-sends the last picture
//! as a keyframe when asked, and holds pictures back while the network is behind rather than queueing them.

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

pub struct Config {
    pub stage: Stage,
    /// What the session named in `sessionReady`.
    pub codec: VideoCodec,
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

fn run(config: Config, shared: &Shared) {
    let stage = config.stage;
    // As on the Mac: the capture gives at most 60.
    let max_fps = config.max_fps.clamp(1, 60) as u32;
    let mut max_bitrate = shared.max_bitrate.load(Ordering::Relaxed);
    let rate = RateControl::new(max_bitrate);
    let shapes = ShapeControl::new(false);
    // The whole picture's, while it may go out in 4:4:4: no longer once it turned out that this PC can't.
    let mut pixels = (config.full_chroma && config.codec == VideoCodec::Hevc)
        .then(|| u64::from(stage.width) * u64::from(stage.height));
    let mut shape = shapes.follow(rate.bitrate(), max_fps, pixels, false);
    let open = |bitrate: i64, shape: PictureShape| {
        VideoEncoder::open(&Wanted { codec: config.codec, stage, max_fps, bitrate: bitrate as u32, shape })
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

    let mut has_picture = false;
    // A new picture came that hasn't been encoded yet.
    let mut dirty = false;
    let mut duplicator: Option<Duplicator> = None;
    let mut unavailable_since: Option<Instant> = None;
    let mut next_due = Instant::now();
    let mut sent = (Instant::now(), 0usize, 0u32);
    // How often the newest picture was encoded, and when last: a still screen gets it again, as the Mac host does, and
    // the encoder spends those frames on its detail.
    let mut passes = 0u32;
    let mut encoded_at = Instant::now();

    while !shared.stopped.load(Ordering::Relaxed) {
        let Some(screen) = duplicator.as_mut() else {
            if shape.full_chroma && !encoder.full_chroma() {
                pixels = None;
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
                        has_picture = true;
                        dirty = true;
                    }
                    shared.keyframe.store(true, Ordering::Relaxed);
                }
                Err(error) if encoder.converter().is_some_and(Converter::lost) => {
                    return config.failed(format!("the GPU was reset: {error}"));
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

        let interval = Duration::from_secs_f64(1.0 / f64::from(shape.fps.min(encoder.fps())));
        let now = Instant::now();
        let wait = if dirty { next_due.saturating_duration_since(now) } else { interval.max(Duration::from_millis(50)) };
        let changed = screen.next(wait.as_millis().clamp(1, 100) as u32, |next| match next {
            Next::Picture(captured) => encoder.load(captured).map(|()| true),
            Next::Unchanged => Ok(false),
        });
        if let Some(png) = screen.pointer.take() {
            config.tell.event(Event::Pointer(png));
        }
        match changed {
            Ok(true) => {
                has_picture = true;
                dirty = true;
                passes = 0;
            }
            Ok(false) => {}
            Err(error) => {
                log::info!("Screen capture restarts: {error}");
                duplicator = None;
                continue;
            }
        }

        let before = rate.bitrate();
        let latest_max = shared.max_bitrate.load(Ordering::Relaxed);
        let ceiling = (latest_max != max_bitrate).then(|| rate.set_max(latest_max));
        max_bitrate = latest_max;
        let reports = std::mem::take(&mut *shared.reports.lock().unwrap_or_else(|poisoned| poisoned.into_inner()));
        let path_queue = config.media.path.path_queue_ms();
        // The GPU's encoder changes its bitrate on the go, so it follows the link; OpenH264, which starts over each time,
        // follows only what the phone allows.
        let reported = reports.into_iter().filter(|_| encoder.is_hardware()).map(|report| rate.report(report, path_queue));
        let latest = ceiling.into_iter().chain(reported).fold(None, |last: Option<RateStep>, step| {
            if step.bitrate != last.map_or(before, |last| last.bitrate) {
                log::info!("Bitrate {} kbps: {}", step.bitrate / 1000, step.because);
            }
            Some(step)
        });
        if let Some(RateStep { bitrate, measured, .. }) = latest {
            let last = std::mem::replace(&mut shape, shapes.follow(bitrate, max_fps, pixels, measured));
            if (shape.percent, shape.full_chroma) != (last.percent, last.full_chroma) {
                match open(bitrate, shape) {
                    Ok(opened) => {
                        encoder = opened;
                        starts(&encoder, shape);
                        // The new encoder's device takes the screen over, and has no picture yet.
                        duplicator = None;
                        has_picture = false;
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
        }

        if has_picture && !dirty && (1..STILL_PASSES).contains(&passes) && encoded_at.elapsed() >= STILL_AFTER {
            dirty = true;
        }
        let wants_keyframe = shared.keyframe.load(Ordering::Relaxed);
        if !has_picture || !(dirty || wants_keyframe) || Instant::now() < next_due {
            continue;
        }
        // The network is behind: hold this picture back, and send the newest once it catches up.
        if config.media.path.video_in_flight() > config.media.path.video_room(encoder.bitrate().into()) {
            std::thread::sleep(Duration::from_millis(4));
            continue;
        }

        let keyframe = shared.keyframe.swap(false, Ordering::Relaxed);
        dirty = false;
        next_due = Instant::now() + interval;
        let encoded = match encoder.encode(keyframe) {
            Ok(Some(encoded)) => encoded,
            Ok(None) => {
                if keyframe {
                    shared.keyframe.store(true, Ordering::Relaxed);
                }
                continue;
            }
            Err(error) => return config.failed(format!("encoding failed: {error}")),
        };
        passes += 1;
        encoded_at = Instant::now();
        // A streamer stopped for another, which may already be sending, numbers nothing more: its picture would come
        // between the new one's.
        if shared.stopped.load(Ordering::Relaxed) {
            return;
        }
        if !config.media.send_video(encoded.keyframe, &encoded.units) {
            // The session is gone.
            return;
        }
        let length = encoded.units.len();
        rate.sent(length as i64);
        sent.1 += length;
        sent.2 += 1;
        if sent.0.elapsed() >= Duration::from_secs(10) {
            let seconds = sent.0.elapsed().as_secs_f64();
            log::info!(
                "Sent {:.0} kbps in {:.1} fps",
                sent.1 as f64 * 8.0 / seconds / 1000.0,
                f64::from(sent.2) / seconds
            );
            sent = (Instant::now(), 0, 0);
        }
    }
}
