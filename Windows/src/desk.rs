//! The PC's desktop as one session's phone works it, on a thread of its own with COM, as the Mac host's
//! `FrontAppFeed` and `StageWindows` follow the Mac: the front app's menu bar, pushed when another app comes forward;
//! the text input focus is in, so the phone brings up its keyboard; whether the screen is locked; and windows opened,
//! brought forward and closed from the launcher.
//!
//! The stage is the phone's own display (`vdisplay`) when it has one, else the PC's monitor. A window shown on the
//! phone is moved onto the stage: maximized there when the phone shows that one window, at its own size in the middle
//! on a desktop of the phone's own. One brought over from another monitor goes back where it was when the session
//! ends, as the Mac host's `WindowPlacement` does.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use pinnace_protocol::codec::{CgRect, ControlResponse, DisplayMode, Failure, Integer, MacUser, MenuBar, MenuSource, TextInputState, WireRect};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CAPTION_BUTTON_BOUNDS, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, MONITOR_DEFAULTTONEAREST, MonitorFromPoint, MonitorFromWindow,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize, SAFEARRAY,
};
use windows::Win32::System::Ole::{SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetLBound, SafeArrayGetUBound, SafeArrayUnaccessData};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationTextPattern2, IUIAutomationValuePattern,
    TextUnit_Character, UIA_DocumentControlTypeId, UIA_EditControlTypeId, UIA_PaneControlTypeId, UIA_TextPattern2Id,
    UIA_ValuePatternId, UIA_WindowControlTypeId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, GA_ROOTOWNER, GUITHREADINFO, GWL_STYLE, GetAncestor, GetForegroundWindow, GetGUIThreadInfo,
    GetWindowLongW, GetWindowPlacement, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, IsZoomed,
    PostMessageW, SC_CLOSE, SW_MAXIMIZE, SW_RESTORE, SW_SHOW, SW_SHOWMAXIMIZED, SW_SHOWNA,
    SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetForegroundWindow, SetWindowPlacement, SetWindowPos, ShowWindow,
    WINDOWPLACEMENT, WM_SYSCOMMAND, WS_MAXIMIZEBOX,
};
use windows::core::BOOL;

use crate::capture::Stage;
use crate::launcher;
use crate::menus;

/// How often the desktop is looked at: the front app, focus, the window on the phone.
const POLL: Duration = Duration::from_millis(150);
/// How long an app gets to open a window after `openApp`.
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a window gets to close after `closeWindow`, as on the Mac.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
/// How long after the phone's own touch or key another window coming forward is taken to be the phone's doing, and
/// comes onto the stage: one coming forward otherwise is the PC's own user's, and stays where it is.
const FOLLOWS_INPUT: Duration = Duration::from_secs(3);

pub enum Request {
    FetchMenuBar,
    FetchMenu { pid: i32, index: usize },
    PressMenuItem { pid: i32, path: Vec<usize> },
    LeaveTextInput,
    OpenApp(String),
    ShowWindow(u32),
    CloseWindow(Option<u32>),
    /// The phone pressed a button: a press into an input the phone left takes it back in.
    Clicked,
    /// The phone touched, pressed a key or typed: a window coming forward soon after is its doing.
    Acted,
    /// This session operates the PC now, or no longer.
    Controlling(bool),
    /// The stage is another display now, as when the phone turned, or is shown another way: the windows moved onto the
    /// old one move over.
    Restage(Stage, DisplayMode),
}

/// One session's desktop thread, which ends when this is dropped.
pub struct Desk {
    requests: mpsc::Sender<Request>,
    shows_window: Arc<AtomicBool>,
}

impl Desk {
    /// `send` takes what the desktop tells the phone; `user` is whose password unlocks the PC.
    pub fn start(
        stage: Stage,
        mode: DisplayMode,
        controlling: bool,
        user: MacUser,
        send: Box<dyn Fn(ControlResponse) + Send>,
    ) -> Desk {
        let (requests, received) = mpsc::channel();
        let shows_window = Arc::new(AtomicBool::new(false));
        let shown = Arc::clone(&shows_window);
        std::thread::Builder::new()
            .name("pinnace-desk".into())
            .spawn(move || {
                // SAFETY: COM for this thread, undone when it ends, after every object of it is gone.
                let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
                let mut worker = Worker::new(stage, mode, controlling, user, send);
                worker.shows_window = shown;
                worker.run(&received);
                // Its COM objects go before COM does.
                drop(worker);
                if com {
                    // SAFETY: as above.
                    unsafe { CoUninitialize() };
                }
            })
            .expect("a thread for the desktop");
        Desk { requests, shows_window }
    }

