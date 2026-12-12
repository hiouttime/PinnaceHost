//! What every session shares, as the Mac host's `HostModel` keeps it: the stage all phones watch, made at the first
//! one's shape, and the one phone operating the PC. The others watch: their input and launches are ignored, as two
//! phones operating at once would fight over the pointer and the window shown.
//!
//! The stage is a display of the phone's own shape (`vdisplay`) when SudoVDA is there, else the PC's own monitor. The
//! operating phone reshapes it when it turns. When the last session ends it is kept `SPARE_TIME` for the phone to come
//! back to, as after a dropped connection. While any phone is connected, and while the spare is kept, the PC doesn't
//! sleep or turn its displays off: a sleeping PC draws nothing to capture.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use pinnace_ffi::codec::{Controller, DisplaySize};
use windows::Win32::Foundation::{CloseHandle, HANDLE, POINT};
use windows::Win32::System::Power::{
    ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, PowerClearRequest, PowerCreateRequest, PowerRequestDisplayRequired,
    PowerRequestSystemRequired, PowerSetRequest, SetThreadExecutionState,
};
use windows::Win32::System::Threading::{POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, SetCursorPos};
use windows::core::PWSTR;

use crate::capture::{self, Stage};
use crate::vdisplay::VirtualDisplay;

/// How long the stage of the last session to end is kept for its phone to come back to.
const SPARE_TIME: Duration = Duration::from_secs(5);
/// How long the desktop gets to move the windows off a display before it goes.
const WINDOWS_GO_BACK: Duration = Duration::from_millis(800);

