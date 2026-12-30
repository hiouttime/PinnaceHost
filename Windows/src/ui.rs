//! The host's tray icon, its panel and the welcome guide, as the Mac host's menu bar item, `HostPanel` popover and
//! `SetupView`, drawn by Slint from `ui/`. A left click on the icon brings the panel up by the tray, and it goes when it
//! loses focus, as a popover does. The icon's menu opens it, adds a device, opens the guide and quits.
//!
//! The panel's window is made once, at the size of the tallest panel and its shadow, and drawn once out of sight; from
//! then on it is only shown and hidden by hand, behind Slint's back, so that Slint keeps it, and its last frame (a clear
//! one, the panel gone), ready: it never shows a frame of the wrong size or a white one.

use std::cell::{Cell, RefCell};
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use pinnace_protocol::codec::DeviceKind;
use pinnace_protocol::cloudflare::{RemotePhase, UsageKind};
use pinnace_protocol::nat::NatKind;
use pinnace_protocol::trust::pairing_code_interval;
use pinnace_host_common::{CloudflareAccess, Connections, Service, TailnetAccess, TailnetPhase, Trust};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::winit_030::{EventResult, WinitWindowAccessor, winit};
use slint::{
    CloseRequestResponse, ComponentHandle, Image, Model, ModelRc, PhysicalPosition, PhysicalSize, Rgba8Pixel,
    SharedPixelBuffer, SharedString, Timer, TimerMode, VecModel,
};
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows::Win32::Foundation::{ERROR_CANCELLED, HWND, LPARAM, LRESULT, POINT, RECT, WAIT_OBJECT_0, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMNCRP_DISABLED, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DWMWA_NCRENDERING_POLICY, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_DONOTROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateRectRgn, DeleteDC, DeleteObject, GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    MonitorFromWindow, PtInRect, SetWindowRgn,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, IBindCtx,
};
use windows::Win32::UI::Shell::{
    DefSubclassProc, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, IShellItem,
    SHCreateItemFromParsingName, SHGSI_ICON, SHGSI_SMALLICON, SHGetStockIconInfo, SHSTOCKICONINFO, SIGDN_FILESYSPATH,
    SIID_SHIELD, SetWindowSubclass,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, FindWindowExW, GetIconInfo, ICONINFO, GWL_STYLE, GetCursorPos, GetWindowLongPtrW, GetWindowRect, HWND_TOPMOST, IsWindowVisible, SW_HIDE,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, STYLESTRUCT,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_STYLECHANGING, WS_MAXIMIZEBOX, WS_MINIMIZEBOX,
    WS_SYSMENU, WS_THICKFRAME, ChangeWindowMessageFilterEx, MSGFLT_ALLOW,
};
use windows::Win32::System::Threading::{INFINITE, WaitForMultipleObjects};
use windows::core::{HRESULT, HSTRING, PCWSTR, w};

use crate::advertise;
use crate::i18n::{T, t, tf};
use crate::updater::{Phase, Updater};

mod logo;

pub use logo::app_icon;

slint::include_modules!();

/// The room between the panel and the taskbar or the screen's edge, in points: Quick Settings'.
const GAP: f32 = 12.0;
/// How long the panel takes to go, and a little more, before its window is hidden.
const GOING: Duration = Duration::from_millis(220);
/// How long the panel takes to change its height (`Theme.resize`), and a little more.
const RESIZING: Duration = Duration::from_millis(340);
/// A click on the icon that took focus from the panel closed it, and doesn't open it again.
const REOPEN_GUARD: Duration = Duration::from_millis(400);
/// How often what shows is brought up to date while the panel or the guide is on screen: the code's countdown moves.
const TICK: Duration = Duration::from_millis(100);
/// How long the addresses, the microphone and the virtual display's state, slower to look at, are shown before being
/// looked at again.
const LOOK_AGAIN: Duration = Duration::from_secs(2);
/// Set by the program opened again while the host runs, for it to show itself (`watch_events`).
pub const SHOW: PCWSTR = w!("Local\\PinnaceHostPanel");
/// Set by `pinnace-host://disable`, for a running host to quit cleanly (`watch_events`).
pub const QUIT: PCWSTR = w!("Local\\PinnaceHostQuit");
/// The guide's size in points, as `guide.slint` makes it, for opening it in the middle of the screen.
const GUIDE: (f32, f32) = (800.0, 592.0);
/// The page on making punching from afar work, a placeholder until it is written, as the Mac's.
const NAT_HELP: &str = "https://pinnace.app/help/network";
/// Where VB-CABLE comes from, one of the loopback pairs a device's microphone reaches apps through (`microphone.rs`).
const VIRTUAL_CABLE: &str = "https://vb-audio.com/Cable/";
/// Where phones download the client.
const DOWNLOAD: &str = "https://pinnace.app";

/// What the panel shows and acts on.
pub struct Panel {
    pub trust: Arc<Trust>,
    pub connections: Arc<Connections>,
    /// The port listened on, or why nothing is.
    pub listening: Result<u16, String>,
    pub computer_name: String,
    /// Tailscale, for reaching this PC from afar.
    pub tailnet: Arc<TailnetAccess>,
    /// Cloudflare, for reaching this PC from afar through the person's own account; none in a build without its
    /// OAuth client.
    pub remote: Option<Arc<CloudflareAccess>>,
    pub updater: Arc<Updater>,
    /// Started at sign-in: the panel stays closed until the icon is clicked.
    pub background: bool,
    pub log_file: PathBuf,
}

/// Installing something Windows asks an administrator to approve, from the guide or the panel's Settings.
#[derive(Clone, Copy, Default, PartialEq)]
enum Install {
    #[default]
    Idle,
    Busy,
    Failed,
}

struct App {
    panel: Panel,
    ui: Flyout,
    tray: TrayIcon,
    /// The welcome guide, while it shows.
    guide: RefCell<Option<Guide>>,
    /// The panel's window, once drawn once out of sight.
    window: Cell<Option<HWND>>,
    /// The window is on screen: the panel showing, coming or going.
    on_screen: Cell<bool>,
    blurred_at: Cell<Option<Instant>>,
    /// The top of the window's click region, in pixels.
    reach: Cell<i32>,
    away: Timer,
    shrink: Timer,
    ticker: Timer,
    local_name: String,
    addresses: RefCell<Vec<String>>,
    /// The addresses the person keeps from phones (the local network's unchecked ones).
    hidden: RefCell<Vec<String>>,
    /// The input this PC's apps hear a device's microphone from; none without a loopback pair.
    microphone: RefCell<Option<String>>,
    /// When the addresses, the microphone and the virtual display were last looked at; none to look at them now.
    looked_at: Cell<Option<Instant>>,
    display_installed: Cell<bool>,
    /// The virtual display's driver is in but turned off, which this host can't change without an administrator.
    display_needs_admin: Cell<bool>,
    display_install: Cell<Install>,
    /// How this network treats punching from afar, as last probed; none while a probe runs.
    nat: Cell<Option<NatKind>>,
    /// The system service is installed: always, for the service's own host.
    service_installed: Cell<bool>,
    service_install: Cell<Install>,
    /// Where the host is installed, or goes: `Program Files\Pinnace` unless the person chooses another folder.
    install_folder: RefCell<PathBuf>,
    /// The rows the panel and the guide share.
    address_rows: Rc<VecModel<Address>>,
    device_rows: Rc<VecModel<Device>>,
    code_digits: Rc<VecModel<SharedString>>,
    usage_rows: Rc<VecModel<Meter>>,
}

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
    /// The window being made is the panel's, which DWM draws nothing of its own on (`make_plain`); the guide's is a
    /// window of the system's.
    static PLAIN: Cell<bool> = const { Cell::new(false) };
}

