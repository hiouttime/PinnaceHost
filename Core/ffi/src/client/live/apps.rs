//! The host's apps as one session has them: its windows, the menu bar's app, and what its display shows.

use crate::client::traits::HostTraits;
use crate::codec::{Failure, LauncherContents, LauncherWindow, MenuBar, StageWindow, WireRect};

/// What is on the session's display, and what is coming.
#[derive(Debug, Clone, PartialEq, Default, uniffi::Record)]
pub struct AppsState {
    /// The frontmost app and its top-level menus.
    #[uniffi(default)]
    pub menu_bar: Option<MenuBar>,
    /// The app whose window is being put on the display, until it is there.
    #[uniffi(default)]
    pub launching: Option<String>,
    /// The stream stays covered until then, hiding how the host brings the window over: only where the display shows one
    /// window at a time. A desktop shown whole, or an Android device's screen, shows the app open as it does there.
    #[uniffi(default)]
    pub covered: bool,
    /// Why `launching` couldn't be put there: the cover stays, saying so, until it is put away.
    #[uniffi(default)]
    pub launch_failure: Option<Failure>,
    /// The app just put there, until its menu bar comes: that is sent after the answer, and until then the menu bar is
    /// still the app's before it.
    #[uniffi(default)]
    pub launched_app: Option<String>,
    /// A window the launcher picked is on the display.
    #[uniffi(default)]
    pub shows_window: bool,
    /// That window, once it is known, unless the stream shows a porthole.
    #[uniffi(default)]
    pub shown_window: Option<u32>,
    /// There is nothing on the display nor coming, so nothing to use but the launcher. A desktop shown whole always has
    /// the desktop itself, and an Android device its home screen, except on a tablet's display.
    #[uniffi(default)]
    pub is_empty: bool,
    /// The active window's close button on the display, in fractions of it.
    #[uniffi(default)]
    pub close_button: Option<WireRect>,
    /// The last failure nothing on screen could show.
    #[uniffi(default)]
    pub failure: Option<Failure>,
    /// The window picked in the switcher, by its place in `Windows.shown_first`; `None` while it isn't up.
    #[uniffi(default)]
    pub switching: Option<u32>,
}

/// The host's windows and apps.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct Windows {
    /// Its windows are ordered as an app switcher has them: the ones used from here, the latest first, then the rest front
    /// to back. The one on the display goes second, so the first is the one to go back to.
    pub contents: LauncherContents,
    /// The windows with the one on the display first.
    pub shown_first: Vec<LauncherWindow>,
}

/// A step through the window switcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum WindowSwitch {
    Forward,
    Backward,
    /// Brings up the window picked.
    Pick,
    Cancel,
}

/// What the session's display is, as far as an empty one goes.
#[derive(Debug, Clone, Copy)]
pub struct Stage<'a> {
    pub traits: &'a HostTraits,
    /// The display shows one window at a time, rather than the host's whole desktop.
    pub windowed: bool,
    /// An Android device draws a tablet's display, apart from its own screen.
    pub tablet: bool,
    pub porthole: bool,
}

enum Pick {
    Window(u32),
    App(String),
}

#[derive(Default)]
pub struct Apps {
    pub state: AppsState,
    pub windows: Option<Windows>,
    contents: Option<LauncherContents>,
    /// The windows this device put on its display, the latest first.
    recent: Vec<u32>,
    /// The window or app picked, until the host answers.
    pick: Option<Pick>,
    /// An app opened by path: which of its windows is shown the next launcher contents tell, as its front one.
    shown_app: Option<String>,
    /// This device opened an Android device's notifications or quick settings, which a tablet's display shows without an
    /// app too. The host doesn't say when they close: Back, another app in front, or the launcher ends it.
    pub shade_open: bool,
    /// Grows with each launch, for a wait on an earlier one to end without a word.
    pub launch: u64,
}

impl Apps {
    /// Forgets all the session told, but the windows used, which the next one with the host still has.
    pub fn reset(&mut self) {
        *self = Apps { recent: std::mem::take(&mut self.recent), launch: self.launch + 1, ..Apps::default() };
    }