    /// Whether the stage shows a window the phone put there, as `controller` tells.
    pub fn shows_window(&self) -> bool {
        self.shows_window.load(Ordering::Relaxed)
    }

    pub fn request(&self, request: Request) {
        let _ = self.requests.send(request);
    }
}

struct Worker {
    stage: Stage,
    mode: DisplayMode,
    controlling: bool,
    user: MacUser,
    send: Box<dyn Fn(ControlResponse) + Send>,
    automation: Option<IUIAutomation>,
    /// The front app's process, whose menu bar the phone was told.
    front_pid: Option<u32>,
    /// The text input focus was in at the last look.
    input: Option<IUIAutomationElement>,
    /// What the phone was last told of it.
    told: Option<TextInputState>,
    /// The phone left `input` (`leaveTextInput`): it hears of it again once focus moves, or the phone presses.
    dismissed: bool,
    /// The window the phone opened or brought forward, which it hears of when it closes.
    placed: Option<isize>,
    /// The windows brought onto the stage from another monitor, with where they were, to put back at the end.
    moved: Vec<(isize, WINDOWPLACEMENT)>,
    /// The windows shown before `placed`, still on the stage behind it: the last of them comes forward when it closes.
    kept: Vec<isize>,
    /// When the phone last touched or typed.
    acted: Option<Instant>,
    /// Where the shown window's caption buttons are, as the phone was last told.
    buttons: Option<Option<CgRect>>,
    shows_window: Arc<AtomicBool>,
    locked: bool,
    last_lock_check: Instant,
}

impl Worker {
    fn new(
        stage: Stage,
        mode: DisplayMode,
        controlling: bool,
        user: MacUser,
        send: Box<dyn Fn(ControlResponse) + Send>,
    ) -> Self {
        // SAFETY: a COM call on this thread's apartment.
        let automation = unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
            .map_err(|error| log::error!("UI Automation won't start, so no menus or text focus: {error}"))
            .ok();
        Worker {
            stage,
            mode,
            controlling,
            user,
            send,
            automation,
            front_pid: None,
            input: None,
            told: None,
            dismissed: false,
            placed: None,
            moved: Vec::new(),
            kept: Vec::new(),
            acted: None,
            buttons: None,
            shows_window: Arc::default(),
            locked: crate::system::screen_locked(),
            last_lock_check: Instant::now(),
        }
    }

    fn run(&mut self, requests: &mpsc::Receiver<Request>) {
        let mut last_poll = Instant::now() - POLL;
        loop {
            match requests.recv_timeout(POLL.saturating_sub(last_poll.elapsed())) {
                Ok(request) => self.handle(request),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return self.put_windows_back(),
            }
            if last_poll.elapsed() >= POLL {
                last_poll = Instant::now();
                self.poll();
            }
        }
    }

