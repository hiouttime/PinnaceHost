use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use pinnace_protocol::codec::{Controller, DisplayMode, ReceiverReport, StreamOptions, VideoCodec};
use pinnace_protocol::rate::RateControl;
use pinnace_host_common::{Cover, cover};
use tokio::sync::watch;

use crate::local::{self, Local};
use crate::platform::Platform;

/// How long the device stays as a phone whose connection dropped left it, for it to come back to.
const HOLD_TIME: Duration = Duration::from_secs(60);

/// What a session hears from the stage.
pub enum Told {
    /// Who operates the device now, as that session sees it.
    Controller(Controller),
    /// Someone at the device ended every session.
    Ended,
}

pub type Tell = Box<dyn Fn(Told) + Send>;

/// Bits and frames a second: the most a phone asks for, or what the encoder runs at.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rate {
    bitrate: u32,
    fps: u32,
}

impl Rate {
    /// What the phone asks for. The highest bitrate here is above any a phone offers and only keeps a number no encoder
    /// takes out; what the link carries decides (`RateControl`).
    pub fn of(options: &StreamOptions) -> Self {
        Rate {
            bitrate: options.max_bitrate.0.clamp(1_000_000, 240_000_000) as u32,
            fps: options.max_fps.map_or(60, |fps| fps.0).clamp(1, 60) as u32,
        }
    }
}

/// The device's screen and sound as every session shows them. The platform mirrors one display through one encoder, so
/// the first session starts the stream in a codec its phone decodes, later ones join that stream, and the last to leave
/// stops it; the sound is taken while any phone hears it. One session operates the device at a time, as on the other
/// hosts: its phone's input counts, and the encoder follows its stream options and what its link carries.
///
/// While the phones show the device other than as extended, its own screen is covered (`cover`): nobody at it sees what
/// they do, and touching it or pressing a button tells them so (`local`). Holding a button there ends every session.
/// When the last phone's connection drops, the device stays as it left it, covered, for `HOLD_TIME` or until someone at
/// it touches it or locks it; the phone back meanwhile finds it as it was. While a phone is there, or the device is held
/// for one, it doesn't sleep. Once the last is gone, the device is locked again if it was when the first came.
pub struct Stage {
    platform: Arc<Platform>,
    /// Whether the device's own screen is covered, for `local` to follow who is at it.
    covered: watch::Sender<bool>,
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    viewers: HashMap<u64, Viewer>,
    controller: Option<u64>,
    /// The stream's codec and rate while it runs.
    stream: Option<(VideoCodec, Rate)>,
    /// Whether the running encoder was told to make no pictures.
    paused: bool,
    /// Whether the platform takes the device's sound.
    hearing: bool,
    /// How the phones show the device, as the first asked and the operating one since; `None` once the last is gone.
    mode: Option<DisplayMode>,
    held: Option<Held>,
    /// Whether the device was locked when the first phone came.
    relocks: bool,
    /// Whether the platform keeps the device awake, and how it covers its screen, as it was last told.
    kept: Option<(bool, Cover)>,
}

/// The device held for the phone of `key`, whose connection dropped, until `until`.
struct Held {
    key: String,
    until: Instant,
}

/// A session on the stage.
pub struct Viewer {
    pub key: String,
    pub name: String,
    /// The most its phone asks for.
    asked: Rate,
    /// The bitrate its link carries, by its phone's reports.
    bitrate: Arc<RateControl>,
    /// Whether as many pictures are on their way to its phone as may be.
    crowded: bool,
    /// Whether its phone hears the device's sound.
    pub hears: bool,
    pub tell: Tell,
}

impl Viewer {
    pub fn new(key: String, name: String, asked: Rate, hears: bool, tell: Tell) -> Self {
        Viewer { key, name, asked, bitrate: RateControl::new(asked.bitrate.into()), crowded: false, hears, tell }
    }

    pub fn bitrate(&self) -> Arc<RateControl> {
        Arc::clone(&self.bitrate)
    }

    fn rate(&self) -> Rate {
        Rate { bitrate: self.bitrate.bitrate() as u32, fps: self.asked.fps }
    }
}