    /// Works out what follows from the rest.
    pub fn settle(&mut self, stage: Stage) {
        self.state.covered = self.state.launching.is_some()
            && (self.state.launch_failure.is_some() || stage.traits.has_desktop && stage.windowed);
        self.state.shown_window = self.recent.first().copied().filter(|_| self.state.shows_window && !stage.porthole);
        self.state.is_empty = !self.state.shows_window
            && !stage.porthole
            && self.state.launching.is_none()
            && match stage.traits.has_desktop {
                true => stage.windowed,
                // Which app is in front the host says right after the session starts.
                false => {
                    stage.tablet && !self.shade_open && self.state.menu_bar.as_ref().is_some_and(|bar| bar.app_name.is_none())
                }
            };
        self.windows = self.contents.as_ref().map(|contents| {
            let contents = LauncherContents { windows: self.ordered(&contents.windows), ..contents.clone() };
            let (mut shown_first, rest): (Vec<_>, Vec<_>) =
                contents.windows.iter().cloned().partition(|window| Some(window.id) == self.state.shown_window);
            shown_first.extend(rest);
            Windows { contents, shown_first }
        });
    }

    fn ordered(&self, windows: &[LauncherWindow]) -> Vec<LauncherWindow> {
        let mut ordered = windows.to_vec();
        ordered.sort_by_key(|window| self.recent.iter().position(|id| *id == window.id).unwrap_or(usize::MAX));
        let shown = self.state.shown_window.filter(|_| self.shown_app.is_none());
        if ordered.len() > 1 && shown == Some(ordered[0].id) {
            ordered.swap(0, 1);
        }
        ordered
    }

    fn begin_launch(&mut self, name: String) {
        self.launch += 1;
        self.state.close_button = None;
        self.state.launching = Some(name);
        self.state.launch_failure = None;
    }

    pub fn open(&mut self, path: String, name: String) {
        self.state.shows_window = false;
        self.pick = Some(Pick::App(path));
        self.begin_launch(name);
    }

    pub fn show(&mut self, window: &LauncherWindow) {
        self.state.shows_window = false;
        self.pick = Some(Pick::Window(window.id));
        self.begin_launch(window.app_name.clone());
    }

    /// Stops waiting for the window, uncovering the stream.
    pub fn stop_waiting(&mut self) {
        self.state.launching = None;
        self.state.launch_failure = None;
    }

    /// Stops waiting for the window, and takes the one still opening for none this device picked.
    pub fn drop_pick(&mut self) {
        self.stop_waiting();
        self.pick = None;
    }

    /// The host left launch `launch` unanswered.
    pub fn give_up(&mut self, launch: u64) {
        if self.launch == launch && self.state.launch_failure.is_none() {
            self.state.launching = None;
        }
    }

    /// Takes a step through the switcher; the window to bring up, when the step picks another than the one shown.
    pub fn switch(&mut self, step: WindowSwitch) -> Option<LauncherWindow> {
        let windows = &self.windows.as_ref()?.shown_first;
        let count = windows.len() as u32;
        match step {
            WindowSwitch::Forward | WindowSwitch::Backward if count == 0 => None,
            WindowSwitch::Forward | WindowSwitch::Backward => {
                let forward = step == WindowSwitch::Forward;
                self.state.switching = Some(match self.state.switching {
                    Some(picked) => (picked + if forward { 1 } else { count - 1 }) % count,
                    None if forward => u32::from(self.state.shown_window.is_some()).min(count - 1),
                    None => count - 1,
                });
                None
            }
            WindowSwitch::Pick => {
                let picked = self.state.switching.take()?;
                windows.get(picked as usize).filter(|window| Some(window.id) != self.state.shown_window).cloned()
            }
            WindowSwitch::Cancel => {
                self.state.switching = None;
                None
            }
        }
    }

    /// Another device, or this one, operates the host now. Whatever was being opened is the other device's, or was
    /// dropped as this one only watched.
    pub fn controller_changed(&mut self, operating: bool, shows_window: bool) {
        self.state.shows_window = shows_window;
        self.state.launching = None;
        self.state.switching = None;
        self.pick = None;
        if !operating {
            self.state.close_button = None;
        }
    }

    pub fn show_menu_bar(&mut self, bar: MenuBar, traits: &HostTraits) {
        self.shade_open = false;
        // An Android device's app closed, or it went to its home screen.
        if !traits.has_desktop && bar.app_name.is_none() {
            self.state.shows_window = false;
        }
        self.state.menu_bar = Some(bar);
        self.state.launched_app = None;
        self.state.failure = None;
    }

    pub fn fail(&mut self, failure: Failure) {
        if failure != (Failure::NoMenuBar {}) {
            self.state.failure = Some(failure);
        }
    }