    fn handle(&mut self, request: Request) {
        // A Mac host takes these from the operating phone only.
        let operates = matches!(
            request,
            Request::PressMenuItem { .. }
                // Reading a menu opens it on the PC's screen, for a drawn one, and tells its app it opens.
                | Request::FetchMenu { .. }
                | Request::LeaveTextInput
                | Request::OpenApp(_)
                | Request::ShowWindow(_)
                | Request::CloseWindow(_)
        );
        if operates && !self.controlling {
            return;
        }
        match request {
            Request::FetchMenuBar => {
                if let Some(front) = front_window() {
                    self.front_pid = Some(launcher::window_app(front).0);
                    let bar = self.menu_bar(front);
                    (self.send)(ControlResponse::MenuBar(bar));
                }
            }
            Request::FetchMenu { pid, index } => {
                let response = match self.app_window(pid) {
                    None => ControlResponse::MenuFailed { failure: Failure::Changed {} },
                    Some(window) => match menus::find(self.automation.as_ref(), window) {
                        None => ControlResponse::MenuFailed { failure: Failure::NoMenuBar {} },
                        Some(bar) => match menus::items(self.automation.as_ref(), &bar, index) {
                            Ok(items) => {
                                let source = MenuSource::Bar { pid, index: Integer(index as i64) };
                                ControlResponse::Menu { source, items }
                            }
                            Err(failure) => ControlResponse::MenuFailed { failure },
                        },
                    },
                };
                (self.send)(response);
            }
            Request::PressMenuItem { pid, path } => {
                let failure = match self.app_window(pid) {
                    None => Some(Failure::Changed {}),
                    Some(window) => match menus::find(self.automation.as_ref(), window) {
                        None => Some(Failure::NoMenuBar {}),
                        Some(bar) => menus::press(self.automation.as_ref(), &bar, &path).err(),
                    },
                };
                // A press answers only when it fails.
                if let Some(failure) = failure {
                    (self.send)(ControlResponse::MenuFailed { failure });
                }
            }
            Request::LeaveTextInput => {
                if let Some(input) = self.input.clone() {
                    self.dismissed = true;
                    self.leave_input(&input);
                }
            }
            Request::Clicked => {
                self.dismissed = false;
                self.acted = Some(Instant::now());
            }
            Request::Acted => self.acted = Some(Instant::now()),
            Request::Controlling(controlling) => {
                self.controlling = controlling;
                self.told = None;
                self.input = None;
                self.buttons = None;
            }
            Request::OpenApp(path) => self.open(&path),
            Request::Restage(stage, mode) => self.restage(stage, mode),
            Request::ShowWindow(id) => {
                let response = match self.show(HWND(id as usize as *mut _)) {
                    Ok(()) => ControlResponse::Launched {},
                    Err(failure) => ControlResponse::LaunchFailed { failure },
                };
                (self.send)(response);
            }
            Request::CloseWindow(Some(id)) => {
                let window = HWND(id as usize as *mut _);
                let response = if close(window, true) {
                    ControlResponse::Launcher { contents: launcher::contents(self.stage.scale) }
                } else {
                    ControlResponse::CloseFailed { failure: Failure::StillOpen {} }
                };
                (self.send)(response);
            }
            Request::CloseWindow(None) => {
                // The window shown on the stage, as its close button does; nothing answers. Without one, the window in
                // front when it is on the stage, never one on the PC's own monitor.
                let placed = self.placed.map(|placed| HWND(placed as *mut _));
                // SAFETY: a plain query on a window that may be gone.
                let shown = placed.filter(|window| unsafe { IsWindow(Some(*window)).as_bool() });
                let window = shown.or_else(|| {
                    front_window().filter(|window| launcher::is_app_window(*window) && self.is_on_stage(*window))
                });
                if let Some(window) = window {
                    close(window, false);
                }
            }
        }
    }

    // MARK: Looking

    fn poll(&mut self) {
        self.follow_front_app();
        if self.controlling {
            self.follow_front_window();
            self.follow_focus();
            self.follow_placed();
            self.tell_buttons();
        }
        if self.last_lock_check.elapsed() >= Duration::from_secs(1) {
            self.last_lock_check = Instant::now();
            let locked = crate::system::screen_locked();
            if locked != self.locked {
                self.locked = locked;
                log::info!("The PC's screen {}", if locked { "locked" } else { "unlocked" });
                (self.send)(ControlResponse::ScreenLock { user: locked.then(|| self.user.clone()) });
            }
        }
    }

    /// Another app came forward: the phone hears its menu bar.
    fn follow_front_app(&mut self) {
        let Some(front) = front_window() else { return };
        let (pid, path) = launcher::window_app(front);
        // SAFETY: a plain query.
        if pid == 0 || pid == unsafe { GetCurrentProcessId() } || self.front_pid == Some(pid) {
            return;
        }
        // A Store app's frame, before the app's own window is in it: the app is told of once it is.
        if path.as_deref().is_some_and(launcher::is_app_frame) {
            return;
        }
        self.front_pid = Some(pid);
        let bar = self.menu_bar(front);
        log::debug!("{:?} came forward, with {} menus", bar.app_name, bar.titles.len());
        (self.send)(ControlResponse::MenuBar(bar));
    }

    fn menu_bar(&self, window: HWND) -> MenuBar {
        let (pid, path) = launcher::window_app(window);
        let titles = menus::find(self.automation.as_ref(), window)
            .map(|bar| menus::titles(self.automation.as_ref(), &bar))
            .unwrap_or_default();
        MenuBar { pid: pid as i32, app_name: path.as_deref().map(launcher::program_name), titles }
    }

    /// The main window of process `pid`: the one in front when it is that app's, else its frontmost.
    fn app_window(&self, pid: i32) -> Option<HWND> {
        let of_app = |window: &HWND| launcher::window_app(*window).0 as i32 == pid;
        front_window().filter(of_app).or_else(|| launcher::app_windows().into_iter().find(of_app))
    }