/// What a session begins with.
pub struct Joined {
    pub codec: VideoCodec,
    pub controller: Controller,
}

impl Stage {
    pub fn new(platform: Arc<Platform>) -> Arc<Self> {
        let stage = Arc::new(Stage { platform, covered: watch::channel(false).0, inner: Mutex::default() });
        tokio::spawn({
            let stage = Arc::clone(&stage);
            async move {
                let mut ticks = tokio::time::interval(Duration::from_secs(1));
                loop {
                    ticks.tick().await;
                    stage.follow_hold();
                }
            }
        });
        tokio::spawn(local::follow(stage.covered.subscribe(), {
            let stage = Arc::clone(&stage);
            move |local| stage.on_local(local)
        }));
        stage
    }

    /// Puts session `id` on the stream, in the codec of the one running, or else the first its phone offers that this
    /// device encodes: H.264 always, HEVC where the child found an encoder worth using. `None` when the phone decodes
    /// none of them, or not the one the running stream is in. A phone that operates hears so with `sessionReady`, the
    /// others at once. The first phone shows the device as `mode`.
    pub fn join(
        &self,
        id: u64,
        viewer: Viewer,
        codecs: &[VideoCodec],
        operate: bool,
        mode: DisplayMode,
    ) -> Option<Joined> {
        let mut inner = self.inner();
        let codec = match inner.stream {
            Some((codec, _)) => codecs.contains(&codec).then_some(codec)?,
            None => {
                let hevc = self.platform.encodes_hevc();
                codecs.iter().copied().find(|&codec| codec == VideoCodec::H264 || hevc)?
            }
        };
        // The first phone, unless the one the device was held for, back; one held for another is locked again first.
        if inner.viewers.is_empty() && inner.held.take_if(|held| held.key == viewer.key).is_none() {
            if inner.held.is_some() {
                log::info!("The device isn't held anymore: another phone came");
            }
            let relocked = self.put_away(&mut inner);
            inner.relocks = relocked || self.platform.locked();
        }
        if inner.viewers.is_empty() {
            inner.mode = Some(mode);
        }
        let own = viewer.rate();
        inner.viewers.insert(id, viewer);
        self.listen(&mut inner);
        if operate {
            hand_control(&mut inner, id, Some(id));
        }
        // Each join starts a new encoder, whose first picture is a keyframe: a keyframe asked of the running one came
        // seconds late on a still screen, and the joining phone waited that long for its first picture.
        let rate = wanted(&inner).unwrap_or(own);
        self.start(&mut inner, codec, rate);
        self.keep(&mut inner);
        Some(Joined { codec, controller: controller_seen_by(&inner, id) })
    }

    /// Takes session `id` off the stream, which stops with the last one. The others hear when the operating one left.
    /// The last one's phone, when its connection `dropped`, has the device held for it.
    pub fn leave(&self, id: u64, dropped: bool) {
        let mut inner = self.inner();
        let Some(viewer) = inner.viewers.remove(&id) else { return };
        self.listen(&mut inner);
        if inner.viewers.is_empty() {
            inner.controller = None;
            inner.stream = None;
            self.platform.stop_stream();
            // A locked device has nobody at it to keep out.
            if dropped && !self.platform.locked() {
                log::info!("The phone went; the device is held for it");
                inner.held = Some(Held { key: viewer.key, until: Instant::now() + HOLD_TIME });
                return self.keep(&mut inner);
            }
            self.put_away(&mut inner);
            return self.keep(&mut inner);
        }
        if inner.controller == Some(id) {
            inner.controller = None;
            for viewer in inner.viewers.values() {
                (viewer.tell)(Told::Controller(Controller::Nobody {}));
            }
            self.pace(&mut inner);
        }
    }

    /// Makes session `id` the one operating the device, and tells every session.
    pub fn take_control(&self, id: u64) {
        let mut inner = self.inner();
        if inner.viewers.contains_key(&id) {
            hand_control(&mut inner, id, None);
            self.drive(&mut inner);
        }
    }