/// Runs `action` on the app, holding no borrow while it runs: what it calls may come back here.
fn with_app(action: impl FnOnce(&App)) {
    if let Some(app) = APP.with_borrow(Clone::clone) {
        action(&app);
    }
}

/// Runs the tray icon and its panel on this thread until Quit.
pub fn run(panel: Panel) -> anyhow::Result<()> {
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .with_winit_window_attributes_hook(|attributes| {
            use winit::platform::windows::{CornerPreference, WindowAttributesExtWindows};
            use winit::window::WindowButtons;
            // The guide draws its own title bar, frameless (`no-frame`), DWM still giving it a shadow and round corners.
            if !PLAIN.get() {
                return attributes
                    .with_enabled_buttons(WindowButtons::CLOSE | WindowButtons::MINIMIZE)
                    .with_undecorated_shadow(true)
                    .with_corner_preference(CornerPreference::Round);
            }
            attributes
                .with_transparent(true)
                .with_decorations(false)
                .with_resizable(false)
                .with_skip_taskbar(true)
                .with_undecorated_shadow(false)
                .with_corner_preference(CornerPreference::DoNotRound)
        })
        .select()?;

    // The hook reads which window it makes when the window's adapter is made: by `new`, or else the first `window`.
    PLAIN.set(true);
    let made = Flyout::new().inspect(|ui| {
        ui.window();
    });
    PLAIN.set(false);
    let ui = made?;
    let tray = tray(&panel.computer_name)?;
    // Opened to pair (`--pair`), it shows the code.
    if panel.trust.window().is_some() {
        ui.set_tab(1);
    }

    // Made at the size it keeps, out of sight, to be drawn once there.
    let place = placement(&tray, &ui).ok_or_else(|| anyhow::anyhow!("no monitor for the tray icon"))?;
    ui.window().set_size(PhysicalSize::new(place.width as u32, place.height as u32));
    ui.window().set_position(PhysicalPosition::new(-32000, -32000));

    ui.on_dismiss(|| with_app(close));
    ui.on_quit(|| {
        let _ = slint::quit_event_loop();
    });
    ui.on_reach_changed(|| with_app(clip));
    ui.window().on_close_requested(|| {
        with_app(close);
        CloseRequestResponse::KeepWindowShown
    });
    // The guide opening at launch shows by itself: the panel waits for the icon, as at sign-in.
    let guide_opens = opens_at_launch();
    let opens = !panel.background && !guide_opens;
    // Once drawn out of sight, the window is hidden, and from then on shown and hidden by hand. Its first redraw is
    // the sign, as the rendering notifier is never called on some of Skia's surfaces (the software one); and should
    // that never come either, it is hidden after a while all the same.
    let mut drawn = false;
    ui.window().on_winit_window_event(move |_, event| {
        match event {
            winit::event::WindowEvent::RedrawRequested if !drawn => {
                drawn = true;
                Timer::single_shot(Duration::from_millis(100), move || with_app(|app| primed(app, opens)));
            }
            // A popover closes when something else is clicked.
            winit::event::WindowEvent::Focused(false) => with_app(|app| {
                if app.ui.get_open() {
                    app.blurred_at.set(Some(Instant::now()));
                    close(app);
                }
            }),
            _ => {}
        }
        EventResult::Propagate
    });
    Timer::single_shot(Duration::from_secs(2), move || {
        with_app(|app| {
            if app.window.get().is_none() {
                primed(app, opens);
            }
        })
    });

    let app = Rc::new(App {
        local_name: crate::advertise::local_name(&panel.computer_name),
        panel,
        ui: ui.clone_strong(),
        tray,
        guide: RefCell::new(None),
        window: Cell::new(None),
        on_screen: Cell::new(false),
        blurred_at: Cell::new(None),
        reach: Cell::new(i32::MAX),
        away: Timer::default(),
        shrink: Timer::default(),
        ticker: Timer::default(),
        addresses: RefCell::default(),
        hidden: RefCell::new(advertise::hidden()),
        microphone: RefCell::default(),
        looked_at: Cell::new(None),
        display_installed: Cell::new(false),
        display_needs_admin: Cell::new(false),
        display_install: Cell::default(),
        nat: Cell::new(Some(NatKind::Unknown)),
        service_installed: Cell::new(crate::system::is_agent() || crate::service::is_installed()),
        service_install: Cell::default(),
        install_folder: RefCell::new(crate::install::folder()),
        address_rows: Rc::default(),
        device_rows: Rc::default(),
        code_digits: Rc::default(),
        usage_rows: Rc::default(),
    });
    wire(&ui.global::<Host>(), &ui.global::<Words>(), &app);
    APP.with_borrow_mut(|slot| *slot = Some(Rc::clone(&app)));
    refresh(&app);
    if guide_opens {
        open_guide(&app);
        if let Some(guide) = app.guide.borrow().as_ref().filter(|_| crate::system::is_agent()) {
            guide.set_step(1);
        }
    }
    drop(app);
    std::thread::spawn(watch_events);
    ui.show()?;
    slint::run_event_loop_until_quit()?;
    APP.with_borrow_mut(Option::take);
    Ok(())
}

/// Watches the session's shared events: showing the guide or panel when the host is opened again (`SHOW`), and
/// quitting cleanly when `pinnace-host://disable` turns remote control off (`QUIT`).
fn watch_events() {
    let (Ok(opened), Ok(quit)) = (crate::system::shared_event(SHOW), crate::system::shared_event(QUIT)) else {
        return log::warn!("Couldn't listen for local host commands");
    };
    let events = [opened, quit];
    loop {
        // SAFETY: both events were created above and stay open for the life of the process.
        match unsafe { WaitForMultipleObjects(&events, false, INFINITE) }.0 {
            x if x == WAIT_OBJECT_0.0 => {
                let _ = slint::invoke_from_event_loop(|| {
                    with_app(|app| {
                        if app.guide.borrow().is_some() || !crate::system::is_agent() {
                            return open_guide(app);
                        }
                        open_from_menu(app);
                    })
                });
            }
            x if x == WAIT_OBJECT_0.0 + 1 => {
                let _ = slint::invoke_from_event_loop(|| {
                    let _ = slint::quit_event_loop();
                });
                return;
            }
            _ => return,
        }
    }
}