    /// Tells the phone when focus moves into a text input on the stage, out of one, or when its insertion point moves.
    fn follow_focus(&mut self) {
        let found = self.focused_input();
        let same = match (&self.input, &found) {
            (Some(before), Some((now, _))) => self.is_same(before, now),
            (None, None) => true,
            _ => false,
        };
        let (input, state) = match found {
            Some((input, state)) => (Some(input), state),
            None => (None, None),
        };
        if !same {
            self.input = input;
            self.dismissed = false;
        }
        let wanted = if self.dismissed { None } else { state };
        if wanted == self.told {
            return;
        }
        let response = match (&wanted, &self.told) {
            (Some(state), Some(_)) if same => ControlResponse::TextInputMoved { state: *state },
            _ => ControlResponse::TextInputFocus { state: wanted },
        };
        log::debug!("Text input: {response:?}");
        self.told = wanted;
        (self.send)(response);
    }

    fn is_same(&self, a: &IUIAutomationElement, b: &IUIAutomationElement) -> bool {
        let Some(automation) = &self.automation else { return false };
        // SAFETY: a COM call on this thread's apartment.
        unsafe { automation.CompareElements(a, b) }.is_ok_and(|same| same.as_bool())
    }

    /// The text input keyboard focus is in, with where it is on the stage, which is `None` when it isn't on it.
    fn focused_input(&self) -> Option<(IUIAutomationElement, Option<TextInputState>)> {
        let automation = self.automation.as_ref()?;
        // SAFETY: COM calls on this thread's apartment.
        let (element, kind, frame) = unsafe {
            let element = automation.GetFocusedElement().ok()?;
            let kind = element.CurrentControlType().ok()?;
            let frame = element.CurrentBoundingRectangle().ok()?;
            (element, kind, frame)
        };
        let _ = kind;
        if !is_editable(&element) {
            return None;
        }
        let frame = rect(&frame);
        let caret = caret(&element).or_else(gui_caret).filter(|caret| {
            let (x, y) = (caret.x + caret.width / 2.0, caret.y + caret.height / 2.0);
            // Some inputs report their insertion point somewhere outside themselves.
            x >= frame.x - 2.0 && x <= frame.x + frame.width + 2.0 && y >= frame.y - 2.0 && y <= frame.y + frame.height + 2.0
        });
        let state = self.on_stage(frame).map(|frame| TextInputState { frame, caret: caret.and_then(|caret| self.on_stage(caret)) });
        Some((element, state))
    }

    /// `rect`, in the PC's pixels, as fractions of the stage from its top-left; `None` when its middle is off it.
    fn on_stage(&self, rect: WireRect) -> Option<CgRect> {
        let stage = &self.stage;
        let (width, height) = (f64::from(stage.width), f64::from(stage.height));
        let (x, y) = (rect.x - f64::from(stage.left), rect.y - f64::from(stage.top));
        let (middle_x, middle_y) = (x + rect.width / 2.0, y + rect.height / 2.0);
        if !(0.0..=width).contains(&middle_x) || !(0.0..=height).contains(&middle_y) {
            return None;
        }
        Some(CgRect(WireRect { x: x / width, y: y / height, width: rect.width / width, height: rect.height / height }))
    }

    /// Brings onto the stage a window the phone's touch brought forward, as a link opening the browser does, or an app
    /// opening a window of its own: within the same app at once, another app's after `awaitingWindow`. In full screen,
    /// the phone's the only screen in use, any app's window that comes forward elsewhere is brought; extended, windows
    /// stay where they are.
    fn follow_front_window(&mut self) {
        let windowed = match self.mode {
            DisplayMode::Windowed => true,
            DisplayMode::FullScreen => false,
            DisplayMode::Extended => return,
        };
        if windowed && (self.placed.is_none() || !self.acted.is_some_and(|acted| acted.elapsed() < FOLLOWS_INPUT)) {
            return;
        }
        let Some(front) = front_window() else { return };
        if Some(front.0 as isize) == self.placed || !launcher::is_app_window(front) {
            return;
        }
        if !windowed && self.is_on_stage(front) {
            return;
        }
        let (pid, path) = launcher::window_app(front);
        // A Store app's frame, before the app's own window is in it: it comes once it is.
        // SAFETY: a plain query.
        if pid == 0 || pid == unsafe { GetCurrentProcessId() } || path.as_deref().is_some_and(launcher::is_app_frame) {
            return;
        }
        if self.placed.is_some_and(|placed| pid != launcher::window_app(HWND(placed as *mut _)).0) {
            let name = path.as_deref().map(launcher::program_name).unwrap_or_default();
            log::info!("{name} came forward at the phone's touch; showing it there");
            (self.send)(ControlResponse::AwaitingWindow { app_name: name });
        }
        let response = match self.show(front) {
            Ok(()) => ControlResponse::Launched {},
            Err(failure) => ControlResponse::LaunchFailed { failure },
        };
        (self.send)(response);
    }