    /// Keeps the most session `id`'s phone asks for from now on, and whether it hears the sound.
    pub fn set_stream(&self, id: u64, asked: Rate, hears: bool) {
        let mut inner = self.inner();
        let Some(viewer) = inner.viewers.get_mut(&id) else { return };
        // Else a change to the sound alone would raise a bitrate the link had brought down.
        if asked.bitrate != viewer.asked.bitrate {
            viewer.bitrate.set_max(asked.bitrate.into());
        }
        viewer.asked = asked;
        viewer.hears = hears;
        self.listen(&mut inner);
        self.drive(&mut inner);
    }

    /// Follows session `id`'s phone's report of how the pictures arrived, with its path's queue (`RateControl::report`).
    pub fn report(&self, id: u64, report: ReceiverReport, path_queue_ms: Option<u32>) {
        let mut inner = self.inner();
        let Some(viewer) = inner.viewers.get(&id) else { return };
        let before = viewer.bitrate.bitrate();
        let step = viewer.bitrate.report(report, path_queue_ms);
        if step.bitrate == before {
            return;
        }
        log::info!("Bitrate {} kbps: {}", step.bitrate / 1000, step.because);
        self.drive(&mut inner);
    }

    /// As many pictures are on their way to session `id`'s phone as may be, until they are `cleared`.
    pub fn crowded(&self, id: u64) {
        let mut inner = self.inner();
        let Some(viewer) = inner.viewers.get_mut(&id) else { return };
        viewer.crowded = true;
        self.pace(&mut inner);
    }

    /// Pictures may go to session `id`'s phone again, after `bytes` arrived there in `took` (`RateControl::drained`).
    pub fn cleared(&self, id: u64, bytes: usize, took: Duration) {
        let mut inner = self.inner();
        let Some(viewer) = inner.viewers.get_mut(&id) else { return };
        viewer.crowded = false;
        let before = viewer.bitrate.bitrate();
        let step = viewer.bitrate.drained(bytes as i64, took);
        if step.bitrate != before {
            log::info!("Bitrate {} kbps: {}", step.bitrate / 1000, step.because);
        }
        self.drive(&mut inner);
    }

    /// The platform started the encoder again by itself, as it does when the display turned.
    pub fn restarted(&self) {
        restarted(&self.inner());
    }

    /// Shows the device as the operating phone asks, as when it changes how it shows it.
    pub fn show_as(&self, id: u64, mode: DisplayMode) {
        let mut inner = self.inner();
        if inner.controller == Some(id) {
            inner.mode = Some(mode);
            self.keep(&mut inner);
        }
    }

    /// The device operating this one, for `hello`: `None` when none does, or it is the device of `key` itself, as after
    /// a dropped connection.
    pub fn operating_name(&self, key: &str) -> Option<String> {
        let inner = self.inner();
        let viewer = inner.viewers.get(&inner.controller?)?;
        (viewer.key != key).then(|| viewer.name.clone())
    }

    /// Runs the stream at the rate it is `wanted` at: a new bitrate applies at once, a new frame rate needs a new
    /// encoder, which starts on a keyframe.
    fn drive(&self, inner: &mut Inner) {
        self.pace(inner);
        let (Some(rate), Some((codec, running))) = (wanted(inner), inner.stream) else { return };
        if rate == running {
            return;
        }
        if rate.fps != running.fps {
            return self.start(inner, codec, rate);
        }
        inner.stream = Some((codec, rate));
        self.platform.set_bitrate(rate.bitrate);
    }

    fn start(&self, inner: &mut Inner, codec: VideoCodec, rate: Rate) {
        self.platform.start_stream(codec, rate.bitrate, rate.fps);
        inner.stream = Some((codec, rate));
        inner.paused = false;
        restarted(inner);
    }

    /// Has the encoder make no pictures while they can't get to the operating phone.
    fn pace(&self, inner: &mut Inner) {
        let paused = crowded(inner);
        if inner.paused != paused {
            inner.paused = paused;
            self.platform.pause(paused);
        }
    }

    /// Takes the device's sound while any phone hears it, and only then: the device plays nothing meanwhile.
    fn listen(&self, inner: &mut Inner) {
        let hearing = inner.viewers.values().any(|viewer| viewer.hears);
        if hearing != inner.hearing {
            inner.hearing = hearing;
            self.platform.hear(hearing);
        }
    }