    pub fn list(&mut self, contents: LauncherContents) {
        if let Some(path) = self.shown_app.take()
            && let Some(window) = contents.windows.iter().find(|window| window.app_path.as_ref() == Some(&path))
        {
            self.used(window.id);
        }
        self.contents = Some(contents);
    }

    pub fn stage(&mut self, event: StageWindow, traits: &HostTraits) {
        match event {
            StageWindow::Shown {} => {
                let launching = self.state.launching.take();
                let front = self.state.menu_bar.as_ref().and_then(|bar| bar.app_name.as_ref());
                // An Android launcher's name for an app can differ from the app's own, which the host sends only as the app
                // in front changes: opened while in front already, it would wait for a menu bar that never comes.
                self.state.launched_app =
                    launching.clone().filter(|_| traits.has_menu_bar && front != launching.as_ref());
                self.state.shows_window = true;
                match self.pick.take() {
                    Some(Pick::Window(id)) => self.used(id),
                    Some(Pick::App(path)) => self.shown_app = Some(path),
                    None => {}
                }
            }
            StageWindow::LaunchFailed { failure } => {
                self.pick = None;
                if self.state.covered {
                    self.state.launch_failure = Some(failure);
                } else {
                    self.state.launching = None;
                    self.state.failure = Some(failure);
                }
            }
            StageWindow::Awaiting { app_name } => self.begin_launch(app_name),
            StageWindow::NoWindow {} => {
                self.state.launching = None;
                self.pick = None;
            }
            StageWindow::Closed {} => {
                self.state.shows_window = false;
                self.state.close_button = None;
            }
            StageWindow::CloseButton { rect } => self.state.close_button = rect,
        }
    }