    /// Tells the phone when the window it showed is gone: the window shown before it comes forward when it is still on
    /// the stage, else the phone hears `windowClosed`.
    fn follow_placed(&mut self) {
        let Some(placed) = self.placed else { return };
        let window = HWND(placed as *mut _);
        // SAFETY: plain queries on a window that may be gone.
        if unsafe { IsWindow(Some(window)).as_bool() && IsWindowVisible(window).as_bool() } {
            return;
        }
        log::info!("The window the phone showed closed");
        self.placed = None;
        self.shows_window.store(false, Ordering::Relaxed);
        while let Some(underlying) = self.kept.pop() {
            let window = HWND(underlying as *mut _);
            // SAFETY: plain queries on a window that may be gone.
            let showing = unsafe {
                IsWindow(Some(window)).as_bool() && IsWindowVisible(window).as_bool() && !IsIconic(window).as_bool()
            };
            if showing && self.is_on_stage(window) && self.show(window).is_ok() {
                log::info!("The window under it comes forward");
                return (self.send)(ControlResponse::Launched {});
            }
        }
        (self.send)(ControlResponse::WindowClosed {});
    }

    /// Tells the phone where the shown window's caption buttons are, for its close control, when that changes. None on
    /// a desktop of the phone's own, which shows the window's own buttons.
    fn tell_buttons(&mut self) {
        let buttons = self
            .placed
            .filter(|_| self.mode == DisplayMode::Windowed)
            .and_then(|placed| self.caption_buttons(HWND(placed as *mut _)));
        if self.buttons == Some(buttons) {
            return;
        }
        self.buttons = Some(buttons);
        (self.send)(ControlResponse::CloseButton { rect: buttons.map(|rect| rect.0) });
    }

    /// The minimize, maximize and close buttons of `window`, in fractions of the stage.
    fn caption_buttons(&self, window: HWND) -> Option<CgRect> {
        let mut frame = RECT::default();
        let mut buttons = RECT::default();
        let mut outer = RECT::default();
        // SAFETY: each attribute is a RECT, written into one.
        unsafe {
            DwmGetWindowAttribute(window, DWMWA_EXTENDED_FRAME_BOUNDS, (&raw mut frame).cast(), size_of::<RECT>() as u32)
                .ok()?;
            DwmGetWindowAttribute(window, DWMWA_CAPTION_BUTTON_BOUNDS, (&raw mut buttons).cast(), size_of::<RECT>() as u32)
                .ok()?;
            GetWindowRect(window, &mut outer).ok()?;
        }
        if buttons.right <= buttons.left || buttons.bottom <= buttons.top {
            return None;
        }
        // The buttons' bounds are from the window's own top-left, shadow and all; the frame is without the shadow.
        let on_screen = WireRect {
            x: f64::from(outer.left + buttons.left),
            y: f64::from(outer.top + buttons.top).max(f64::from(frame.top)),
            width: f64::from(buttons.right - buttons.left),
            height: f64::from(buttons.bottom - buttons.top),
        };
        self.on_stage(on_screen)
    }

    /// Takes the keyboard focus out of `input`, to the nearest thing around it that takes focus and isn't itself typed
    /// into, as the page or list it is on, as the Mac host's `FocusedText.leave` does.
    fn leave_input(&self, input: &IUIAutomationElement) {
        let Some(automation) = &self.automation else { return };
        // SAFETY: COM calls on this thread's apartment.
        unsafe {
            let Ok(walker) = automation.ControlViewWalker() else { return };
            let mut element = input.clone();
            for _ in 0..12 {
                let Ok(parent) = walker.GetParentElement(&element) else { return };
                let focusable = parent.CurrentIsKeyboardFocusable().is_ok_and(|focusable| focusable.as_bool());
                if focusable && !is_editable(&parent) && parent.SetFocus().is_ok() {
                    log::debug!("Focus left the text input");
                    return;
                }
                // Past a window's own pane is another window.
                let kind = parent.CurrentControlType().unwrap_or_default();
                if kind == UIA_WindowControlTypeId
                    || (kind == UIA_PaneControlTypeId
                        && parent.CurrentNativeWindowHandle().is_ok_and(|window| !window.is_invalid()))
                {
                    return;
                }
                element = parent;
            }
        }
    }