    /// Ends the hold when the phone didn't come back in time, or the device got locked: someone is at it.
    fn follow_hold(&self) {
        let mut inner = self.inner();
        let Some(held) = &inner.held else { return };
        let late = Instant::now() >= held.until;
        if !late && !self.platform.locked() {
            return;
        }
        let why = if late { "the phone didn't come back" } else { "the device is locked" };
        log::info!("The device isn't held anymore: {why}");
        self.put_away(&mut inner);
        self.keep(&mut inner);
    }

    /// What someone at the covered device does. While it only waits for its phone they get it back at once, as on the
    /// other hosts; else they are told why it is dark, and holding a button ends every session.
    fn on_local(&self, local: Local) {
        let mut inner = self.inner();
        if inner.held.is_some() {
            log::info!("The device isn't held anymore: someone is at it");
            // Locked in front of them rather than put to sleep.
            if std::mem::take(&mut inner.relocks) {
                self.platform.lock_now();
            }
            self.put_away(&mut inner);
            return self.keep(&mut inner);
        }
        // The last phone may have left meanwhile.
        if inner.viewers.is_empty() {
            return;
        }
        match local {
            Local::Here => self.platform.hint(0),
            Local::Holding(left) => self.platform.hint(left),
            Local::Held => self.end(&mut inner),
        }
    }

    /// Ends every session and leaves the device on its lock screen: whoever holds a button needn't be the one who may
    /// use a device that a phone unlocked.
    fn end(&self, inner: &mut Inner) {
        log::info!("Someone at the device ended the sessions");
        for (_, viewer) in inner.viewers.drain() {
            (viewer.tell)(Told::Ended);
        }
        inner.controller = None;
        inner.stream = None;
        inner.relocks = false;
        self.listen(inner);
        self.platform.stop_stream();
        self.platform.lock_now();
        self.put_away(inner);
        self.keep(inner);
    }

    /// No phone is there, nor held for: the device is locked again and put to sleep if it was locked when the first
    /// came. Whether it was.
    fn put_away(&self, inner: &mut Inner) -> bool {
        inner.held = None;
        inner.mode = None;
        // Also when it says it is locked: asleep it says so while its settings still put the lock off.
        let relocks = std::mem::take(&mut inner.relocks);
        if relocks {
            log::info!("Locked the device again, as it was when the phone came");
            self.platform.sleep();
        }
        relocks
    }

