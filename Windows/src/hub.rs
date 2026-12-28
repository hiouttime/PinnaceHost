//! What every session shares, as the Mac host's `HostModel` keeps it: the stage all phones watch, made at the first
//! one's shape, and the one phone operating the PC. The others watch: their input and launches are ignored, as two
//! phones operating at once would fight over the pointer and the window shown.
//!
//! The stage is a display of the phone's own shape (`vdisplay`), which the operating phone reshapes when it turns. When
//! SudoVDA makes none, it is the PC's own monitor: fixed, so phones show it as full screen and can't reshape it. When
//! the last session ends the display is kept `SPARE_TIME` for the phone to come back to, as after a dropped connection.
//! While any phone is connected, and while the spare is kept, the PC doesn't sleep or turn its displays off: a sleeping
//! PC draws nothing to capture.
//!
//! While the stage is a display of the phone's own, the PC's own monitors are covered (`cover`), unless the phone shows
//! it as extended: nobody at the PC sees what the phone does there. When the connection drops, the stage stays as it
//! is, covered, for `HOLD_TIME` or until someone uses the PC itself; the phone that comes back meanwhile finds it as it
//! was. The PC is locked again when the last phone is gone, if it was locked when the first came.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use pinnace_protocol::codec::{Controller, DisplayMode, DisplayRequest, DisplaySize};
use windows::Win32::Foundation::{CloseHandle, HANDLE, POINT};
use windows::Win32::System::Shutdown::LockWorkStation;
use windows::Win32::System::Power::{
    ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, PowerClearRequest, PowerCreateRequest, PowerRequestDisplayRequired,
    PowerRequestSystemRequired, PowerSetRequest, SetThreadExecutionState,
};
use windows::Win32::System::Threading::{POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, SetCursorPos};
use windows::core::PWSTR;

use crate::capture::{self, Stage};
use crate::system::{last_input, screen_locked};
use crate::vdisplay::{VirtualDisplay, pixels_per_point};

/// How long the stage of the last session to end is kept for its phone to come back to.
const SPARE_TIME: Duration = Duration::from_secs(5);
/// How long the desktop gets to move the windows off a display before it goes.
const WINDOWS_GO_BACK: Duration = Duration::from_millis(800);
/// How long the stage of a phone whose connection dropped is held for it.
const HOLD_TIME: Duration = Duration::from_secs(60);
/// How long the PC's monitors stay covered for the lock screen to come once the PC is locked again.
const RELOCK_TIME: Duration = Duration::from_secs(2);

/// What the hub tells a session.
pub enum Told {
    /// The stage is `Stage` now, shown as `mode`. `resized` when its shape in points changed, which every phone hears
    /// as `display`.
    Stage { stage: Stage, mode: DisplayMode, resized: bool },
    /// Who operates the PC, as this session sees it.
    Controller(Controller),
    /// Text was copied on the PC, for the operating session's phone.
    Pasteboard(String),
}

/// How a session hears from the hub.
pub type Tell = Box<dyn Fn(Told) + Send + Sync>;

struct Viewer {
    key: String,
    name: String,
    tell: Tell,
}

/// The stage held for the phone of `key` until `until`, or until the PC has input after `input`.
struct Held {
    key: String,
    until: Instant,
    input: u32,
}

/// The display a session left, kept for its phone to come back to until `until`.
struct Spare {
    display: VirtualDisplay,
    shape: (DisplaySize, u32),
    generation: u64,
}

#[derive(Default)]
struct Inner {
    viewers: HashMap<u64, Viewer>,
    /// Sessions whose phone went while the stage was being made for them, and whether it may come back.
    gone: HashMap<u64, bool>,
    controller: Option<u64>,
    /// The phone's own display the stage is, and the points and pixels a point it was made for. None when the stage is
    /// the PC's own monitor.
    display: Option<VirtualDisplay>,
    shape: Option<(DisplaySize, u32)>,
    /// Which of the two displays (`VirtualDisplay::create`) it is.
    slot: usize,
    stage: Option<Stage>,
    /// How the phones show the stage, as the operating one asked: there whenever the stage is.
    mode: Option<DisplayMode>,
    /// A display being made anew in another shape, and the display asked for since.
    resizing: bool,
    next: Option<DisplayRequest>,
    spare: Option<Spare>,
    /// Counts the stages put by as spares, so a spare's release timer knows its own.
    generation: u64,
    awake: Option<Awake>,
    /// Where the pointer was when the first session began, to go back to when the last one ends.
    pointer_home: Option<POINT>,
    held: Option<Held>,
    /// Whether the PC was locked when the first session began, to lock it again when the last one ends; and until when
    /// its monitors stay covered for the lock screen to come.
    relocks: bool,
    relocking: Option<Instant>,
}