    // MARK: Windows

    /// Opens the app at `path` and shows the window it opens, as `openApp` asks.
    fn open(&mut self, path: &str) {
        let before: Vec<isize> = launcher::app_windows().iter().map(|window| window.0 as isize).collect();
        let front_before = front_window().map(|window| window.0 as isize);
        if let Err(error) = crate::system::open_for_user(path) {
            log::info!("Couldn't open {path}: {error}");
            return (self.send)(ControlResponse::LaunchFailed { failure: Failure::OpenFailed { detail: error } });
        }
        let name = launcher::shell_name(path).unwrap_or_else(|| {
            std::path::Path::new(path).file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default()
        });
        log::info!("Opened {name}; waiting for its window");
        (self.send)(ControlResponse::AwaitingWindow { app_name: name });
        let deadline = Instant::now() + OPEN_TIMEOUT;
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
            // A new window, or one brought forward, as an app already running does with its own.
            let windows = launcher::app_windows();
            let new = windows.iter().find(|window| !before.contains(&(window.0 as isize))).copied().or_else(|| {
                front_window()
                    .filter(|front| Some(front.0 as isize) != front_before && launcher::is_app_window(*front))
            });
            if let Some(window) = new {
                let response = match self.show(window) {
                    Ok(()) => ControlResponse::Launched {},
                    Err(failure) => ControlResponse::LaunchFailed { failure },
                };
                return (self.send)(response);
            }
        }
        log::info!("{path} opened no window in time");
        (self.send)(ControlResponse::NoWindowOpened {});
    }

    /// Brings `window` forward on the stage, maximized when it can be, as `showWindow` asks.
    fn show(&mut self, window: HWND) -> Result<(), Failure> {
        // SAFETY: plain calls on a window that may be gone, which then do nothing.
        unsafe {
            if !IsWindow(Some(window)).as_bool() {
                return Err(Failure::WindowGone {});
            }
            if !self.is_on_stage(window) && !self.moved.iter().any(|(moved, _)| *moved == window.0 as isize) {
                let mut placement = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
                if GetWindowPlacement(window, &mut placement).is_ok() {
                    self.moved.push((window.0 as isize, placement));
                }
            }
            if IsIconic(window).as_bool() {
                let _ = ShowWindow(window, SW_RESTORE);
            }
            self.put_on_stage(window, true);
            bring_forward(window);
        }
        let shown = window.0 as isize;
        if let Some(before) = self.placed.filter(|before| *before != shown) {
            self.kept.retain(|kept| *kept != before && *kept != shown);
            self.kept.push(before);
        }
        self.placed = Some(shown);
        self.shows_window.store(true, Ordering::Relaxed);
        Ok(())
    }

    fn is_on_stage(&self, window: HWND) -> bool {
        // SAFETY: plain queries.
        unsafe {
            let stage_monitor =
                MonitorFromPoint(POINT { x: self.stage.left + 1, y: self.stage.top + 1 }, MONITOR_DEFAULTTONEAREST);
            MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) == stage_monitor
        }
    }

    /// Moves `window` onto the stage, if it is on another monitor. Maximized when the phone shows that one window and
    /// it can be; on a desktop of the phone's own, at its own size in the middle.
    fn put_on_stage(&self, window: HWND, activate: bool) {
        let windowed = self.mode == DisplayMode::Windowed;
        // SAFETY: plain calls on a window that may be gone, which then do nothing.
        unsafe {
            if !self.is_on_stage(window) {
                if IsZoomed(window).as_bool() {
                    let _ = ShowWindow(window, SW_RESTORE);
                }
                let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
                let _ = SetWindowPos(window, None, self.stage.left + 40, self.stage.top + 40, 0, 0, flags);
                // Measured once there, at the size the stage's scale gave it.
                let mut rect = RECT::default();
                if !windowed && GetWindowRect(window, &mut rect).is_ok() {
                    let x = (self.stage.width as i32 - (rect.right - rect.left)) / 2;
                    let y = (self.stage.height as i32 - (rect.bottom - rect.top)) / 2;
                    let _ = SetWindowPos(window, None, self.stage.left + x.max(0), self.stage.top + y.max(0), 0, 0, flags);
                }
            }
            let resizable = windowed && GetWindowLongW(window, GWL_STYLE) as u32 & WS_MAXIMIZEBOX.0 != 0;
            let show = match (resizable, activate) {
                (true, true) => SW_MAXIMIZE,
                (true, false) => SW_SHOWMAXIMIZED,
                (false, true) => SW_SHOW,
                (false, false) => SW_SHOWNA,
            };
            let _ = ShowWindow(window, show);
        }
    }

    /// The stage moved to another display: the windows brought onto the old one follow, the phone's in front.
    fn restage(&mut self, stage: Stage, mode: DisplayMode) {
        if (stage, mode) == (self.stage, self.mode) {
            return;
        }
        let old = self.stage;
        self.stage = stage;
        self.mode = mode;
        self.moved.retain(|(window, _)| unsafe { IsWindow(Some(HWND(*window as *mut _))).as_bool() });
        for (window, _) in &self.moved {
            let window = HWND(*window as *mut _);
            if Some(window.0 as isize) != self.placed {
                self.put_on_stage(window, false);
            }
        }
        if let Some(placed) = self.placed {
            let window = HWND(placed as *mut _);
            self.put_on_stage(window, true);
            bring_forward(window);
        }
        log::debug!("The stage moved from {}x{} to {}x{}", old.width, old.height, stage.width, stage.height);
    }

    /// Puts the windows brought onto the stage back where they were, as the session ends.
    fn put_windows_back(&mut self) {
        for (window, placement) in self.moved.drain(..) {
            let window = HWND(window as *mut _);
            // SAFETY: plain calls on a window that may be gone, which then do nothing.
            unsafe {
                if IsWindow(Some(window)).as_bool() {
                    let _ = SetWindowPlacement(window, &placement);
                }
            }
        }
    }
}