/// The tray icon and its menu: the panel, adding a device, the welcome guide, the log and Quit.
fn tray(computer_name: &str) -> anyhow::Result<TrayIcon> {
    let open = MenuItem::new(t(T::OpenPanel), true, None);
    let pair = MenuItem::new(t(T::AddNewDevice), true, None);
    let guide = MenuItem::new(t(T::WelcomeGuide), true, None);
    let log = MenuItem::new(t(T::Log), true, None);
    let quit = MenuItem::new(t(T::Quit), true, None);
    let menu = Menu::new();
    menu.append_items(&[&open, &pair, &guide, &PredefinedMenuItem::separator()])?;
    // The system service's log is kept where only it and administrators may read it.
    if !crate::system::is_agent() {
        menu.append(&log)?;
    }
    menu.append(&quit)?;
    let tray = TrayIconBuilder::new()
        .with_icon(tray_icon::Icon::from_rgba(app_icon(32), 32, 32)?)
        .with_tooltip(format!("Pinnace Host · {computer_name}"))
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .build()?;
    // Windows drops messages to a process from one below it unless they are let through: the taskbar's, as the user,
    // telling the service's host, as `SYSTEM`, that its icon was clicked (tray-icon's `WM_USER_TRAYICON`).
    if crate::system::is_agent() {
        // SAFETY: the icon's own window.
        if let Err(error) = unsafe { ChangeWindowMessageFilterEx(HWND(tray.window_handle()), 6002, MSGFLT_ALLOW, None) } {
            log::warn!("The tray icon won't hear clicks: {error}");
        }
    }

    let items: [(MenuId, fn(&App)); 5] = [
        (open.id().clone(), open_from_menu),
        (pair.id().clone(), |app| {
            app.panel.trust.open_pairing_window();
            app.ui.set_tab(1);
            open_from_menu(app);
        }),
        (guide.id().clone(), open_guide),
        (log.id().clone(), |app| {
            let log = app.panel.log_file.to_string_lossy().into_owned();
            if let Err(error) = crate::system::open_for_user(&log) {
                log::warn!("Couldn't open {log}: {error}");
            }
        }),
        (quit.id().clone(), |_| {
            let _ = slint::quit_event_loop();
        }),
    ];
    MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
        let Some(&(_, action)) = items.iter().find(|(id, _)| *id == event.id) else { return };
        let _ = slint::invoke_from_event_loop(move || with_app(action));
    })));
    TrayIconEvent::set_event_handler(Some(|event: TrayIconEvent| {
        if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
            let _ = slint::invoke_from_event_loop(|| with_app(toggle));
        }
    }));
    Ok(tray)
}

/// Gives a window's `Host` the host's words, what doesn't change while it runs, the rows the panel and the guide
/// share, and what its buttons do.
fn wire(host: &Host, words: &Words, app: &App) {
    words.on_lookup(|key| crate::i18n::by_name(&key).map_or(key, |key| t(key).into()));
    words.set_ready(true);
    host.set_computer_name(app.panel.computer_name.as_str().into());
    host.set_listening(app.panel.listening.is_ok());
    if let Err(error) = &app.panel.listening {
        host.set_alert(tf(T::ListenFailed, error).into());
    }
    host.set_version(env!("CARGO_PKG_VERSION").into());
    host.set_local_name(app.local_name.as_str().into());
    host.set_has_cloudflare(app.panel.remote.is_some());
    host.set_addresses(ModelRc::from(Rc::clone(&app.address_rows)));
    host.set_devices(ModelRc::from(Rc::clone(&app.device_rows)));
    host.set_code(ModelRc::from(Rc::clone(&app.code_digits)));
    host.set_usage(ModelRc::from(Rc::clone(&app.usage_rows)));

    host.on_copy(|text| {
        if !crate::clipboard::set_text(&text) {
            log::warn!("Couldn't copy to the clipboard");
        }
    });
    host.on_show_address(|ip, shown| act(move |app| *app.hidden.borrow_mut() = advertise::set_hidden(&ip, !shown)));
    host.on_tailscale_sign_in(|server, key| {
        let typed = |text: SharedString| Some(text.trim().to_owned()).filter(|text| !text.is_empty());
        act(|app| app.panel.tailnet.sign_in(typed(server), typed(key)));
    });
    host.on_tailscale_reopen_page(|| {
        act(|app| {
            let TailnetPhase::SigningIn { page: Some(page) } = app.panel.tailnet.phase() else { return };
            if let Err(error) = crate::system::open_for_user(&page) {
                log::warn!("Couldn't open the sign-in page: {error}");
            }
        })
    });
    host.on_tailscale_sign_out(|| act(|app| app.panel.tailnet.sign_out()));
    host.on_cloudflare_sign_in(|| act_on_cloudflare(|remote| remote.remote.confirm()));
    host.on_cloudflare_cancel(|| act_on_cloudflare(|remote| remote.remote.cancel()));
    host.on_cloudflare_continue(|| act_on_cloudflare(|remote| remote.turn_on()));
    host.on_cloudflare_turn_off(|deleting_database| {
        act_on_cloudflare(move |remote| Arc::clone(&remote.remote).turn_off(deleting_database))
    });
    host.on_set_pays_for_workers(|pays| act(move |_| crate::remote::set_pays_for_workers(pays)));
    host.on_probe(|| act(probe_nat));
    host.on_nat_help(|| open_page(NAT_HELP));
    host.on_get_virtual_cable(|| open_page(VIRTUAL_CABLE));
    host.on_toggle_pairing(|| {
        act(|app| {
            let trust = &app.panel.trust;
            if trust.window().is_some() {
                return trust.close_pairing_window();
            }
            trust.open_pairing_window();
        })
    });
    host.on_rename(|key, name| act(move |app| app.panel.trust.rename(&key, &name)));
    host.on_remove(|key| {
        act(move |app| {
            app.panel.trust.remove(&key);
        })
    });
    host.on_enable_display(|| act(install_display_driver));
    host.on_enable_service(|| act(install_service));
    host.on_choose_install_folder(|| act(choose_install_folder));
    host.on_set_automatic_updates(|on| act(move |_| crate::updater::set_automatic(on)));
    host.on_set_opens_at_startup(|on| act(move |_| crate::service::set_opens_at_startup(on)));
    host.on_check_for_updates(|| act_on_updater(|updater| updater.check(true)));
    host.on_install_update(|| act_on_updater(Updater::install_available));
}

fn open_page(page: &str) {
    if let Err(error) = crate::system::open_for_user(page) {
        log::warn!("Couldn't open {page}: {error}");
    }
}

/// Does what a button asks, then shows what came of it.
fn act(action: impl FnOnce(&App)) {
    with_app(|app| {
        action(app);
        refresh(app);
    });
}

/// Does what a Cloudflare button asks: a build without its OAuth client shows none.
fn act_on_cloudflare(action: impl FnOnce(Arc<CloudflareAccess>)) {
    act(|app| {
        if let Some(remote) = &app.panel.remote {
            action(Arc::clone(remote));
        }
    });
}

/// Does what an update button asks, off the UI thread: it goes online.
fn act_on_updater(action: impl FnOnce(&Updater) + Send + 'static) {
    act(|app| {
        let updater = Arc::clone(&app.panel.updater);
        std::thread::spawn(move || action(&updater));
    });
}

// MARK: What shows