pub struct Hub {
    inner: Mutex<Inner>,
    /// Held while a stage is made, so sessions beginning together all show the one made.
    making: tokio::sync::Mutex<()>,
    /// The display just replaced, and when it goes: the next one made in its slot waits for it, since the driver hands
    /// back the display it has for a slot rather than making another.
    retiring: Arc<Mutex<Option<(VirtualDisplay, Instant)>>>,
}

/// What a session begins with.
pub struct Joined {
    pub stage: Stage,
    /// Whether the stage is the PC's own monitor.
    pub fixed: bool,
    pub mode: DisplayMode,
    pub controller: Controller,
}

impl Hub {
    pub fn new() -> Arc<Hub> {
        let hub = Arc::new(Hub { inner: Mutex::default(), making: tokio::sync::Mutex::new(()), retiring: Arc::default() });
        // Windows moves and reshapes the phone's display when another display comes or goes; the stage follows.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let weak = Arc::downgrade(&hub);
            runtime.spawn(async move {
                let mut ticks = tokio::time::interval(Duration::from_secs(1));
                loop {
                    ticks.tick().await;
                    let Some(hub) = weak.upgrade() else { return };
                    let _ = tokio::task::spawn_blocking(move || {
                        hub.follow_hold();
                        hub.follow_display();
                    })
                    .await;
                }
            });
        }
        crate::cover::start(Arc::downgrade(&hub));
        hub
    }

    /// Whether restarting the host would cut off a phone other than the one with `except` (any phone, for none): one
    /// watching, one whose stage is held for it, a stage being made for one, or, for none, the stage kept for one whose
    /// connection dropped.
    pub fn busy(&self, except: Option<&str>) -> bool {
        let inner = self.inner();
        inner.viewers.values().any(|viewer| except != Some(viewer.key.as_str()))
            || inner.held.as_ref().is_some_and(|held| except != Some(held.key.as_str()))
            || (except.is_none() && inner.spare.is_some())
            || self.making.try_lock().is_err()
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Shows session `id` the stage, making it first, or taking back the spare. With `operate`, the session operates
    /// the PC from now on, and the one that did watches. `Err` when there is no screen to show, or the phone went.
    pub async fn join(
        self: &Arc<Self>,
        id: u64,
        key: &str,
        name: &str,
        request: DisplayRequest,
        fps: u32,
        operate: bool,
        tell: Tell,
    ) -> Result<Joined, String> {
        if self.inner().held.as_ref().is_some_and(|held| held.key != key) {
            self.end_hold("another phone came");
        }
        {
            let mut inner = self.inner();
            if inner.awake.is_none() {
                inner.awake = Awake::new();
            }
        }
        let _making = self.making.lock().await;
        if self.inner().stage.is_none() {
            let spare = self.inner().spare.take();
            let hub = Arc::clone(self);
            let shape = (request.size, pixels_per_point(request.scale));
            let made = tokio::task::spawn_blocking(move || hub.make_stage(spare, shape, fps))
                .await
                .map_err(|error| error.to_string())?;
            let mut inner = self.inner();
            match made {
                Ok((stage, display)) => {
                    inner.stage = Some(stage);
                    inner.mode = Some(if display.is_some() { request.mode } else { DisplayMode::FullScreen });
                    inner.shape = display.as_ref().map(|_| shape);
                    inner.display = display;
                }
                Err(error) => {
                    if inner.viewers.is_empty() {
                        inner.awake = None;
                    }
                    return Err(error);
                }
            }
        }
        let mut inner = self.inner();
        let stage = inner.stage.expect("made above");
        // The first phone, unless it is the one the stage was held for, back.
        if inner.viewers.is_empty() && inner.held.take().is_none() {
            let mut point = POINT::default();
            // SAFETY: a plain query.
            inner.pointer_home = unsafe { GetCursorPos(&mut point) }.ok().map(|()| point);
            inner.relocks = screen_locked() || inner.relocking.is_some_and(|until| Instant::now() < until);
        }
        if let Some(spare) = inner.gone.remove(&id) {
            // Gone while the stage was made: it may be the only one, whose stage is held if it may come back.
            inner.viewers.insert(id, Viewer { key: key.to_owned(), name: name.to_owned(), tell });
            drop(inner);
            self.leave(id, spare);
            return Err("the phone went".into());
        }
        inner.viewers.insert(id, Viewer { key: key.to_owned(), name: name.to_owned(), tell });
        if operate {
            Self::take_control_locked(&mut inner, id, Some(id));
        }
        let controller = Self::controller_seen_by(&inner, id);
        let mode = inner.mode.expect("set with the stage");
        Ok(Joined { stage, fixed: inner.display.is_none(), mode, controller })
    }

    /// The stage for a phone of `shape`, its points and pixels a point: the spare when it has that shape, else a display
    /// made for it, else the PC's own monitor. Slow: off the async threads.
    fn make_stage(
        &self,
        spare: Option<Spare>,
        shape: (DisplaySize, u32),
        fps: u32,
    ) -> Result<(Stage, Option<VirtualDisplay>), String> {
        // A display replaced a moment ago still holds its slot.
        retire(&self.retiring, true);
        if let Some(Spare { mut display, shape: spare_shape, .. }) = spare {
            if spare_shape == shape {
                if let Some(stage) = display.settle() {
                    log::info!("The phone's display is back, {}x{}", stage.width, stage.height);
                    return Ok((stage, Some(display)));
                }
            }
            // Another shape: it goes before the new one comes, in its slot.
            drop(display);
        }
        match VirtualDisplay::create(shape.0, shape.1, fps, 0) {
            Ok(display) => {
                self.inner().slot = 0;
                Ok((display.stage(), Some(display)))
            }
            Err(error) => {
                log::warn!("The phones see the PC's own monitor: {error}");
                capture::primary_stage().map(|stage| (stage, None)).map_err(|error| error.to_string())
            }
        }
    }

    /// Session `id` ended. When it was the last and `spare` (a dropped connection may come back), its stage is held for
    /// its phone; else it is put away.
    pub fn leave(self: &Arc<Self>, id: u64, spare: bool) {
        let mut inner = self.inner();
        let Some(viewer) = inner.viewers.remove(&id) else {
            // A stage is being made, maybe for this session: it is turned away once it is.
            if self.making.try_lock().is_err() {
                inner.gone.insert(id, spare);
            }
            return;
        };
        if inner.controller == Some(id) {
            inner.controller = None;
            Self::announce(&inner);
        }
        if !inner.viewers.is_empty() {
            return;
        }
        // A locked PC has nobody at it to keep out.
        if spare && !screen_locked() {
            log::info!("The phone went; its stage is held for it");
            inner.held = Some(Held { key: viewer.key, until: Instant::now() + HOLD_TIME, input: last_input() });
            return;
        }
        drop(inner);
        self.put_stage_away(spare);
    }

    /// Ends the hold on the stage when someone uses the PC itself, when its time is up, or when the PC is locked.
    fn follow_hold(self: &Arc<Self>) {
        let inner = self.inner();
        let Some(held) = inner.held.as_ref() else { return };
        let why = if last_input() != held.input {
            "the PC is in use"
        } else if Instant::now() >= held.until {
            "the phone didn't come back"
        } else if screen_locked() {
            "the PC is locked"
        } else {
            return;
        };
        drop(inner);
        self.end_hold(why);
    }

    fn end_hold(self: &Arc<Self>, why: &str) {
        if self.inner().held.take().is_none() {
            return;
        }
        log::info!("The stage isn't held anymore: {why}");
        self.put_stage_away(true);
    }

    /// No phone is left: the pointer goes back where it was, the PC is locked again if it was when the first came, and
    /// the stage is kept as the spare for a while when `spare`, removed at once otherwise. The PC may sleep again once
    /// no display is left.
    fn put_stage_away(self: &Arc<Self>, spare: bool) {
        let mut inner = self.inner();
        inner.next = None;
        inner.mode = None;
        let stage = inner.stage.take();
        let shape = inner.shape.take();
        if let (Some(home), Some(stage)) = (inner.pointer_home.take(), stage) {
            let mut point = POINT::default();
            // SAFETY: plain calls.
            unsafe {
                if GetCursorPos(&mut point).is_ok()
                    && point.x >= stage.left
                    && point.x < stage.left + stage.width as i32
                    && point.y >= stage.top
                    && point.y < stage.top + stage.height as i32
                {
                    let _ = SetCursorPos(home.x, home.y);
                }
            }
        }
        if std::mem::take(&mut inner.relocks) && !screen_locked() {
            // SAFETY: a plain call.
            match unsafe { LockWorkStation() } {
                Ok(()) => {
                    log::info!("Locked the PC again, as it was when the phone came");
                    inner.relocking = Some(Instant::now() + RELOCK_TIME);
                }
                Err(error) => log::warn!("The PC stays unlocked: {error}"),
            }
        }
        let (Some(display), Some(shape)) = (inner.display.take(), shape) else {
            inner.awake = None;
            return;
        };
        if !spare {
            inner.awake = None;
            drop(inner);
            drop(display);
            log::info!("The phone left; its display is gone");
            return;
        }
        inner.generation += 1;
        let generation = inner.generation;
        inner.spare = Some(Spare { display, shape, generation });
        drop(inner);
        let hub = Arc::clone(self);
        std::thread::spawn(move || {
            std::thread::sleep(SPARE_TIME);
            let mut inner = hub.inner();
            if inner.spare.as_ref().is_some_and(|spare| spare.generation == generation) {
                let spare = inner.spare.take();
                if inner.viewers.is_empty() && inner.stage.is_none() {
                    inner.awake = None;
                }
                drop(inner);
                drop(spare);
                log::info!("The phone didn't come back; its display is gone");
            }
        });
    }

    /// Makes session `id` the one operating the PC, and tells every session.
    /// Text copied on the PC goes to the operating phone, and no other.
    pub fn copied(&self, text: String) {
        let inner = self.inner();
        if let Some(viewer) = inner.controller.and_then(|id| inner.viewers.get(&id)) {
            (viewer.tell)(Told::Pasteboard(text));
        }
    }

    pub fn take_control(&self, id: u64) {
        let mut inner = self.inner();
        if inner.viewers.contains_key(&id) {
            Self::take_control_locked(&mut inner, id, None);
        }
    }

    /// `quiet` is a session that hears who operates with `sessionReady`, not now.
    fn take_control_locked(inner: &mut Inner, id: u64, quiet: Option<u64>) {
        if inner.controller == Some(id) {
            return;
        }
        inner.controller = Some(id);
        for (viewer, entry) in &inner.viewers {
            if Some(*viewer) != quiet {
                (entry.tell)(Told::Controller(Self::controller_seen_by(inner, *viewer)));
            }
        }
    }

    fn announce(inner: &Inner) {
        for (viewer, entry) in &inner.viewers {
            (entry.tell)(Told::Controller(Self::controller_seen_by(inner, *viewer)));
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

    /// The device operating the PC, for `hello`: `None` when none does, or it is the device of `key` itself, as after a
    /// dropped connection.
    pub fn operating_name(&self, key: &str) -> Option<String> {
        let inner = self.inner();
        let viewer = inner.viewers.get(&inner.controller?)?;
        (viewer.key != key).then(|| viewer.name.clone())
    }

    /// Shows the stage as `request` asks, as the operating phone does when it turns or changes how it shows the PC; the
    /// PC's own monitor stays as it is. Every session hears the new stage; the asking one hears `display` even when
    /// nothing changes.
    pub fn resize(self: &Arc<Self>, id: u64, request: DisplayRequest, fps: u32) -> Option<Stage> {
        let mut inner = self.inner();
        if inner.controller != Some(id) || inner.display.is_none() {
            return inner.stage;
        }
        if inner.resizing {
            inner.next = Some(request);
            return None;
        }
        if let (Some(stage), false) = (inner.stage, inner.mode == Some(request.mode)) {
            log::info!("The phones show the stage {:?} now", request.mode);
            inner.mode = Some(request.mode);
            for viewer in inner.viewers.values() {
                (viewer.tell)(Told::Stage { stage, mode: request.mode, resized: false });
            }
        }
        let shape = (request.size, pixels_per_point(request.scale));
        if inner.shape == Some(shape) {
            return inner.stage;
        }
        inner.resizing = true;
        let slot = (inner.slot + 1) % 2;
        drop(inner);
        let hub = Arc::clone(self);
        tokio::task::spawn_blocking(move || hub.reshape(shape, fps, slot));
        None
    }

    fn reshape(self: Arc<Self>, shape: (DisplaySize, u32), fps: u32, slot: usize) {
        if retire(&self.retiring, true) {
            self.follow_display();
        }
        let made = VirtualDisplay::create(shape.0, shape.1, fps, slot);
        let mut inner = self.inner();
        inner.resizing = false;
        let mode = inner.mode;
        match (made, mode) {
            (Ok(display), Some(mode)) if inner.display.is_some() => {
                let stage = display.stage();
                log::info!("The phones' display is {}x{} now", stage.width, stage.height);
                inner.stage = Some(stage);
                inner.slot = slot;
                inner.shape = Some(shape);
                let old = inner.display.replace(display).expect("checked above");
                for viewer in inner.viewers.values() {
                    (viewer.tell)(Told::Stage { stage, mode, resized: true });
                }
                *self.retiring.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) =
                    Some((old, Instant::now() + WINDOWS_GO_BACK));
                let hub = Arc::clone(&self);
                std::thread::spawn(move || {
                    if retire(&hub.retiring, true) {
                        // Windows closes the gap the old display leaves, moving and reshaping the new one.
                        hub.follow_display();
                    }
                });
            }
            (Err(error), Some(mode)) => {
                log::warn!("The phones' display stays as it is: {error}");
                if let Some(stage) = inner.stage {
                    for viewer in inner.viewers.values() {
                        (viewer.tell)(Told::Stage { stage, mode, resized: true });
                    }
                }
            }
            // The phones went while it was made.
            _ => {}
        }
        if let (Some(next), Some(controller)) = (inner.next.take(), inner.controller) {
            drop(inner);
            let _ = self.resize(controller, next, fps);
        }
    }

    /// Follows the phones' display when Windows moved or reshaped it, as it does when another display comes or goes.
    /// Slow when it has to put the display back: off the async threads.
    fn follow_display(&self) {
        let mut inner = self.inner();
        if inner.resizing || inner.viewers.is_empty() {
            return;
        }
        let (Some(stage), Some(mode)) = (inner.stage, inner.mode) else { return };
        let Some(display) = inner.display.as_mut() else { return };
        let Some(now) = display.settle() else { return };
        // The phone's launcher stands in for the PC's taskbar on a window shown there, whose room the window gets.
        match mode {
            DisplayMode::Windowed => crate::taskbar::hide_on(now),
            _ => crate::taskbar::show_on(now),
        }
        if now == stage {
            return;
        }
        log::info!(
            "The phones' display moved from {},{} {}x{} to {},{} {}x{}",
            stage.left,
            stage.top,
            stage.width,
            stage.height,
            now.left,
            now.top,
            now.width,
            now.height
        );
        inner.stage = Some(now);
        let resized = now.points() != stage.points();
        for viewer in inner.viewers.values() {
            (viewer.tell)(Told::Stage { stage: now, mode, resized });
        }
    }

    /// Whether the PC's own monitors are covered, and whether as waiting for the phone whose stage is held. `None` when
    /// they aren't.
    pub fn cover(&self) -> Option<bool> {
        let inner = self.inner();
        if inner.relocking.is_some_and(|until| Instant::now() < until) && !screen_locked() {
            return Some(false);
        }
        (inner.display.is_some() && inner.mode != Some(DisplayMode::Extended)).then_some(inner.held.is_some())
    }
}

/// Removes the display that `retiring` holds, once its time is up when `wait`, now otherwise. Whether there was one.
fn retire(retiring: &Mutex<Option<(VirtualDisplay, Instant)>>, wait: bool) -> bool {
    let mut held = retiring.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some((_, until)) = held.as_ref() else { return false };
    if wait {
        std::thread::sleep(until.saturating_duration_since(Instant::now()));
    }
    held.take();
    true
}

/// Keeps the PC awake and its displays on, from `new` until dropped.
struct Awake(HANDLE);

// SAFETY: a power request handle may be used and closed from any thread.
unsafe impl Send for Awake {}

impl Awake {
    fn new() -> Option<Awake> {
        let mut reason: Vec<u16> = "A phone is showing this PC with Pinnace".encode_utf16().chain(Some(0)).collect();
        let context = REASON_CONTEXT {
            Version: 0,
            Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
            Reason: REASON_CONTEXT_0 { SimpleReasonString: PWSTR(reason.as_mut_ptr()) },
        };
        // SAFETY: `context` and its string live for the call; the handle is closed in `drop`.
        unsafe {
            // A display already off comes back on, as if someone touched the PC.
            SetThreadExecutionState(ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED);
            let request = PowerCreateRequest(&context)
                .map_err(|error| log::warn!("The PC may sleep while phones show it: {error}"))
                .ok()?;
            let _ = PowerSetRequest(request, PowerRequestDisplayRequired);
            let _ = PowerSetRequest(request, PowerRequestSystemRequired);
            log::info!("Keeping the PC awake while phones show it");
            Some(Awake(request))
        }
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        // SAFETY: the request `new` made, cleared and closed once.
        unsafe {
            let _ = PowerClearRequest(self.0, PowerRequestDisplayRequired);
            let _ = PowerClearRequest(self.0, PowerRequestSystemRequired);
            let _ = CloseHandle(self.0);
        }
        log::info!("The PC may sleep again");
    }
}