    /// Keeps the device awake while a phone is there or it is held for one, and its own screen covered as `cover` says.
    fn keep(&self, inner: &mut Inner) {
        let held = inner.held.is_some();
        let kept = (held || !inner.viewers.is_empty(), cover(inner.mode, held, false));
        if inner.kept.replace(kept) != Some(kept) {
            self.platform.keep(kept.0, kept.1);
            self.covered.send_replace(kept.1 != Cover::Open);
        }
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The rate for the one stream every phone watches: the operating phone's, or while none operates, the slowest link's
/// bitrate at the frame rate the stream has. `None` without a phone.
fn wanted(inner: &Inner) -> Option<Rate> {
    if let Some(viewer) = inner.controller.and_then(|id| inner.viewers.get(&id)) {
        return Some(viewer.rate());
    }
    let slowest = inner.viewers.values().map(Viewer::rate).min_by_key(|rate| rate.bitrate)?;
    Some(Rate { fps: inner.stream.map_or(slowest.fps, |(_, running)| running.fps), ..slowest })
}

/// Whether the encoder should wait: a picture not made costs nothing, while one made and dropped takes a keyframe to go
/// on from. Only the operating phone's link holds it up; a watching one's pictures are dropped instead.
fn crowded(inner: &Inner) -> bool {
    inner.controller.and_then(|id| inner.viewers.get(&id)).is_some_and(|viewer| viewer.crowded)
}

/// A new encoder's first pictures come late without any link being at fault.
fn restarted(inner: &Inner) {
    inner.viewers.values().for_each(|viewer| viewer.bitrate.restarted());
}

/// Makes session `id` the operating one and tells the others; `quiet` is a session that hears so with `sessionReady`,
/// not now. The stream keeps its rate till the caller drives it.
fn hand_control(inner: &mut Inner, id: u64, quiet: Option<u64>) {
    if inner.controller == Some(id) {
        return;
    }
    inner.controller = Some(id);
    for (viewer, entry) in &inner.viewers {
        if Some(*viewer) != quiet {
            (entry.tell)(Told::Controller(controller_seen_by(inner, *viewer)));
        }
    }
}

fn controller_seen_by(inner: &Inner, id: u64) -> Controller {
    match inner.controller {
        None => Controller::Nobody {},
        Some(controller) if controller == id => Controller::You {},
        Some(controller) => Controller::Other {
            name: inner.viewers.get(&controller).map_or_else(|| "Another device".into(), |viewer| viewer.name.clone()),
        },
    }
}

#[cfg(test)]
mod tests {
    use pinnace_protocol::codec::Integer;

    use super::*;

    fn viewer(bitrate: u32, fps: u32) -> Viewer {
        Viewer::new("key".into(), "Phone".into(), Rate { bitrate, fps }, false, Box::new(|_| {}))
    }

    /// A quarter second of video that arrived later than the one before, over a link of `capacity`.
    fn late(queue_delay: i64, capacity: i64) -> ReceiverReport {
        ReceiverReport {
            bytes: Integer(400_000),
            milliseconds: Integer(250),
            queue_delay: Integer(queue_delay),
            capacity: Some(Integer(capacity)),
        }
    }

    #[test]
    fn the_operating_phone_sets_the_rate() {
        let mut inner = Inner::default();
        assert_eq!(wanted(&inner), None);
        inner.viewers.insert(1, viewer(3_000_000, 30));
        inner.viewers.insert(2, viewer(80_000_000, 60));
        inner.controller = Some(2);
        // Not the 80 Mbps it allows: a stream starts at 10 and climbs as the link shows room.
        assert_eq!(wanted(&inner), Some(Rate { bitrate: 10_000_000, fps: 60 }));
        inner.controller = Some(1);
        assert_eq!(wanted(&inner), Some(Rate { bitrate: 3_000_000, fps: 30 }));
    }

    #[test]
    fn without_an_operating_phone_the_slowest_link_sets_the_bitrate() {
        let mut inner = Inner::default();
        inner.viewers.insert(1, viewer(3_000_000, 30));
        inner.viewers.insert(2, viewer(80_000_000, 60));
        inner.stream = Some((VideoCodec::Hevc, Rate { bitrate: 10_000_000, fps: 60 }));
        assert_eq!(wanted(&inner), Some(Rate { bitrate: 3_000_000, fps: 60 }));
    }

    #[test]
    fn a_phone_gets_the_bitrate_it_asks_for() {
        let mut options = StreamOptions {
            max_bitrate: Integer(150_000_000),
            max_fps: Some(Integer(60)),
            frame_spread: Integer(1),
            fits_content: true,
            audio: true,
            porthole: None,
        };
        assert_eq!(Rate::of(&options).bitrate, 150_000_000);
        options.max_bitrate = Integer(3_000_000);
        assert_eq!(Rate::of(&options).bitrate, 3_000_000);
    }

    #[test]
    fn only_the_operating_phones_link_holds_the_encoder_up() {
        let mut inner = Inner::default();
        inner.viewers.insert(1, viewer(3_000_000, 30));
        inner.viewers.insert(2, Viewer { crowded: true, ..viewer(80_000_000, 60) });
        inner.controller = Some(1);
        assert!(!crowded(&inner));
        inner.controller = Some(2);
        assert!(crowded(&inner));
        inner.controller = None;
        assert!(!crowded(&inner));
    }

    #[test]
    fn a_queue_brings_the_rate_down() {
        let mut inner = Inner::default();
        inner.viewers.insert(1, viewer(80_000_000, 60));
        inner.controller = Some(1);
        // Past the second in which a new stream's reports don't count.
        std::thread::sleep(Duration::from_millis(1100));
        for delay in [50, 120, 220, 330] {
            inner.viewers[&1].bitrate.report(late(delay, 8_000_000), None);
        }
        assert!(wanted(&inner).is_some_and(|rate| rate.bitrate < 8_000_000 && rate.fps == 60));
    }
}