/// Shows the host as it is now, in the panel and the guide alike.
fn refresh(app: &App) {
    if app.looked_at.get().is_none_or(|at| at.elapsed() >= LOOK_AGAIN) {
        *app.addresses.borrow_mut() = advertise::addresses();
        *app.microphone.borrow_mut() = crate::microphone::input();
        let installed = crate::vdisplay::adapter_installed();
        app.display_installed.set(installed);
        app.display_needs_admin.set(
            installed && crate::vdisplay::adapter_disabled_now() && !crate::system::is_elevated(),
        );
        app.looked_at.set(Some(Instant::now()));
    }
    let (lan, addresses) = lan_row(app);
    let (tailnet, tailscale) = tailscale_row(&app.panel);
    let (remote, cloudflare) = app.panel.remote.as_deref().map(|remote| cloudflare_row(remote, &app.panel)).unwrap_or_default();
    let probed = app.nat.get();
    let on_tailscale = matches!(app.panel.tailnet.phase(), TailnetPhase::On(_));
    let on_cloudflare =
        app.panel.remote.as_deref().is_some_and(|remote| matches!(remote.remote.phase(), RemotePhase::On { .. }));
    let words = probed.map(|kind| nat_words(kind, on_tailscale || on_cloudflare));
    let nat = Channel {
        subtitle: t(words.map_or(T::NatProbing, |words| words.0)).into(),
        lit: true,
        warns: words.is_some_and(|words| words.2),
        ..Default::default()
    };
    let nat_detail = SharedString::from(words.map_or("", |words| t(words.1)));
    let (usage, usage_note) =
        app.panel.remote.as_ref().filter(|_| on_cloudflare).map(usage_rows).unwrap_or_default();
    let pays_for_workers = crate::remote::pays_for_workers();
    let services: Vec<&str> = [(on_tailscale, "Tailscale"), (on_cloudflare, "Cloudflare")]
        .into_iter()
        .filter_map(|(on, name)| on.then_some(name))
        .collect();
    let looking = if services.is_empty() { String::new() } else { tf(T::LookingForDevices, services.join(" / ")) };
    let (pairing, code) = pairing_view(&app.panel.trust);
    let [display, service, microphone] = setting_rows(app);
    let (phase, text) = match app.panel.updater.phase() {
        Phase::Idle => (0, String::new()),
        Phase::Checking => (1, String::new()),
        Phase::UpToDate => (2, t(T::UpToDate).to_owned()),
        Phase::Available(version) => (3, tf(T::UpdateTo, version)),
        Phase::Updating(version) => (4, tf(T::UpdatingTo, version)),
        Phase::Failed(why) => (5, why),
    };
    let updates = Updates { automatic: crate::updater::automatic(), phase, text: text.into() };
    let opens_at_startup = crate::service::opens_at_startup();
    sync(&app.address_rows, addresses);
    sync(&app.device_rows, device_rows(&app.panel.trust, on_tailscale, on_cloudflare));
    sync(&app.code_digits, code);
    sync(&app.usage_rows, usage);

    let guide = app.guide.borrow();
    if let Some(guide) = guide.as_ref() {
        guide.set_manual_guide(tf(T::ManualGuide, &lan.copy).into());
    }
    for host in std::iter::once(app.ui.global::<Host>()).chain(guide.iter().map(|guide| guide.global::<Host>())) {
        host.set_lan(lan.clone());
        host.set_tailnet(tailnet.clone());
        host.set_tailscale(tailscale.clone());
        host.set_remote(remote.clone());
        host.set_cloudflare(cloudflare.clone());
        host.set_usage_note(usage_note.as_str().into());
        host.set_pays_for_workers(pays_for_workers);
        host.set_nat(nat.clone());
        host.set_nat_detail(nat_detail.clone());
        host.set_nat_improve(nat.warns && probed != Some(NatKind::Unknown));
        host.set_nat_probing(probed.is_none());
        host.set_show_all_devices(tf(T::ShowAll, app.device_rows.row_count()).into());
        host.set_looking(looking.as_str().into());
        host.set_pairing(pairing.clone());
        host.set_display(display.clone());
        host.set_service(service.clone());
        host.set_microphone(microphone.clone());
        host.set_install_folder(app.install_folder.borrow().display().to_string().into());
        host.set_updates(updates.clone());
        host.set_opens_at_startup(opens_at_startup);
    }
}

/// Brings what shows up to date as it changes while the panel or the guide is on screen, until neither is.
fn keep_fresh(app: &App) {
    if app.ticker.running() {
        return;
    }
    app.ticker.start(TimerMode::Repeated, TICK, || {
        with_app(|app| {
            if !app.on_screen.get() && app.guide.borrow().is_none() {
                app.ticker.stop();
                return;
            }
            refresh(app);
        })
    });
}

/// The local network's row, and its addresses, each given to phones unless the person unchecked it.
fn lan_row(app: &App) -> (Channel, Vec<Address>) {
    let (addresses, hidden) = (app.addresses.borrow(), app.hidden.borrow());
    let active: Vec<&String> = addresses.iter().filter(|ip| !hidden.contains(*ip)).collect();
    let subtitle = match active.as_slice() {
        [] => app.local_name.clone(),
        [ip] => (*ip).clone(),
        [first, rest @ ..] => format!("{first} +{}", rest.len()),
    };
    let channel = Channel {
        subtitle: subtitle.into(),
        lit: app.panel.listening.is_ok(),
        copy: active.first().map_or(app.local_name.as_str(), |ip| ip.as_str()).into(),
        ..Default::default()
    };
    let rows = addresses.iter().map(|ip| Address { ip: ip.as_str().into(), shown: !hidden.contains(ip) }).collect();
    (channel, rows)
}

/// How many other devices are online; with none, that this PC is.
fn online(devices: usize) -> String {
    match devices {
        0 => t(T::Connected).to_owned(),
        count => tf(T::DevicesOnline, count),
    }
}

/// Tailscale's row, held open while signing in, and its controls, as the Mac's `TailscaleSection`.
fn tailscale_row(panel: &Panel) -> (Channel, TailscaleState) {
    let phase = panel.tailnet.phase();
    let busy = matches!(phase, TailnetPhase::SigningIn { .. });
    let failed = matches!(&phase, TailnetPhase::Off { problem: Some(_) });
    let channel = Channel {
        subtitle: match &phase {
            TailnetPhase::On(status) if status.connected => online(status.devices_online as usize),
            TailnetPhase::On(_) => t(T::Reconnecting).to_owned(),
            TailnetPhase::SigningIn { .. } => t(T::Connecting).to_owned(),
            TailnetPhase::Off { problem: None } => t(T::NotConnected).to_owned(),
            TailnetPhase::Off { problem: Some(_) } => t(T::Error).to_owned(),
        }
        .into(),
        lit: matches!(&phase, TailnetPhase::On(status) if status.connected) || busy,
        warns: matches!(&phase, TailnetPhase::On(status) if !status.connected) || failed,
        copy: SharedString::new(),
        held: busy,
    };
    let state = match phase {
        TailnetPhase::Off { problem: None } => TailscaleState::default(),
        TailnetPhase::Off { problem: Some(problem) } => {
            TailscaleState { error: crate::remote::tailnet_failure(&problem).into(), ..Default::default() }
        }
        TailnetPhase::SigningIn { page } => TailscaleState { phase: 1, page: page.is_some(), ..Default::default() },
        TailnetPhase::On(status) => TailscaleState {
            phase: 2,
            summary: if status.connected { status.account.into() } else { t(T::Reconnecting).into() },
            ip: status.ipv4.into(),
            ..Default::default()
        },
    };
    (channel, state)
}