    fn used(&mut self, id: u32) {
        self.recent.retain(|recent| *recent != id);
        self.recent.insert(0, id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::traits::host_traits;
    use crate::codec::DeviceKind;

    struct Desk {
        apps: Apps,
        traits: HostTraits,
        windowed: bool,
        tablet: bool,
    }

    impl Desk {
        fn new(kind: DeviceKind) -> Self {
            let mut desk = Desk { apps: Apps::default(), traits: host_traits(Some(kind)), windowed: true, tablet: false };
            desk.hear(|apps, _| apps.list(contents(&[1, 2, 3])));
            desk
        }

        fn hear(&mut self, change: impl FnOnce(&mut Apps, &HostTraits)) {
            change(&mut self.apps, &self.traits);
            self.apps.settle(Stage { traits: &self.traits, windowed: self.windowed, tablet: self.tablet, porthole: false });
        }

        fn show(&mut self, id: u32) {
            self.hear(|apps, _| apps.show(&window(id)));
            self.hear(|apps, traits| apps.stage(StageWindow::Shown {}, traits));
        }

        fn windows(&self) -> Vec<u32> {
            self.apps.windows.as_ref().unwrap().contents.windows.iter().map(|window| window.id).collect()
        }

        fn shown_first(&self) -> Vec<u32> {
            self.apps.windows.as_ref().unwrap().shown_first.iter().map(|window| window.id).collect()
        }
    }

    fn window(id: u32) -> LauncherWindow {
        LauncherWindow {
            id,
            pid: 1,
            title: String::new(),
            app_name: format!("App {id}"),
            app_path: Some(format!("/{id}")),
            width: 1.0,
            height: 1.0,
        }
    }

    fn contents(ids: &[u32]) -> LauncherContents {
        LauncherContents { windows: ids.iter().map(|id| window(*id)).collect(), dock: vec![], apps: vec![], notice: None }
    }

    fn bar(app: Option<&str>) -> MenuBar {
        MenuBar { pid: 1, app_name: app.map(String::from), titles: vec![] }
    }

    #[test]
    fn the_window_to_go_back_to_comes_first() {
        let mut desk = Desk::new(DeviceKind::Mac);
        assert_eq!(desk.windows(), [1, 2, 3]);
        desk.show(3);
        assert_eq!((desk.windows(), desk.shown_first()), (vec![1, 3, 2], vec![3, 1, 2]));
        desk.show(2);
        assert_eq!((desk.windows(), desk.shown_first()), (vec![3, 2, 1], vec![2, 3, 1]));
        desk.hear(|apps, traits| apps.stage(StageWindow::Closed {}, traits));
        assert_eq!((desk.windows(), desk.shown_first()), (vec![2, 3, 1], vec![2, 3, 1]));
        assert!(desk.apps.state.is_empty);
    }

    #[test]
    fn an_app_opened_by_path_is_known_by_its_front_window() {
        let mut desk = Desk::new(DeviceKind::Mac);
        desk.hear(|apps, _| apps.open("/2".into(), "App 2".into()));
        assert_eq!(desk.apps.state.launching.as_deref(), Some("App 2"));
        desk.hear(|apps, traits| apps.stage(StageWindow::Shown {}, traits));
        assert_eq!(desk.apps.state.launched_app.as_deref(), Some("App 2"));
        desk.hear(|apps, _| apps.list(contents(&[2, 1, 3])));
        desk.hear(|apps, traits| apps.show_menu_bar(bar(Some("App 2")), traits));
        assert_eq!((desk.apps.state.shown_window, desk.apps.state.launched_app.as_ref()), (Some(2), None));
    }

    #[test]
    fn a_failure_goes_on_the_cover_while_there_is_one() {
        let mut desk = Desk::new(DeviceKind::Mac);
        let failed = StageWindow::LaunchFailed { failure: Failure::WindowGone {} };
        desk.hear(|apps, _| apps.show(&window(1)));
        desk.hear(|apps, traits| apps.stage(failed.clone(), traits));
        assert_eq!(desk.apps.state.launch_failure, Some(Failure::WindowGone {}));
        let launch = desk.apps.launch;
        desk.hear(|apps, _| apps.give_up(launch));
        assert!(desk.apps.state.launching.is_some(), "the cover says why until it is put away");
        desk.hear(|apps, _| apps.stop_waiting());
        desk.hear(|apps, traits| apps.stage(failed, traits));
        assert_eq!(desk.apps.state.failure, Some(Failure::WindowGone {}));
    }

    #[test]
    fn only_a_display_of_one_window_is_covered() {
        for (kind, windowed, covered) in
            [(DeviceKind::Mac, true, true), (DeviceKind::Mac, false, false), (DeviceKind::Android, true, false)]
        {
            let mut desk = Desk::new(kind);
            desk.windowed = windowed;
            desk.hear(|apps, _| apps.show(&window(1)));
            assert_eq!((desk.apps.state.launching.as_deref(), desk.apps.state.covered), (Some("App 1"), covered));
        }
        let mut desk = Desk::new(DeviceKind::Mac);
        desk.windowed = false;
        desk.hear(|apps, _| apps.show(&window(1)));
        desk.hear(|apps, traits| apps.stage(StageWindow::LaunchFailed { failure: Failure::WindowGone {} }, traits));
        let state = &desk.apps.state;
        assert_eq!((state.launching.as_ref(), state.launch_failure.as_ref()), (None, None));
        assert_eq!(state.failure, Some(Failure::WindowGone {}), "said over the stream, with no cover to say it");
    }

    #[test]
    fn a_tablets_display_is_empty_without_an_app_or_the_shade() {
        let mut desk = Desk::new(DeviceKind::Android);
        desk.hear(|apps, traits| apps.show_menu_bar(bar(None), traits));
        assert!(!desk.apps.state.is_empty, "its own screen has the home screen");
        desk.tablet = true;
        desk.hear(|_, _| {});
        assert!(desk.apps.state.is_empty);
        desk.hear(|apps, _| apps.shade_open = true);
        assert!(!desk.apps.state.is_empty);
        desk.hear(|apps, traits| apps.show_menu_bar(bar(Some("Mail")), traits));
        assert!(!desk.apps.state.is_empty);
    }

    #[test]
    fn the_switcher_starts_at_the_window_to_go_back_to() {
        let mut desk = Desk::new(DeviceKind::Mac);
        desk.show(2);
        assert_eq!(desk.shown_first(), [2, 1, 3]);
        assert_eq!(desk.apps.switch(WindowSwitch::Forward), None);
        assert_eq!(desk.apps.state.switching, Some(1));
        assert_eq!(desk.apps.switch(WindowSwitch::Pick).unwrap().id, 1);
        desk.apps.switch(WindowSwitch::Backward);
        desk.apps.switch(WindowSwitch::Forward);
        assert_eq!(desk.apps.state.switching, Some(0));
        assert_eq!(desk.apps.switch(WindowSwitch::Pick), None, "it is shown already");
    }
}