/// Whether `element` is typed into: a text field takes typing unless it says it doesn't; a document only when it says
/// it does, as a web page in a browser is a document too.
fn is_editable(element: &IUIAutomationElement) -> bool {
    // SAFETY: COM calls on this thread's apartment.
    unsafe {
        let Ok(kind) = element.CurrentControlType() else { return false };
        let read_only = element
            .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
            .ok()
            .and_then(|value| value.CurrentIsReadOnly().ok())
            .map(|read_only| read_only.as_bool());
        if kind == UIA_EditControlTypeId {
            read_only != Some(true)
        } else if kind == UIA_DocumentControlTypeId {
            read_only == Some(false)
        } else {
            false
        }
    }
}

/// The window in front, as its app's top window.
fn front_window() -> Option<HWND> {
    // SAFETY: plain queries.
    unsafe {
        let front = GetForegroundWindow();
        if front.is_invalid() {
            return None;
        }
        let root = GetAncestor(front, GA_ROOTOWNER);
        Some(if root.is_invalid() { front } else { root })
    }
}

/// Puts `window` in front. Windows lets only the app a person last used do that, so this thread borrows the front
/// window's input state for a moment, as that app.
fn bring_forward(window: HWND) {
    // SAFETY: plain calls; the input states attached are detached again.
    unsafe {
        let front = GetForegroundWindow();
        let front_thread = GetWindowThreadProcessId(front, None);
        let own = GetCurrentThreadId();
        let attached = front_thread != 0 && front_thread != own && AttachThreadInput(own, front_thread, true).as_bool();
        let _ = BringWindowToTop(window);
        let _ = SetForegroundWindow(window);
        if attached {
            let _ = AttachThreadInput(own, front_thread, false);
        }
    }
}

/// Closes `window` as its close button does; when `wait`, waits for it to go and says whether it did. An app that
/// asks whether to save keeps it open.
fn close(window: HWND, wait: bool) -> bool {
    // SAFETY: plain calls on a window that may be gone.
    unsafe {
        if !IsWindow(Some(window)).as_bool() {
            return true;
        }
        if PostMessageW(Some(window), WM_SYSCOMMAND, WPARAM(SC_CLOSE as usize), LPARAM(0)).is_err() {
            return false;
        }
    }
    if !wait {
        return true;
    }
    let deadline = Instant::now() + CLOSE_TIMEOUT;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
        // SAFETY: as above.
        if unsafe { !IsWindow(Some(window)).as_bool() || !IsWindowVisible(window).as_bool() } {
            return true;
        }
    }
    false
}