/// Cloudflare's row, held open while something is under way or asked, and its controls, as the Mac's
/// `RemoteSection`. Of the account's other devices, only hosts tell it that they are online, so clients count while
/// connected here.
fn cloudflare_row(remote: &CloudflareAccess, panel: &Panel) -> (Channel, CloudflareState) {
    let (phase, failure) = (remote.remote.phase(), crate::remote::failure(&remote.remote));
    let connecting = matches!(phase, RemotePhase::SigningIn | RemotePhase::SettingUp);
    let failed = matches!(phase, RemotePhase::Off | RemotePhase::Confirming) && failure.is_some();
    let connected = panel.connections.keys();
    let approved = panel.trust.approved();
    let clients = approved.iter().filter(|it| it.services.contains(&Service::Cloudflare) && connected.contains(&it.key));
    let channel = Channel {
        subtitle: match phase {
            RemotePhase::On { hosts_online, .. } => online(hosts_online as usize + clients.count()),
            _ if connecting => t(T::Connecting).to_owned(),
            _ if failed => t(T::Error).to_owned(),
            _ => t(T::NotConnected).to_owned(),
        }
        .into(),
        lit: matches!(phase, RemotePhase::On { .. }) || connecting,
        warns: failed,
        copy: SharedString::new(),
        held: connecting || matches!(phase, RemotePhase::TurningOff | RemotePhase::Confirming),
    };
    let (number, account) = match phase {
        RemotePhase::Off => (0, String::new()),
        RemotePhase::Confirming => (1, String::new()),
        RemotePhase::SigningIn => (2, String::new()),
        RemotePhase::SettingUp => (3, String::new()),
        RemotePhase::On { account_name, .. } => (4, account_name),
        RemotePhase::TurningOff => (5, String::new()),
    };
    (channel, CloudflareState { phase: number, account: account.into(), failure: failure.unwrap_or_default().into() })
}

/// What the Cloudflare account used of its plan, the paid one if the person says it is on that; and while that isn't
/// known, that it is being read or why it couldn't be.
fn usage_rows(remote: &Arc<CloudflareAccess>) -> (Vec<Meter>, String) {
    remote.read_usage();
    let usage = match remote.usage() {
        None => return (Vec::new(), t(T::ReadingUsage).to_owned()),
        Some(Err(error)) => return (Vec::new(), tf(T::UsageFailed, crate::remote::describe(&error))),
        Some(Ok(usage)) => usage,
    };
    let meters = if crate::remote::pays_for_workers() { usage.workers_paid } else { usage.free };
    let rows = meters.iter().map(|meter| {
        let fraction = (meter.used as f32 / meter.limit as f32).min(1.0);
        let percent =
            if meter.used > 0 && fraction < 0.01 { "<1%".to_owned() } else { format!("{:.0}%", fraction * 100.0) };
        Meter {
            title: t(match meter.kind {
                UsageKind::D1Reads => T::UsageD1Reads,
                UsageKind::D1Writes => T::UsageD1Writes,
                UsageKind::TurnTraffic => T::UsageTurnTraffic,
            })
            .into(),
            // Its two blanks come in this order in every language.
            summary: tf(T::UsageSummary, percent).replacen("{}", &crate::i18n::moment(meter.resets), 1).into(),
            fraction,
        }
    });
    (rows.collect(), String::new())
}

/// The pairing window as the panel and the guide show it, as the Mac's `PairingView`, and its code's digits.
fn pairing_view(trust: &Trust) -> (Pairing, Vec<SharedString>) {
    let Some(window) = trust.window() else { return Default::default() };
    let now = SystemTime::now();
    let closes = window.end.duration_since(now).unwrap_or_default().as_secs();
    let closes_in: SharedString = tf(T::ClosesIn, format!("{}:{:02}", closes / 60, closes % 60)).into();
    let digits: Vec<SharedString> = window.code.chars().map(|digit| digit.to_string().into()).collect();
    if let Some(client) = trust.checking() {
        let status = tf(T::Verifying, client.name);
        return (Pairing { phase: 3, status: status.into(), closes_in, ..Default::default() }, digits);
    }
    if window.code_passed {
        let (enter, enter_on) =
            if crate::hello::takes_pin() { (T::EnterPin, T::EnterPinOn) } else { (T::EnterPassword, T::EnterPasswordOn) };
        let status = window.typing_client.map_or_else(|| t(enter).to_owned(), |client| tf(enter_on, client.name));
        return (Pairing { phase: 2, status: status.into(), closes_in, ..Default::default() }, digits);
    }
    let left = window.code_until.duration_since(now).unwrap_or_default().as_secs_f32();
    let status = window.typing_client.map_or_else(|| t(T::EnterCode).to_owned(), |client| tf(T::Typing, client.name));
    let pairing = Pairing {
        phase: 1,
        progress: (left / pairing_code_interval().as_secs_f32()).clamp(0.0, 1.0),
        urgent: left < 5.0,
        status: status.into(),
        closes_in,
    };
    (pairing, digits)
}

/// The devices let in, each with what it is and the services it gets here by: those this PC is on too.
fn device_rows(trust: &Trust, on_tailscale: bool, on_cloudflare: bool) -> Vec<Device> {
    trust
        .approved()
        .iter()
        .map(|device| Device {
            key: device.key.as_str().into(),
            name: device.shown_name().into(),
            own_name: device.name.as_str().into(),
            kind: match device.kind {
                DeviceKind::Iphone => Kind::Iphone,
                DeviceKind::Ipad => Kind::Ipad,
                DeviceKind::Duo => Kind::Duo,
                DeviceKind::Android => Kind::Android,
                DeviceKind::Harmony => Kind::Harmony,
                DeviceKind::Mac => Kind::Mac,
                DeviceKind::Pc => Kind::Pc,
            },
            tailscale: on_tailscale && device.services.contains(&Service::Tailscale),
            cloudflare: on_cloudflare && device.services.contains(&Service::Cloudflare),
        })
        .collect()
}

/// What a paired device is, as the panel and the console list it.
pub fn kind_name(kind: DeviceKind) -> &'static str {
    match kind {
        DeviceKind::Iphone => "iPhone",
        DeviceKind::Ipad => "iPad",
        DeviceKind::Duo => "Duo",
        DeviceKind::Android => "Android",
        DeviceKind::Harmony => "HarmonyOS",
        DeviceKind::Mac => "Mac",
        DeviceKind::Pc => "PC",
    }
}

