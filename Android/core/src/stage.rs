use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use pinnace_ffi::codec::{Controller, DisplayMode, StreamOptions, VideoCodec};
use pinnace_host_common::{Cover, cover};

use crate::platform::Platform;

/// How long the device stays as a phone whose connection dropped left it, for it to come back to.
const HOLD_TIME: Duration = Duration::from_secs(60);

/// How a session hears who operates the device, as that session sees it.
pub type Tell = Box<dyn Fn(Controller) + Send>;

/// The encoder's bits and frames a second, as a phone asks for them.
#[derive(Clone, Copy, PartialEq)]
pub struct Rate {
    bitrate: u32,
    fps: u32,
}

impl Rate {
    pub fn of(options: &StreamOptions) -> Self {
        Rate {
            bitrate: options.max_bitrate.0.clamp(1_000_000, 80_000_000) as u32,
            fps: options.max_fps.map_or(60, |fps| fps.0).clamp(1, 60) as u32,
        }
    }

    pub fn bitrate(&self) -> u32 {
        self.bitrate
    }
}

/// The device's screen and sound as every session shows them. The platform mirrors one display through one encoder, so
/// the first session starts the stream in a codec its phone decodes, later ones join that stream, and the last to leave
/// stops it; the sound is taken while any phone hears it. One session operates the device at a time, as on the other
/// hosts: its phone's input counts, and its stream options drive the encoder.
///
/// While the phones show the device other than as extended, its own screen is dark (`cover`): nobody at it sees what
/// they do. When the last phone's connection drops, the device stays as it left it, dark, for `HOLD_TIME` or until it
/// is locked, as someone at it pressing its power button does; the phone back meanwhile finds it as it was. While a
/// phone is there, or the device is held for one, it doesn't sleep. Once the last is gone, the device is locked again
/// if it was when the first came.
pub struct Stage {
    platform: Arc<Platform>,
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    viewers: HashMap<u64, Viewer>,
    controller: Option<u64>,
    /// The stream's codec and rate while it runs.
    stream: Option<(VideoCodec, Rate)>,
    /// Whether the platform takes the device's sound.
    hearing: bool,
    /// How the phones show the device, as the first asked and the operating one since; `None` once the last is gone.
    mode: Option<DisplayMode>,
    held: Option<Held>,
    /// Whether the device was locked when the first phone came.
    relocks: bool,
    /// Whether the platform keeps the device awake, and its screen dark.
    kept: (bool, bool),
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
    pub rate: Rate,
    /// Whether its phone hears the device's sound.
    pub hears: bool,
    pub tell: Tell,
}

/// What a session begins with.
pub struct Joined {
    pub codec: VideoCodec,
    pub controller: Controller,
}

impl Stage {
    pub fn new(platform: Arc<Platform>) -> Arc<Self> {
        let stage = Arc::new(Stage { platform, inner: Mutex::default() });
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
        let rate = viewer.rate;
        inner.viewers.insert(id, viewer);
        self.listen(&mut inner);
        if operate {
            hand_control(&mut inner, id, Some(id));
        }
        // Each join starts a new encoder, whose first picture is a keyframe: a keyframe asked of the running one came
        // seconds late on a still screen, and the joining phone waited that long for its first picture.
        let operating = inner.controller.and_then(|current| inner.viewers.get(&current)).map(|viewer| viewer.rate);
        let rate = operating.or(inner.stream.map(|(_, running)| running)).unwrap_or(rate);
        self.platform.start_stream(codec, rate.bitrate, rate.fps);
        inner.stream = Some((codec, rate));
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
                return;
            }
            self.put_away(&mut inner);
            return self.keep(&mut inner);
        }
        if inner.controller == Some(id) {
            inner.controller = None;
            for viewer in inner.viewers.values() {
                (viewer.tell)(Controller::Nobody {});
            }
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

    /// Keeps the rate session `id`'s phone asks for, which the stream runs at while that session operates, and whether
    /// it hears the sound.
    pub fn set_stream(&self, id: u64, rate: Rate, hears: bool) {
        let mut inner = self.inner();
        let Some(viewer) = inner.viewers.get_mut(&id) else { return };
        viewer.rate = rate;
        viewer.hears = hears;
        self.listen(&mut inner);
        if inner.controller == Some(id) {
            self.drive(&mut inner);
        }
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

    /// Runs the stream at the operating phone's rate: a new bitrate applies at once, a new frame rate needs a new
    /// encoder, which starts on a keyframe.
    fn drive(&self, inner: &mut Inner) {
        let operating = inner.controller.and_then(|id| inner.viewers.get(&id));
        let (Some(viewer), Some((codec, running))) = (operating, inner.stream) else { return };
        let rate = viewer.rate;
        if rate == running {
            return;
        }
        inner.stream = Some((codec, rate));
        if rate.fps != running.fps {
            return self.platform.start_stream(codec, rate.bitrate, rate.fps);
        }
        self.platform.set_bitrate(rate.bitrate);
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

    /// No phone is there, nor held for: the device is locked again if it was when the first came, which puts it to
    /// sleep. Whether it was.
    fn put_away(&self, inner: &mut Inner) -> bool {
        inner.held = None;
        inner.mode = None;
        let relocks = std::mem::take(&mut inner.relocks) && !self.platform.locked();
        if relocks {
            log::info!("Locked the device again, as it was when the phone came");
            self.platform.sleep();
        }
        relocks
    }

    /// Keeps the device awake while a phone is there or it is held for one, its own screen dark while `cover` says.
    /// Only the panel goes dark, so it looks the same waiting.
    fn keep(&self, inner: &mut Inner) {
        let awake = !inner.viewers.is_empty() || inner.held.is_some();
        let dark = cover(inner.mode, inner.held.is_some(), false) != Cover::Open;
        if (awake, dark) != inner.kept {
            inner.kept = (awake, dark);
            self.platform.keep(awake, dark);
        }
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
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
            (entry.tell)(controller_seen_by(inner, *viewer));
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
