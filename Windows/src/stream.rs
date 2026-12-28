//! One session's video: the stage's pictures as they change, encoded and handed to the session's sender, on a thread of
//! its own. Like the Mac's `ScreenStreamer`, it sends nothing while the screen stands still, re-sends the last picture
//! as a keyframe when asked, and holds pictures back while the network is behind rather than queueing them.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use pinnace_core::wire::Channel;
use pinnace_protocol::codec::{
    DisplaySize, Integer, ReceiverReport, StreamQuality, VideoCodec, VideoHeader,
};
use pinnace_protocol::rate::{RateControl, frame_rate};
use pinnace_ffi::{Connection, Frame};
use tokio::sync::mpsc;

use crate::capture::{Duplicator, Next, Stage};
use crate::encode::{VideoEncoder, Wanted};
use crate::gpu::Converter;

/// The clock a video packet's `sentAt` is on (section 7): microseconds since the host started.
static EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);

pub struct Config {
    pub stage: Stage,
    /// What the session named in `sessionReady`.
    pub codec: VideoCodec,
    pub max_bitrate: i64,
    pub max_fps: i64,
    pub video: mpsc::Sender<Frame>,
    pub pending_video: Arc<AtomicUsize>,
    /// The next video packet's `sequence`: one count for the whole session (section 7), as a phone on QUIC drops a
    /// picture numbered before one it has had, and a streamer that counted from 0 again would freeze its picture.
    pub sequence: Arc<AtomicU32>,
    pub connection: Arc<Connection>,
    pub on_quality: Box<dyn Fn(StreamQuality) + Send>,
    /// The pointer's shape as PNG, each time the screen says it changed (`Blob.cursor`).
    pub on_pointer: Box<dyn Fn(Vec<u8>) + Send>,
    pub on_failure: Box<dyn FnOnce(String) + Send>,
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
    pub fn report(&self, report: &ReceiverReport) {
        log::trace!(
            "Report: {} bytes in {} ms, queue {} ms, capacity {:?}",
            report.bytes.0,
            report.milliseconds.0,
            report.queue_delay.0,
            report.capacity.map(|capacity| capacity.0)
        );
        let mut reports = self.shared.reports.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if reports.len() < 64 {
            reports.push(report.clone());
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
    let mut max_bitrate = shared.max_bitrate.load(Ordering::Relaxed);
    let wanted = Wanted {
        codec: config.codec,
        stage,
        fps: config.max_fps,
        max_bitrate,
    };
    let mut encoder = match VideoEncoder::open(&wanted) {
        Ok(encoder) => encoder,
        Err(error) => return (config.on_failure)(format!("the {:?} encoder won't start: {error}", config.codec)),
    };
    let (width, height) = encoder.size();
    let max_fps = encoder.fps();
    // The GPU's encoder changes its bitrate on the go, so it follows the link; OpenH264 would start over each time.
    let rate = encoder.is_hardware().then(|| RateControl::new(max_bitrate));
    let mut fps = rate.as_ref().map_or(max_fps, |rate| frame_rate(30, rate.bitrate(), max_fps));
    let mut interval = Duration::from_secs_f64(1.0 / f64::from(fps));
    let quality = |bitrate: u32, fps: u32| StreamQuality {
        bitrate: Integer(i64::from(bitrate)),
        fps: Integer(i64::from(fps)),
        full_chroma: false,
        scale: 1.0,
        hdr: false,
        size: DisplaySize { width: Integer(width as i64), height: Integer(height as i64) },
    };
    log::info!(
        "Streaming {}x{} at {}x{}, {} fps, {} kbps, {}",
        stage.width,
        stage.height,
        width,
        height,
        fps,
        encoder.bitrate() / 1000,
        encoder.describe()
    );
    (config.on_quality)(quality(encoder.bitrate(), fps));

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
            // A duplication is of the desktop taking input: the lock screen's or a UAC prompt's while they show, when
            // the host may reach them.
            crate::input_desktop::follow();
            match Duplicator::new(stage, encoder.converter().map(Converter::device)) {
                Ok(new) => {
                    duplicator = Some(new);
                    if let Some(rate) = &rate {
                        rate.restarted();
                    }
                    unavailable_since = None;
                    // A duplication gives nothing until the screen changes, so the opening picture is a screenshot,
                    // taken after the duplication began so that no change falls between the two. The phone gets it as
                    // a keyframe.
                    if let Some(bgra) = crate::preview::grab(stage, width as u32, height as u32) {
                        if let Err(error) = encoder.load_screenshot(bgra) {
                            return (config.on_failure)(format!("the screen's picture can't be converted: {error}"));
                        }
                        has_picture = true;
                        dirty = true;
                    }
                    shared.keyframe.store(true, Ordering::Relaxed);
                }
                Err(error) if encoder.converter().is_some_and(Converter::lost) => {
                    return (config.on_failure)(format!("the GPU was reset: {error}"));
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

        let now = Instant::now();
        let wait = if dirty { next_due.saturating_duration_since(now) } else { interval.max(Duration::from_millis(50)) };
        let changed = screen.next(wait.as_millis().clamp(1, 100) as u32, |next| match next {
            Next::Picture(captured) => encoder.load(captured).map(|()| true),
            Next::Unchanged => Ok(false),
        });
        if let Some(png) = screen.pointer.take() {
            (config.on_pointer)(png);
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

        let latest_max = shared.max_bitrate.load(Ordering::Relaxed);
        let reports = std::mem::take(&mut *shared.reports.lock().unwrap_or_else(|poisoned| poisoned.into_inner()));
        if let Some(rate) = &rate {
            let before = rate.bitrate();
            let ceiling = (latest_max != max_bitrate).then(|| rate.set_max(latest_max));
            max_bitrate = latest_max;
            let path_queue = config.connection.path_queue_ms();
            let bitrate = ceiling.into_iter().chain(reports.into_iter().map(|report| rate.report(report, path_queue))).fold(
                before,
                |last, step| {
                    if step.bitrate != last {
                        log::info!("Bitrate {} kbps: {}", step.bitrate / 1000, step.because);
                    }
                    step.bitrate
                },
            );
            if bitrate != before {
                match encoder.set_bitrate(bitrate as u32) {
                    Ok(()) => {
                        fps = frame_rate(fps, bitrate, max_fps);
                        interval = Duration::from_secs_f64(1.0 / f64::from(fps));
                        (config.on_quality)(quality(encoder.bitrate(), fps));
                    }
                    Err(error) => log::error!("The encoder won't take {bitrate} bps: {error}"),
                }
            }
        } else if latest_max != max_bitrate {
            max_bitrate = latest_max;
            let before = encoder.bitrate();
            match encoder.set_max_bitrate(max_bitrate) {
                Ok(keyframe) => {
                    if keyframe {
                        shared.keyframe.store(true, Ordering::Relaxed);
                    }
                    if encoder.bitrate() != before {
                        log::info!("Bitrate {} kbps, as the phone allows {max_bitrate} bps", encoder.bitrate() / 1000);
                        (config.on_quality)(quality(encoder.bitrate(), fps));
                    }
                }
                Err(error) => log::error!("The encoder won't follow {max_bitrate} bps: {error}"),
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
        let backlog = config.pending_video.load(Ordering::Relaxed) + config.connection.video_backlog() as usize;
        if backlog >= (256usize << 10).max(encoder.bitrate() as usize / 32) {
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
            Err(error) => return (config.on_failure)(format!("encoding failed: {error}")),
        };
        passes += 1;
        encoded_at = Instant::now();
        // Each app checks a packet's units itself (section 7), this one too before it sends its own.
        if crate::encode::units(&encoded.units).is_none() {
            return (config.on_failure)("the encoder wrote units that don't parse".into());
        }
        // A streamer stopped for another, which may already be sending, numbers nothing more: its picture would come
        // between the new one's.
        if shared.stopped.load(Ordering::Relaxed) {
            return;
        }
        let header = VideoHeader {
            keyframe: encoded.keyframe,
            sequence: config.sequence.fetch_add(1, Ordering::Relaxed),
            sent_at: EPOCH.elapsed().as_micros() as u64,
        };
        let mut payload = header.encode();
        payload.extend_from_slice(&encoded.units);
        let length = payload.len();
        config.pending_video.fetch_add(length, Ordering::Relaxed);
        if config.video.blocking_send(Frame { channel: Channel::Video, payload, took_us: 0, lost: 0 }).is_err() {
            // The session is gone.
            return;
        }
        if let Some(rate) = &rate {
            rate.sent(length as i64);
        }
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