/// Settings' rows: the virtual display; the system service, which reaches the lock screen and UAC prompts; and the
/// microphone.
fn setting_rows(app: &App) -> [Setting; 3] {
    let installed = app.display_installed.get();
    let display = Setting {
        done: installed,
        // Installing the service puts the driver in too.
        busy: app.display_install.get() == Install::Busy || app.service_install.get() == Install::Busy,
        note: match () {
            _ if app.display_install.get() == Install::Failed && !installed => t(T::DisplayInstallFailed),
            _ if app.display_needs_admin.get() => t(T::DisplayNeedsAdmin),
            _ => "",
        }
        .into(),
        ..Default::default()
    };

    let installed = app.service_installed.get();
    let service = Setting {
        done: installed,
        busy: app.service_install.get() == Install::Busy,
        detail: t(match () {
            _ if crate::system::is_agent() => T::ServiceHowToTurnOff,
            _ if installed => T::ServiceInstalled,
            _ => T::ServiceOff,
        })
        .into(),
        note: if app.service_install.get() == Install::Failed && !installed { t(T::NeedsApproval) } else { "" }.into(),
    };

    let input = app.microphone.borrow();
    let microphone = Setting {
        done: input.is_some(),
        detail: input.as_ref().map_or_else(|| t(T::MicrophoneOff).into(), |input| tf(T::MicrophoneOn, input).into()),
        ..Default::default()
    };
    [display, service, microphone]
}

/// Puts `rows` in `model`, changing only the rows that differ while their count stays, so that what shows them stays
/// as it is: a name being edited, a copy button's check.
fn sync<Row: Clone + PartialEq + 'static>(model: &VecModel<Row>, rows: Vec<Row>) {
    if model.row_count() != rows.len() {
        model.set_vec(rows);
        return;
    }
    rows.into_iter()
        .enumerate()
        .filter(|(index, row)| model.row_data(*index).as_ref() != Some(row))
        .for_each(|(index, row)| model.set_row_data(index, row));
}

// MARK: The panel's window

fn primed(app: &App, opens: bool) {
    if app.window.get().is_some() {
        return;
    }
    let Some(window) = window_of(app.ui.window()) else {
        log::warn!("The panel's window has no Win32 handle");
        return;
    };
    make_plain(window);
    // SAFETY: hides this process's own window.
    unsafe {
        let _ = ShowWindow(window, SW_HIDE);
    }
    app.window.set(Some(window));
    app.ui.set_drawn(true);
    if opens {
        open(app);
    }
}

fn toggle(app: &App) {
    if app.ui.get_open() {
        close(app);
        return;
    }
    if app.blurred_at.get().is_some_and(|at| at.elapsed() < REOPEN_GUARD) {
        return;
    }
    open(app);
}

fn open_from_menu(app: &App) {
    app.blurred_at.set(None);
    open(app);
}

/// Brings the panel in by the tray icon: the window, hidden, goes where the panel rests, made active (so it is never
/// seen inactive), then shows just under the taskbar, which the panel comes up from behind.
fn open(app: &App) {
    app.away.stop();
    // The network may have changed since the panel last opened, as the Mac's.
    probe_nat(app);
    *app.hidden.borrow_mut() = advertise::hidden();
    app.looked_at.set(None);
    refresh(app);
    keep_fresh(app);
    let Some(window) = app.window.get() else { return };
    if !app.on_screen.get() {
        let Some(place) = placement(&app.tray, &app.ui) else { return };
        let under = taskbar_on(place.monitor).unwrap_or(HWND_TOPMOST);
        // The window keeps the size it was drawn at: resting higher, above the overflow flyout, it moves up instead.
        let height = app.ui.window().size().height as i32;
        let y = place.y + place.height - height;
        // SAFETY: moves, activates and shows this process's own window.
        unsafe {
            let _ = SetWindowPos(window, Some(under), place.x, y, place.width, height, SWP_NOACTIVATE);
            let _ = SetForegroundWindow(window);
            let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW;
            let _ = SetWindowPos(window, Some(under), 0, 0, 0, 0, flags);
        }
        app.on_screen.set(true);
        app.reach.set(i32::MAX);
        clip(app);
    }
    app.ui.set_open(true);
}

/// Sends the panel away, and hides its window once it has gone, unless it is opened again on the way.
fn close(app: &App) {
    if !app.ui.get_open() {
        return;
    }
    app.ui.set_open(false);
    app.ui.set_renaming(SharedString::new());
    app.away.start(TimerMode::SingleShot, GOING, || {
        with_app(|app| {
            if app.ui.get_open() {
                return;
            }
            if let Some(window) = app.window.get() {
                // SAFETY: hides this process's own window.
                unsafe {
                    let _ = ShowWindow(window, SW_HIDE);
                }
            }
            app.on_screen.set(false);
        })
    });
}

/// Lets clicks reach the window only from the panel's shadow down, so that what is above the panel takes its own.
/// Growing, the region grows at once; shrinking, it waits for the panel to have shrunk.
fn clip(app: &App) {
    let Some(window) = app.window.get() else { return };
    let scale = app.ui.window().scale_factor();
    let top = (((app.ui.get_reach() - app.ui.get_margin()) * scale).floor() as i32).max(0);
    let set = move || {
        // SAFETY: the system owns the region once it is set; it is this process's own window.
        unsafe {
            SetWindowRgn(window, Some(CreateRectRgn(0, top, 32767, 32767)), false);
        }
        with_app(|app| app.reach.set(top));
    };
    if top <= app.reach.get() {
        app.shrink.stop();
        set();
        return;
    }
    app.shrink.start(TimerMode::SingleShot, RESIZING, set);
}

fn window_of(window: &slint::Window) -> Option<HWND> {
    match window.window_handle().window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(window) => Some(HWND(window.hwnd.get() as *mut _)),
        _ => None,
    }
}

// MARK: Where the window goes

struct Placement {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    monitor: HMONITOR,
}

/// The window, for a taskbar at the bottom: from the top of the work area down to a little past where the panel's
/// bottom rests, room for the panel to come up from; as wide as the panel and its shadow, centered on the icon and kept
/// `GAP` within the work area. The panel rests `GAP` above the taskbar (a bar that hides itself shows while its icon is
/// clicked), or, for an icon tucked into the overflow flyout, above the flyout, which would cover it otherwise. With the
/// flyout closed, the shell gives the rect of its button on the bar.
fn placement(tray: &TrayIcon, ui: &Flyout) -> Option<Placement> {
    let (anchor, monitor, info, scale) = monitor_of(tray)?;
    let px = |points: f32| (points * scale).round() as i32;
    let (panel, margin, gap) = (px(ui.get_panel_width()), px(ui.get_margin()), px(GAP));
    let work = info.rcWork;
    let mut bar = RECT { top: work.bottom, ..Default::default() };
    if let Some(taskbar) = taskbar_on(monitor) {
        // SAFETY: a plain query into a local.
        let _ = unsafe { GetWindowRect(taskbar, &mut bar) };
    }
    // The flyout's window reaches past its card by about `GAP` (room for its shadow), so the panel rests on its edge.
    let rest = (work.bottom.min(bar.top) - gap).min(overflow_at(anchor).map_or(i32::MAX, |flyout| flyout.top));
    let bottom = rest + px(ui.get_slide() + ui.get_margin());
    let left = (anchor.x - panel / 2).min(work.right - panel - gap).max(work.left + gap) - margin;
    Some(Placement { x: left, y: work.top, width: panel + 2 * margin, height: bottom - work.top, monitor })
}