fn rect(rect: &RECT) -> WireRect {
    WireRect {
        x: f64::from(rect.left),
        y: f64::from(rect.top),
        width: f64::from(rect.right - rect.left),
        height: f64::from(rect.bottom - rect.top),
    }
}

/// The insertion point of `element`, from its text pattern, in the PC's pixels.
fn caret(element: &IUIAutomationElement) -> Option<WireRect> {
    // SAFETY: COM calls on this thread's apartment.
    unsafe {
        let text = element.GetCurrentPatternAs::<IUIAutomationTextPattern2>(UIA_TextPattern2Id).ok()?;
        let mut active = BOOL::default();
        let range = text.GetCaretRange(&mut active).ok()?;
        // An empty range often has no rectangle: the character after it does, and the caret is at its left edge.
        let mut rects = doubles(range.GetBoundingRectangles().ok()?);
        if rects.len() < 4 {
            range.ExpandToEnclosingUnit(TextUnit_Character).ok()?;
            rects = doubles(range.GetBoundingRectangles().ok()?);
        }
        let [x, y, _, height] = rects.get(..4)?.try_into().ok()?;
        (height > 0.0).then_some(WireRect { x, y, width: 1.0, height })
    }
}

/// The values of a SAFEARRAY of doubles, which is destroyed.
unsafe fn doubles(array: *mut SAFEARRAY) -> Vec<f64> {
    if array.is_null() {
        return vec![];
    }
    let mut values = Vec::new();
    // SAFETY: the array is one-dimensional, of doubles, as UI Automation documents GetBoundingRectangles' to be.
    unsafe {
        let lower = SafeArrayGetLBound(array, 1).unwrap_or(0);
        let upper = SafeArrayGetUBound(array, 1).unwrap_or(-1);
        let mut data: *mut core::ffi::c_void = std::ptr::null_mut();
        if upper >= lower && SafeArrayAccessData(array, &mut data).is_ok() {
            values = std::slice::from_raw_parts(data as *const f64, (upper - lower + 1) as usize).to_vec();
            let _ = SafeArrayUnaccessData(array);
        }
        let _ = SafeArrayDestroy(array);
    }
    values
}

/// The system caret of the front window's thread, which classic text inputs show, in the PC's pixels.
fn gui_caret() -> Option<WireRect> {
    // SAFETY: plain queries into a structure of the right size.
    unsafe {
        let thread = GetWindowThreadProcessId(GetForegroundWindow(), None);
        let mut info = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        GetGUIThreadInfo(thread, &mut info).ok()?;
        if info.hwndCaret.is_invalid() {
            return None;
        }
        let mut top_left = POINT { x: info.rcCaret.left, y: info.rcCaret.top };
        let mut bottom_right = POINT { x: info.rcCaret.right, y: info.rcCaret.bottom };
        if !ClientToScreen(info.hwndCaret, &mut top_left).as_bool() || !ClientToScreen(info.hwndCaret, &mut bottom_right).as_bool() {
            return None;
        }
        let height = f64::from(bottom_right.y - top_left.y);
        (height > 0.0).then_some(WireRect {
            x: f64::from(top_left.x),
            y: f64::from(top_left.y),
            width: f64::from((bottom_right.x - top_left.x).max(1)),
            height,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn worker() -> Worker {
        let stage = Stage { left: -1920, top: 0, width: 1920, height: 1080, scale: 1.0 };
        let user = MacUser { name: "me".into(), picture: None, computer_name: "PC".into() };
        Worker {
            stage,
            mode: DisplayMode::Windowed,
            controlling: true,
            user,
            send: Box::new(|_| {}),
            automation: None,
            front_pid: None,
            input: None,
            told: None,
            dismissed: false,
            placed: None,
            moved: Vec::new(),
            kept: Vec::new(),
            acted: None,
            buttons: None,
            shows_window: Arc::default(),
            locked: false,
            last_lock_check: Instant::now(),
        }
    }

    #[test]
    fn inputs_are_placed_in_fractions_of_the_stage() {
        let worker = worker();
        let frame = worker.on_stage(WireRect { x: -1920.0 + 192.0, y: 108.0, width: 960.0, height: 54.0 }).unwrap();
        assert_eq!(frame.0, WireRect { x: 0.1, y: 0.1, width: 0.5, height: 0.05 });
        assert!(worker.on_stage(WireRect { x: 100.0, y: 100.0, width: 50.0, height: 20.0 }).is_none(), "on another monitor");
    }
}