/// What the hub tells a session.
pub enum Told {
    /// The stage is `Stage` now. `resized` when its shape in points changed, which every phone hears as `display`.
    Stage { stage: Stage, resized: bool },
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

/// The display a session left, kept for its phone to come back to until `until`.
struct Spare {
    display: VirtualDisplay,
    points: DisplaySize,
    generation: u64,
}

#[derive(Default)]
struct Inner {
    viewers: HashMap<u64, Viewer>,
    /// Sessions whose phone went while the stage was being made for them, and whether it may come back.
    gone: HashMap<u64, bool>,
    controller: Option<u64>,
    /// The phone's own display the stage is, and the points it was made for.
    display: Option<VirtualDisplay>,
    points: Option<DisplaySize>,
    /// Which of the two displays (`VirtualDisplay::create`) it is.
    slot: usize,
    stage: Option<Stage>,
    /// A display being made anew in another shape, and the shape asked for since.
    resizing: bool,
    next_size: Option<DisplaySize>,
    spare: Option<Spare>,
    /// Counts the stages put by as spares, so a spare's release timer knows its own.
    generation: u64,
    awake: Option<Awake>,
    /// Where the pointer was when the first session began, to go back to when the last one ends.
    pointer_home: Option<POINT>,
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
                    let _ = tokio::task::spawn_blocking(move || hub.follow_display()).await;
                }
            });
        }
        hub
    }

    /// The devices showing the stage, by name, and whether each operates the PC, for the panel.
    pub fn viewers(&self) -> Vec<(String, bool)> {
        let inner = self.inner();
        let mut viewers: Vec<_> = inner
            .viewers
            .iter()
            .map(|(id, viewer)| (*id, viewer.name.clone(), inner.controller == Some(*id)))
            .collect();
        viewers.sort_by_key(|(id, ..)| *id);
        viewers.into_iter().map(|(_, name, controls)| (name, controls)).collect()
    }

    /// Whether a phone is connected, so remote access checks its mailbox less often.
    pub fn in_session(&self) -> bool {
        !self.inner().viewers.is_empty()
    }

    /// Whether the stage is a display of the phone's own, not the PC's monitor.
    pub fn has_display(&self) -> bool {
        self.inner().display.is_some()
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
        points: DisplaySize,
        fps: u32,
        operate: bool,
        tell: Tell,
    ) -> Result<Joined, String> {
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
            let made = tokio::task::spawn_blocking(move || hub.make_stage(spare, points, fps))
                .await
                .map_err(|error| error.to_string())?;
            let mut inner = self.inner();
            match made {
                Ok((stage, display)) => {
                    inner.stage = Some(stage);
                    inner.points = display.as_ref().map(|_| points);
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
        if let Some(spare) = inner.gone.remove(&id) {
            // Gone while the stage was made: it may be the only one, whose stage goes as the spare if it may come back.
            inner.viewers.insert(id, Viewer { key: key.to_owned(), name: name.to_owned(), tell });
            drop(inner);
            self.leave(id, spare);
            return Err("the phone went".into());
        }
        if inner.viewers.is_empty() {
            let mut point = POINT::default();
            // SAFETY: a plain query.
            inner.pointer_home = unsafe { GetCursorPos(&mut point) }.ok().map(|()| point);
        }
        inner.viewers.insert(id, Viewer { key: key.to_owned(), name: name.to_owned(), tell });
        if operate {
            Self::take_control_locked(&mut inner, id, Some(id));
        }
        let controller = Self::controller_seen_by(&inner, id);
        Ok(Joined { stage, controller })
    }

    /// The stage for a phone of `points`: the spare when it has that shape, else a display made for it, else the PC's
    /// own monitor. Slow: off the async threads.
    fn make_stage(&self, spare: Option<Spare>, points: DisplaySize, fps: u32) -> Result<(Stage, Option<VirtualDisplay>), String> {
        // A display replaced a moment ago still holds its slot.
        retire(&self.retiring, true);
        if let Some(Spare { mut display, points: spare_points, .. }) = spare {
            if spare_points == points {
                if let Some(stage) = display.settle() {
                    log::info!("The phone's display is back, {}x{}", stage.width, stage.height);
                    return Ok((stage, Some(display)));
                }
            }
            // Another shape: it goes before the new one comes, in its slot.
            drop(display);
        }
        match VirtualDisplay::create(points, fps, 0) {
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

    /// Session `id` ended: when it was the last, the pointer goes back where it was, and the stage is kept as the spare
    /// for a while when `spare` (a dropped connection may come back), removed at once otherwise. The PC may sleep again
    /// once no display is left.
    pub fn leave(self: &Arc<Self>, id: u64, spare: bool) {
        let mut inner = self.inner();
        if inner.viewers.remove(&id).is_none() {
            // A stage is being made, maybe for this session: it is turned away once it is.
            if self.making.try_lock().is_err() {
                inner.gone.insert(id, spare);
            }
            return;
        }
        if inner.controller == Some(id) {
            inner.controller = None;
            Self::announce(&inner);
        }
        if !inner.viewers.is_empty() {
            return;
        }
        inner.next_size = None;
        let stage = inner.stage.take();
        let points = inner.points.take();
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
        let (Some(display), Some(points)) = (inner.display.take(), points) else {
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
        inner.spare = Some(Spare { display, points, generation });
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

    /// Reshapes the stage to `points`, as the operating phone asks when it turns. Every session hears the new stage;
    /// the asking one hears `display` even when nothing changes.
    pub fn resize(self: &Arc<Self>, id: u64, points: DisplaySize, fps: u32) -> Option<Stage> {
        let mut inner = self.inner();
        if inner.controller != Some(id) || inner.display.is_none() {
            return inner.stage;
        }
        if inner.resizing {
            inner.next_size = Some(points);
            return None;
        }
        if inner.points == Some(points) {
            return inner.stage;
        }
        inner.resizing = true;
        let slot = (inner.slot + 1) % 2;
        drop(inner);
        let hub = Arc::clone(self);
        tokio::task::spawn_blocking(move || hub.reshape(points, fps, slot));
        None
    }

    fn reshape(self: Arc<Self>, points: DisplaySize, fps: u32, slot: usize) {
        if retire(&self.retiring, true) {
            self.follow_display();
        }
        let made = VirtualDisplay::create(points, fps, slot);
        let mut inner = self.inner();
        inner.resizing = false;
        match made {
            Ok(display) if inner.display.is_some() => {
                let stage = display.stage();
                log::info!("The phones' display is {}x{} now", stage.width, stage.height);
                inner.stage = Some(stage);
                inner.slot = slot;
                inner.points = Some(points);
                let old = inner.display.replace(display).expect("checked above");
                for viewer in inner.viewers.values() {
                    (viewer.tell)(Told::Stage { stage, resized: true });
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
            Ok(_) => {}
            Err(error) => {
                log::warn!("The phones' display stays as it is: {error}");
                if let Some(stage) = inner.stage {
                    for viewer in inner.viewers.values() {
                        (viewer.tell)(Told::Stage { stage, resized: true });
                    }
                }
            }
        }
        if let (Some(next), Some(controller)) = (inner.next_size.take(), inner.controller) {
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
        let Some(stage) = inner.stage else { return };
        let Some(display) = inner.display.as_mut() else { return };
        let Some(now) = display.settle() else { return };
        // The phone's launcher stands in for the PC's taskbar there, whose room the windows get.
        crate::taskbar::hide_on(now);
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
            (viewer.tell)(Told::Stage { stage: now, resized });
        }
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