/// The tray icon's middle (the pointer's place, when the shell doesn't say where the icon is), the monitor it is on,
/// that monitor's rects, and its scale.
fn monitor_of(tray: &TrayIcon) -> Option<(POINT, HMONITOR, MONITORINFO, f32)> {
    let anchor = match tray.rect() {
        Some(rect) => {
            let (left, top) = (rect.position.x.round() as i32, rect.position.y.round() as i32);
            POINT { x: left + rect.size.width as i32 / 2, y: top + rect.size.height as i32 / 2 }
        }
        None => {
            let mut pointer = POINT::default();
            // SAFETY: a plain query.
            let _ = unsafe { GetCursorPos(&mut pointer) };
            pointer
        }
    };
    // SAFETY: plain queries, `info` sized as the call wants.
    unsafe {
        let monitor = MonitorFromPoint(anchor, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        let (mut dpi, mut unused) = (96, 96);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut unused);
        Some((anchor, monitor, info, dpi.max(96) as f32 / 96.0))
    }
}

/// The taskbar on `monitor`: the primary one's, or a secondary monitor's own.
fn taskbar_on(monitor: HMONITOR) -> Option<HWND> {
    // SAFETY: plain window queries.
    unsafe {
        let primary = FindWindowExW(None, None, w!("Shell_TrayWnd"), None).ok();
        if let Some(bar) = primary.filter(|bar| MonitorFromWindow(*bar, MONITOR_DEFAULTTONEAREST) == monitor) {
            return Some(bar);
        }
        let mut after = None;
        while let Ok(bar) = FindWindowExW(None, after, w!("Shell_SecondaryTrayWnd"), None) {
            if MonitorFromWindow(bar, MONITOR_DEFAULTTONEAREST) == monitor {
                return Some(bar);
            }
            after = Some(bar);
        }
        None
    }
}

/// The tray's overflow flyout, when it shows around `point`, the icon tucked into it: Windows 11's, or Windows 10's.
fn overflow_at(point: POINT) -> Option<RECT> {
    [w!("TopLevelWindowForOverflowXamlIsland"), w!("NotifyIconOverflowWindow")].into_iter().find_map(|class| {
        let mut rect = RECT::default();
        // SAFETY: plain window queries into a local.
        unsafe {
            let flyout = FindWindowExW(None, None, class, None).ok()?;
            let shows = IsWindowVisible(flyout).as_bool() && GetWindowRect(flyout, &mut rect).is_ok();
            (shows && PtInRect(&rect, point).as_bool()).then_some(rect)
        }
    })
}

// MARK: A plain window

/// The styles that make DWM draw caption buttons or a resizing frame: a flyout has none.
const NO_FRAME: u32 = WS_SYSMENU.0 | WS_MINIMIZEBOX.0 | WS_MAXIMIZEBOX.0 | WS_THICKFRAME.0;

/// Keeps the frame's styles off the window, as winit puts its own styles back now and then.
unsafe extern "system" fn keep_off_frame(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    if message == WM_STYLECHANGING && wparam.0 as i32 == GWL_STYLE.0 {
        // SAFETY: for a style change of GWL_STYLE, Windows passes the change it is about to make.
        let change = unsafe { &mut *(lparam.0 as *mut STYLESTRUCT) };
        change.styleNew &= !NO_FRAME;
    }
    // SAFETY: the message as it came, to the window procedure under this one.
    unsafe { DefSubclassProc(window, message, wparam, lparam) }
}

/// A window DWM draws nothing of its own on: no rounding, border, shadow or caption buttons. The panel draws them.
fn make_plain(window: HWND) {
    // SAFETY: styles and attributes of this process's own window, on its own thread, each value living for its call.
    unsafe {
        let _ = SetWindowSubclass(window, Some(keep_off_frame), 1, 0);
        let style = GetWindowLongPtrW(window, GWL_STYLE);
        SetWindowLongPtrW(window, GWL_STYLE, style & !(NO_FRAME as isize));
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED;
        let _ = SetWindowPos(window, None, 0, 0, 0, 0, flags);
        let corners = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(
            window,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw const corners).cast(),
            size_of_val(&corners) as u32,
        );
        let border = DWMWA_COLOR_NONE;
        let _ = DwmSetWindowAttribute(window, DWMWA_BORDER_COLOR, (&raw const border).cast(), size_of::<u32>() as u32);
        let policy = DWMNCRP_DISABLED;
        let _ =
            DwmSetWindowAttribute(window, DWMWA_NCRENDERING_POLICY, (&raw const policy).cast(), size_of_val(&policy) as u32);
    }
}

// MARK: The welcome guide

/// Whether the guide opens at launch: always for the program downloaded, which installs the host from it, and for the
/// installed host until it was finished once. That one keeps its data apart, as `SYSTEM`, so its first start, as the
/// guide installs it, opens the guide again, where it was.
fn opens_at_launch() -> bool {
    !crate::system::is_agent() || !finished_marker().exists()
}

fn finished_marker() -> PathBuf {
    crate::system::data_dir().join("setup-finished")
}

/// Opens the welcome guide, as the Mac's `SetupView`, in the middle of the screen the tray icon is on; or brings it
/// forward, when it shows.
fn open_guide(app: &App) {
    if let Some(guide) = app.guide.borrow().as_ref() {
        guide.window().with_winit_window(|window| window.focus_window());
        return;
    }
    let guide = match Guide::new() {
        Ok(guide) => guide,
        Err(error) => {
            log::warn!("The welcome guide won't open: {error}");
            return;
        }
    };
    wire(&guide.global::<Host>(), &guide.global::<Words>(), app);
    guide.set_download_code(download_code());
    if let Some(shield) = uac_shield() {
        guide.set_shield(shield);
    }
    if let Some((_, _, info, scale)) = monitor_of(&app.tray) {
        let work = info.rcWork;
        let (width, height) = ((GUIDE.0 * scale).round() as i32, (GUIDE.1 * scale).round() as i32);
        let (x, y) = (work.left + (work.right - work.left - width) / 2, work.top + (work.bottom - work.top - height) / 2);
        guide.window().set_position(PhysicalPosition::new(x, y));
    }
    guide.on_finish(|| with_app(finish_guide));
    // Its title bar: held, it moves the window; its buttons do what the system's would, Close as the system's Close.
    let on_window = |action: fn(&slint::Window)| {
        let weak = guide.as_weak();
        move || action(weak.unwrap().window())
    };
    guide.on_drag(on_window(|window| {
        let _ = window.with_winit_window(|window| window.drag_window());
    }));
    guide.on_minimize(on_window(|window| window.set_minimized(true)));
    guide.on_dismiss(on_window(|window| window.dispatch_event(slint::platform::WindowEvent::CloseRequested)));
    guide.window().on_close_requested(|| {
        let_guide_go();
        CloseRequestResponse::HideWindow
    });
    *app.guide.borrow_mut() = Some(guide.clone_strong());
    refresh(app);
    keep_fresh(app);
    if let Err(error) = guide.show() {
        log::warn!("The welcome guide won't show: {error}");
        let_guide_go();
    }
}

/// Done: the guide won't open at launch again.
fn finish_guide(app: &App) {
    let Some(guide) = app.guide.borrow().as_ref().map(|guide| guide.clone_strong()) else { return };
    if let Err(error) = std::fs::write(finished_marker(), b"") {
        log::warn!("The welcome guide will open again: {error}");
    }
    let _ = guide.hide();
    let_guide_go();
}

/// Lets the guide go once the event loop is past what its window is doing.
fn let_guide_go() {
    Timer::single_shot(Duration::ZERO, || with_app(|app| drop(app.guide.take())));
}

/// The download page as a QR code, a module a pixel with a quiet zone of four, scaled when drawn.
fn download_code() -> Image {
    let code = qrcode::QrCode::with_error_correction_level(DOWNLOAD, qrcode::EcLevel::M).expect("the page fits a code");
    let width = code.width();
    let side = width + 8;
    let mut image = SharedPixelBuffer::<Rgba8Pixel>::new(side as u32, side as u32);
    let pixels = image.make_mut_slice();
    pixels.fill(Rgba8Pixel::new(255, 255, 255, 255));
    for (index, color) in code.to_colors().into_iter().enumerate() {
        if color == qrcode::Color::Dark {
            let (x, y) = (index % width + 4, index / width + 4);
            pixels[y * side + x] = Rgba8Pixel::new(0, 0, 0, 255);
        }
    }
    Image::from_rgba8(image)
}

/// Windows' own UAC shield, the size it draws small icons.
fn uac_shield() -> Option<Image> {
    let mut stock = SHSTOCKICONINFO { cbSize: size_of::<SHSTOCKICONINFO>() as u32, ..Default::default() };
    let mut icon = ICONINFO::default();
    // SAFETY: the icon Windows hands over, and the two bitmaps read from it, are released on every path.
    let (width, height, bgra) = unsafe {
        SHGetStockIconInfo(SIID_SHIELD, SHGSI_ICON | SHGSI_SMALLICON, &mut stock).ok()?;
        let read = GetIconInfo(stock.hIcon, &mut icon);
        let _ = DestroyIcon(stock.hIcon);
        read.ok()?;
        let dc = CreateCompatibleDC(None);
        let pixels = crate::launcher::bitmap_pixels(dc, icon.hbmColor);
        let _ = DeleteDC(dc);
        let _ = DeleteObject(icon.hbmColor.into());
        let _ = DeleteObject(icon.hbmMask.into());
        pixels?
    };
    let rgba: Vec<u8> = bgra.chunks(4).flat_map(|pixel| [pixel[2], pixel[1], pixel[0], pixel[3]]).collect();
    Some(Image::from_rgba8(SharedPixelBuffer::clone_from_slice(&rgba, width as u32, height as u32)))
}

// MARK: How this network treats punching from afar

/// What the panel says of `kind`, what that means for reaching the PC from afar, and whether it warns. With neither
/// Tailscale nor Cloudflare on (`relays`), only the local network reaches the PC, whatever the NAT. A probe that failed
/// reads as `Unknown`, and says so.
fn nat_words(kind: NatKind, relays: bool) -> (T, T, bool) {
    match kind {
        NatKind::Blocked => (T::NatBlocked, T::NatBlockedDetail, true),
        NatKind::Unknown => (T::NatProbeFailed, T::NatProbeFailedDetail, true),
        _ if !relays => (T::ReachLanOnly, T::ReachLanOnlyDetail, false),
        NatKind::Open => (T::NatOpen, T::NatOpenDetail, false),
        NatKind::Cone => (T::NatCone, T::NatConeDetail, false),
        NatKind::Symmetric => (T::NatSymmetric, T::NatSymmetricDetail, true),
    }
}

/// Maps the NAT with the public STUN servers, as each time the panel opens, unless a probe runs already.
fn probe_nat(app: &App) {
    // Taken, it reads as probing until the probe ends.
    if app.nat.take().is_none() {
        return;
    }
    tokio::spawn(async {
        let nat = pinnace_protocol::nat::probe_nat().await.map_or(NatKind::Unknown, |report| report.kind);
        let _ = slint::invoke_from_event_loop(move || act(|app| app.nat.set(Some(nat))));
    });
}

// MARK: Installing

/// Asks, over the guide, for the folder to install the host in: a `Pinnace` folder in the one chosen.
fn choose_install_folder(app: &App) {
    let owner = app.guide.borrow().as_ref().and_then(|guide| window_of(guide.window()));
    let start = app.install_folder.borrow().clone();
    // The dialog is modal: what happens while it is up may come back to the app, which holds no borrow meanwhile.
    match pick_folder(owner, &start) {
        Ok(chosen) => *app.install_folder.borrow_mut() = crate::install::within(&chosen),
        Err(error) if error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) => {}
        Err(error) => log::warn!("Couldn't choose a folder: {error}"),
    }
}

/// The shell's folder picker, opened at the folder holding `start`, which needn't exist yet.
fn pick_folder(owner: Option<HWND>, start: &std::path::Path) -> windows::core::Result<PathBuf> {
    // SAFETY: COM is set up on this thread before the dialog is made; the path it hands back is freed once copied.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(dialog.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)?;
        if let Some(parent) = start.parent()
            && let Ok(item) =
                SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(parent.as_os_str()), None::<&IBindCtx>)
        {
            dialog.SetFolder(&item)?;
        }
        dialog.Show(owner)?;
        let path = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let chosen = PathBuf::from(std::ffi::OsString::from_wide(path.as_wide()));
        CoTaskMemFree(Some(path.0.cast_const().cast()));
        Ok(chosen)
    }
}

/// Installs the host in the folder chosen and starts its system service (`install`), then quits: the service starts
/// the installed host, as `SYSTEM`, which takes the port this one leaves and opens the guide again where it was.
fn install_service(app: &App) {
    app.service_install.set(Install::Busy);
    let arguments = format!("{} \"{}\"", crate::install::INSTALL, app.install_folder.borrow().display());
    as_administrator(arguments, "the system service", |app, installed| {
        if installed {
            log::info!("Installed; this host quits for the service's");
            std::process::exit(0);
        }
        app.service_install.set(Install::Failed);
        app.service_installed.set(crate::service::is_installed());
    });
}

/// Installs the virtual display driver this host carries; driver.log says why it failed.
fn install_display_driver(app: &App) {
    app.display_install.set(Install::Busy);
    as_administrator("--install-display-driver".into(), "the virtual display driver", |app, installed| {
        app.display_install.set(if installed { Install::Idle } else { Install::Failed });
        // Whether the driver is in is looked at again now, not when it would be next.
        app.looked_at.set(None);
    });
}

/// Runs this program with `arguments` as an administrator, which Windows asks to approve, away from the UI thread;
/// then, back on it, `done` with whether it installed `what`.
fn as_administrator(arguments: String, what: &'static str, done: impl FnOnce(&App, bool) + Send + 'static) {
    std::thread::spawn(move || {
        let ran = std::env::current_exe()
            .map_err(anyhow::Error::from)
            .and_then(|program| crate::system::run_as_administrator(&program, &arguments));
        match &ran {
            Ok(0) => {}
            Ok(code) => log::warn!("Installing {what} failed ({code})"),
            Err(error) => log::warn!("Installing {what} failed: {error}"),
        }
        let installed = matches!(ran, Ok(0));
        let _ = slint::invoke_from_event_loop(move || act(|app| done(app, installed)));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_download_code_reads_as_the_page() {
        let code = qrcode::QrCode::with_error_correction_level(DOWNLOAD, qrcode::EcLevel::M).unwrap();
        assert_eq!(code.width(), 25, "a version 2 code, which scans from across a desk");
    }
}
