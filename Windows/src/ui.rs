//! The host's tray icon and its panel, as the Mac host's menu bar item and popover (`HostPanel`): Connections (the
//! local network's addresses, and who shows this PC), Devices (pairing a new one with its six-digit code, renaming and
//! removing those paired) and Settings (opening at sign-in, the virtual display, the sign-in password, the log).
//!
//! A left click on the icon opens the panel by the tray; it closes when it loses focus, as a popover does. The icon's
//! menu opens it, adds a device and quits. The panel is a flyout as the system's own (Quick Settings): no title bar,
//! the acrylic Windows 11 gives transient surfaces, rounded corners, by the icon, sliding in from the taskbar.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Color32, ColorImage, CornerRadius, Layout, Margin, RichText, Sense, TextureHandle, TextureOptions, Vec2,
    ViewportCommand, emath::TSTransform,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetWindowRect, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos,
};
use windows::core::BOOL;

use crate::i18n::{T, t, tf};
use crate::server::Host;
use crate::trust::{self, CodeSchedule, Trust};

mod setup;

/// The panel's width, as the Mac's popover, and its height.
const SIZE: [f32; 2] = [340.0, 540.0];
/// A click on the icon just after the panel closed for losing focus to that click leaves it closed.
const REOPEN_GUARD: Duration = Duration::from_millis(400);
/// How long the panel's content takes to slide in, and how far it comes, as the system's flyouts.
const OPEN_ANIMATION: Duration = Duration::from_millis(200);
const SLIDE: f32 = 16.0;
/// The room between the panel and the taskbar or the screen's edge, in points: Quick Settings'.
const GAP: i32 = 12;

/// What the panel shows and acts on.
pub struct Panel {
    pub host: Arc<Host>,
    pub trust: Arc<Trust>,
    /// The port listened on, or why nothing is.
    pub listening: Result<u16, String>,
    pub computer_name: String,
    /// Tailscale, for reaching this PC from afar.
    pub tailnet: Arc<crate::tailnet::Access>,
    /// Cloudflare, for reaching this PC from afar through the person's own account; none in a build without its
    /// OAuth client.
    pub remote: Option<Arc<crate::remote::Access>>,
    /// Started at sign-in: the panel stays closed until the icon is clicked.
    pub background: bool,
    pub log_file: std::path::PathBuf,
}

/// Runs the tray icon and its panel on this thread until Quit.
pub fn run(panel: Panel) -> anyhow::Result<()> {
    let (icon_rgba, icon_size) = (app_icon(64), 64);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Pinnace Host")
            .with_inner_size(SIZE)
            // A flyout: the system's acrylic shows through where the panel draws nothing.
            .with_decorations(false)
            .with_transparent(true)
            .with_resizable(false)
            .with_maximize_button(false)
            .with_minimize_button(false)
            .with_taskbar(false)
            .with_always_on_top()
            .with_visible(!panel.background)
            .with_icon(Arc::new(egui::IconData { rgba: icon_rgba, width: icon_size, height: icon_size })),
        centered: true,
        ..Default::default()
    };
    eframe::run_native("Pinnace Host", options, Box::new(|cc| Ok(Box::new(App::new(cc, panel)?))))
        .map_err(|error| anyhow::anyhow!("the panel won't open: {error}"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Connections,
    Devices,
    Settings,
}

/// What the tray icon and its menu ask, from their own threads.
#[derive(Clone, Copy)]
enum Action {
    Toggle,
    Show,
    Pair,
    Setup,
    Quit,
}

/// Whether the host opens at sign-in, as last looked at, and a change to it on its way.
#[derive(Default)]
struct Autostart {
    on: Option<bool>,
    busy: bool,
    failed: bool,
}

struct App {
    panel: Panel,
    tab: Tab,
    tray: TrayIcon,
    actions: Arc<Mutex<Vec<Action>>>,
    window: Option<isize>,
    /// The system's acrylic is behind the panel, so it draws no background of its own.
    acrylic: bool,
    /// Whether the window's frame was last made dark, as the theme.
    dark: Option<bool>,
    visible: bool,
    /// When the panel last opened, for its content sliding in, and which way it comes from: the taskbar's side.
    opened_at: Instant,
    slide_from: Vec2,
    /// When the panel last closed for losing focus.
    blurred_at: Option<Instant>,
    /// The panel had focus since it last opened, so losing it closes it.
    focused: bool,
    quitting: bool,
    /// The first frame went: eframe shows the window after it whatever it was built as, so a panel meant to stay
    /// closed is hidden again then.
    started: bool,
    icon: TextureHandle,
    addresses: Vec<String>,
    addresses_at: Instant,
    /// The device being renamed, and the name typed so far.
    renaming: Option<(String, String)>,
    /// What was copied last, and when, for the button's "Copied".
    copied: Option<(String, Instant)>,
    autostart: Arc<Mutex<Autostart>>,
    /// Whether the system service is installed, as last looked at, and turning it on under way or failed.
    service: Arc<Mutex<ServiceSetup>>,
    /// The welcome guide's window, while it shows.
    setup: Option<setup::Setup>,
    /// The virtual display driver being installed, from the guide or Settings.
    display_install: Arc<Mutex<setup::DisplayInstall>>,
}

#[derive(Default)]
struct ServiceSetup {
    installed: Option<bool>,
    busy: bool,
    failed: bool,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, panel: Panel) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let actions: Arc<Mutex<Vec<Action>>> = Arc::default();
        let open = MenuItem::new(t(T::OpenPanel), true, None);
        let pair = MenuItem::new(t(T::AddNewDevice), true, None);
        let guide = MenuItem::new(t(T::SetupGuide), true, None);
        let quit = MenuItem::new(t(T::Quit), true, None);
        let menu = Menu::new();
        menu.append_items(&[&open, &pair, &guide, &PredefinedMenuItem::separator(), &quit])?;
        let tray = TrayIconBuilder::new()
            .with_icon(tray_icon::Icon::from_rgba(app_icon(32), 32, 32)?)
            .with_tooltip(format!("Pinnace Host · {}", panel.computer_name))
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .build()?;

        let ids = (open.id().clone(), pair.id().clone(), quit.id().clone(), guide.id().clone());
        let (to_menu, ctx) = (Arc::clone(&actions), cc.egui_ctx.clone());
        MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
            let action = if event.id == ids.0 {
                Action::Show
            } else if event.id == ids.1 {
                Action::Pair
            } else if event.id == ids.2 {
                Action::Quit
            } else if event.id == ids.3 {
                Action::Setup
            } else {
                return;
            };
            to_menu.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).push(action);
            ctx.request_repaint();
        })));
        let (to_icon, ctx) = (Arc::clone(&actions), cc.egui_ctx.clone());
        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                to_icon.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).push(Action::Toggle);
                ctx.request_repaint();
            }
        }));

        let window = cc.window_handle().ok().and_then(|handle| match handle.as_raw() {
            RawWindowHandle::Win32(window) => Some(window.hwnd.get()),
            _ => None,
        });
        let acrylic = window.is_some_and(|window| make_flyout(HWND(window as *mut _)));
        let icon = cc.egui_ctx.load_texture(
            "app-icon",
            ColorImage::from_rgba_unmultiplied([64, 64], &app_icon(64)),
            TextureOptions::LINEAR,
        );
        let autostart: Arc<Mutex<Autostart>> = Arc::default();
        let service: Arc<Mutex<ServiceSetup>> = Arc::default();
        // The system service starts its host itself: opening at sign-in is for a host the user runs.
        if !crate::system::is_agent() {
            look_at_autostart(Arc::clone(&autostart), cc.egui_ctx.clone());
            look_at_service(Arc::clone(&service), cc.egui_ctx.clone());
        }
        // The guide opening at launch shows by itself: the panel waits for the icon, as at sign-in.
        let setup = setup::Setup::opens_at_launch().then(setup::Setup::new);
        Ok(App {
            visible: !panel.background && setup.is_none(),
            started: false,
            // Opened to pair (`--pair`), it shows the code.
            tab: if panel.trust.is_pairing_open() { Tab::Devices } else { Tab::Connections },
            panel,
            tray,
            actions,
            window,
            acrylic,
            dark: None,
            opened_at: Instant::now(),
            slide_from: Vec2::ZERO,
            blurred_at: None,
            focused: false,
            quitting: false,
            icon,
            addresses: addresses(),
            addresses_at: Instant::now(),
            renaming: None,
            copied: None,
            autostart,
            service,
            setup,
            display_install: Arc::default(),
        })
    }

    fn show(&mut self, ctx: &egui::Context) {
        if let Some(window) = self.window {
            let icon = self.tray.rect().map(|rect| {
                let (left, top) = (rect.position.x.round() as i32, rect.position.y.round() as i32);
                RECT { left, top, right: left + rect.size.width as i32, bottom: top + rect.size.height as i32 }
            });
            self.slide_from = place_by_tray(HWND(window as *mut _), icon);
        }
        ctx.send_viewport_cmd(ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(ViewportCommand::Focus);
        self.visible = true;
        self.opened_at = Instant::now();
        self.focused = false;
        self.addresses = addresses();
        self.addresses_at = Instant::now();
        ctx.request_repaint();
    }

    fn hide(&mut self, ctx: &egui::Context) {
        ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        self.visible = false;
        self.renaming = None;
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let actions = std::mem::take(&mut *self.actions.lock().unwrap_or_else(|poisoned| poisoned.into_inner()));
        for action in actions {
            match action {
                Action::Toggle if self.visible => self.hide(ctx),
                Action::Toggle => {
                    if !self.blurred_at.is_some_and(|at| at.elapsed() < REOPEN_GUARD) {
                        self.show(ctx);
                    }
                }
                Action::Show => self.show(ctx),
                Action::Pair => {
                    self.panel.trust.open_pairing_window();
                    self.tab = Tab::Devices;
                    self.show(ctx);
                }
                Action::Setup => {
                    if self.setup.is_none() {
                        self.setup = Some(setup::Setup::new());
                    }
                }
                Action::Quit => {
                    self.quitting = true;
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
        }
        if !self.started {
            self.started = true;
            if !self.visible {
                ctx.send_viewport_cmd(ViewportCommand::Visible(false));
            }
        }
        self.show_setup(ctx);
        // The acrylic's tint and the frame follow the theme.
        let dark = ctx.theme() == egui::Theme::Dark;
        if self.dark != Some(dark) {
            if let Some(window) = self.window {
                set_dark_frame(HWND(window as *mut _), dark);
            }
            self.dark = Some(dark);
        }
        if ctx.input(|input| input.viewport().close_requested()) && !self.quitting {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.hide(ctx);
        }
        // A popover closes when something else is clicked.
        let focused = ctx.input(|input| input.viewport().focused);
        if self.visible {
            match focused {
                Some(true) => self.focused = true,
                Some(false) if self.focused => {
                    self.blurred_at = Some(Instant::now());
                    self.hide(ctx);
                }
                _ => {}
            }
        }
        if self.visible && self.addresses_at.elapsed() >= Duration::from_secs(2) {
            self.addresses = addresses();
            self.addresses_at = Instant::now();
        }
    }

    /// Clear where the acrylic is, so it shows through.
    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        if self.acrylic { [0.0; 4] } else { visuals.panel_fill.to_normalized_gamma_f32() }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // The content slides in from the taskbar and fades in, as the system's flyouts.
        let progress = (self.opened_at.elapsed().as_secs_f32() / OPEN_ANIMATION.as_secs_f32()).min(1.0);
        let eased = 1.0 - (1.0 - progress).powi(3);
        if progress < 1.0 {
            ui.ctx().request_repaint();
        }
        ui.multiply_opacity(eased);
        let slide = TSTransform::from_translation(self.slide_from * (1.0 - eased) * SLIDE);
        ui.with_visual_transform(slide, |ui| self.contents(ui));
        // The code's countdown moves, and who shows the PC changes.
        ui.ctx().request_repaint_after(Duration::from_millis(if self.panel.trust.is_pairing_open() { 100 } else { 1000 }));
    }
}

impl App {
    fn contents(&mut self, ui: &mut egui::Ui) {
        let fill = if self.acrylic { Color32::TRANSPARENT } else { ui.visuals().panel_fill };
        egui::Frame::central_panel(ui.style()).fill(fill).inner_margin(Margin::symmetric(14, 12)).show(ui, |ui| {
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
            self.header(ui);
            self.tabs(ui);
            let footer_height = 30.0;
            egui::ScrollArea::vertical()
                .max_height(ui.available_height() - footer_height)
                .auto_shrink([false, false])
                .show(ui, |ui| match self.tab {
                    Tab::Connections => self.connections(ui),
                    Tab::Devices => self.devices(ui),
                    Tab::Settings => self.settings(ui),
                });
            ui.separator();
            ui.horizontal(|ui| {
                ui.weak(RichText::new(concat!("v", env!("CARGO_PKG_VERSION"))).monospace().size(11.0));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add(egui::Button::new(RichText::new(t(T::Quit)).size(12.0)).frame(false)).clicked() {
                        self.quitting = true;
                        ui.ctx().send_viewport_cmd(ViewportCommand::Close);
                    }
                });
            });
        });
    }

    // MARK: Sections

    fn header(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.image((self.icon.id(), Vec2::splat(26.0)));
            ui.label(RichText::new(&self.panel.computer_name).strong().size(14.0));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let (color, label, tooltip) = match &self.panel.listening {
                    Ok(port) => (Color32::from_rgb(52, 199, 89), format!(":{port}"), tf(T::RunningOnPort, port)),
                    Err(error) => (Color32::from_rgb(255, 69, 58), t(T::StatusError).to_owned(), tf(T::ListenFailed, error)),
                };
                ui.label(RichText::new(label).monospace().size(11.5).weak()).on_hover_text(&tooltip);
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                ui.painter().circle_filled(rect.center(), 3.5, color);
            });
        });
    }

    fn tabs(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let width = (ui.available_width() - 2.0 * ui.spacing().item_spacing.x) / 3.0;
            for (tab, title) in [
                (Tab::Connections, T::TabConnections),
                (Tab::Devices, T::TabDevices),
                (Tab::Settings, T::TabSettings),
            ] {
                let selected = self.tab == tab;
                let button = egui::Button::selectable(selected, RichText::new(t(title)).size(12.5))
                    .min_size(Vec2::new(width, 26.0));
                if ui.add(button).clicked() {
                    self.tab = tab;
                    self.renaming = None;
                }
            }
        });
        ui.add_space(2.0);
    }

    fn connections(&mut self, ui: &mut egui::Ui) {
        caption(ui, t(T::LocalNetwork));
        card(ui, |ui| {
            if self.addresses.is_empty() {
                ui.weak(t(T::NoLocalNetwork));
            }
            let local_name = format!("{}.local", self.panel.computer_name);
            let rows: Vec<String> = self.addresses.iter().cloned().chain(std::iter::once(local_name)).collect();
            for (index, row) in rows.iter().enumerate() {
                if index > 0 {
                    ui.separator();
                }
                ui.horizontal(|ui| {
                    ui.label(RichText::new(row).monospace().size(12.5));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| self.copy_button(ui, row));
                });
            }
        });

        caption(ui, t(T::ShowingThisPc));
        let viewers = self.panel.host.hub.viewers();
        card(ui, |ui| {
            if viewers.is_empty() {
                ui.weak(t(T::NobodyShowing));
            }
            for (index, (name, operates)) in viewers.iter().enumerate() {
                if index > 0 {
                    ui.separator();
                }
                ui.horizontal(|ui| {
                    ui.label(RichText::new(name).size(12.5));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let (text, color) = if *operates {
                            (t(T::Operating), Color32::from_rgb(52, 199, 89))
                        } else {
                            (t(T::Watching), ui.visuals().weak_text_color())
                        };
                        ui.label(RichText::new(text).size(11.5).color(color));
                    });
                });
            }
        });
    }

    fn devices(&mut self, ui: &mut egui::Ui) {
        let trust = Arc::clone(&self.panel.trust);
        let open = trust.is_pairing_open();
        ui.horizontal(|ui| {
            ui.label(RichText::new(t(T::PairedDevices)).size(11.5).weak());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = if open { t(T::Cancel) } else { t(T::AddNewDeviceButton) };
                let link = egui::Button::new(RichText::new(label).size(12.0).color(ui.visuals().hyperlink_color)).frame(false);
                if ui.add(link).clicked() {
                    if open {
                        trust.close_pairing_window();
                    } else {
                        trust.open_pairing_window();
                    }
                }
            });
        });
        if let Some(view) = trust.window_view() {
            card(ui, |ui| pairing(ui, &view));
        }
        let devices = trust.approved();
        card(ui, |ui| {
            if devices.is_empty() {
                ui.weak(t(T::NoDevices));
            }
            for (index, device) in devices.iter().enumerate() {
                if index > 0 {
                    ui.separator();
                }
                ui.horizontal(|ui| {
                    let editing = self.renaming.as_ref().is_some_and(|(key, _)| *key == device.key);
                    if editing {
                        let mut commit = false;
                        let mut cancel = false;
                        if let Some((_, draft)) = self.renaming.as_mut() {
                            let field = ui.add(
                                egui::TextEdit::singleline(draft).hint_text(&device.name).desired_width(ui.available_width() - 70.0),
                            );
                            field.request_focus();
                            commit = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                            cancel = ui.input(|input| input.key_pressed(egui::Key::Escape));
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.small_button("✕").on_hover_text(t(T::Cancel)).clicked() {
                                cancel = true;
                            }
                            if ui.small_button("✔").on_hover_text(t(T::SaveName)).clicked() {
                                commit = true;
                            }
                        });
                        if commit {
                            if let Some((key, draft)) = self.renaming.take() {
                                trust.rename(&key, &draft);
                            }
                        } else if cancel {
                            self.renaming = None;
                        }
                    } else {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            ui.label(RichText::new(device.shown_name()).size(12.5));
                            ui.weak(RichText::new(trust::kind_name(device.kind)).size(10.5));
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.small_button("✕").on_hover_text(t(T::Remove)).clicked() {
                                trust.remove(&device.key);
                            }
                            if ui.small_button("✏").on_hover_text(t(T::Rename)).clicked() {
                                self.renaming = Some((device.key.clone(), device.shown_name().to_owned()));
                            }
                        });
                    }
                });
            }
        });
    }

    fn settings(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        caption(ui, t(T::SystemService));
        card(ui, |ui| self.system_service(ui));

        if !crate::system::is_agent() {
            caption(ui, t(T::General));
            card(ui, |ui| {
                let (on, busy, failed) = {
                    let autostart = self.autostart.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    (autostart.on, autostart.busy, autostart.failed)
                };
                ui.horizontal(|ui| {
                    ui.label(RichText::new(t(T::OpenAtLogin)).size(12.5));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if busy || on.is_none() {
                            ui.spinner();
                        } else {
                            let mut wanted = on == Some(true);
                            if ui.add(toggle(&mut wanted)).changed() {
                                change_autostart(Arc::clone(&self.autostart), ctx.clone(), wanted);
                            }
                        }
                    });
                });
                if failed {
                    ui.label(RichText::new(t(T::NeedsApproval)).size(11.0).color(Color32::from_rgb(255, 159, 10)));
                }
            });
        }

        caption(ui, "Tailscale");
        card(ui, |ui| tailscale(ui, &self.panel.tailnet));

        if let Some(remote) = self.panel.remote.clone() {
            caption(ui, "Cloudflare");
            card(ui, |ui| cloudflare(ui, &remote));
        }

        caption(ui, t(T::VirtualDisplay));
        card(ui, |ui| {
            let (text, warn) = if self.panel.host.hub.has_display() {
                (t(T::DisplayInUse), false)
            } else if !crate::vdisplay::adapter_installed() {
                (t(T::DisplayMissing), true)
            } else if crate::vdisplay::adapter_disabled_now() && !crate::autostart::is_elevated() {
                (t(T::DisplayNeedsAdmin), true)
            } else {
                (t(T::DisplayIdle), false)
            };
            status_line(ui, text, warn);
            // The driver this host carries, installed through a UAC prompt.
            if !crate::vdisplay::adapter_installed() {
                setup::display_driver_row(ui, &self.display_install);
            }
        });

        caption(ui, t(T::Password));
        card(ui, |ui| {
            status_line(ui, t(T::PasswordAsked), false);
        });

        caption(ui, t(T::Log));
        card(ui, |ui| {
            ui.horizontal(|ui| {
                let path = self.panel.log_file.display().to_string();
                ui.add(egui::Label::new(RichText::new(&path).monospace().size(10.5).weak()).truncate());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    // The system service's log is kept where only it and administrators may read it.
                    if !crate::system::is_agent() && ui.button(t(T::Open)).clicked() {
                        open_file(&self.panel.log_file);
                    }
                });
            });
        });
    }

    /// The system service: on, as in this host it starts, or a button that turns it on, as an administrator.
    fn system_service(&mut self, ui: &mut egui::Ui) {
        if crate::system::is_agent() {
            status_line(ui, t(T::ServiceOn), false);
            ui.label(RichText::new(t(T::ServiceHowToTurnOff)).size(10.5).weak());
            return;
        }
        let (installed, busy, failed) = {
            let service = self.service.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            (service.installed, service.busy, service.failed)
        };
        ui.horizontal(|ui| {
            let text = if installed == Some(true) { t(T::ServiceInstalled) } else { t(T::ServiceOff) };
            status_line(ui, text, false);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if busy || installed.is_none() {
                    ui.spinner();
                } else if installed == Some(false) && ui.button(t(T::ServiceTurnOn)).clicked() {
                    turn_on_service(Arc::clone(&self.service), ui.ctx().clone());
                }
            });
        });
        if failed {
            ui.label(RichText::new(t(T::NeedsApproval)).size(11.0).color(Color32::from_rgb(255, 159, 10)));
        }
    }

    fn copy_button(&mut self, ui: &mut egui::Ui, text: &str) {
        let copied = self.copied.as_ref().is_some_and(|(what, at)| what == text && at.elapsed() < Duration::from_secs(2));
        let label = if copied { t(T::Copied) } else { t(T::Copy) };
        if ui.small_button(label).clicked() {
            ui.ctx().copy_text(text.to_owned());
            self.copied = Some((text.to_owned(), Instant::now()));
        }
    }
}

/// The six digits in two groups of three over the code's countdown, and what the device is doing.
fn pairing(ui: &mut egui::Ui, view: &trust::WindowView) {
    let now = Instant::now();
    ui.vertical_centered(|ui| {
        if view.code_passed {
            ui.add_space(6.0);
            let text = match &view.typing_client {
                Some(name) => tf(T::EnterPasswordOn, name),
                None => t(T::EnterPassword).to_owned(),
            };
            ui.label(RichText::new(format!("🔒  {text}")).size(12.0).weak());
            ui.add_space(6.0);
        } else {
            // Each digit in a box of its own, drawn at a fixed size.
            let (digit, gap, between) = (Vec2::new(30.0, 38.0), 10.0, 5.0);
            let width = 6.0 * digit.x + 4.0 * between + gap;
            let (row, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), digit.y), Sense::hover());
            let mut x = row.center().x - width / 2.0;
            for (index, character) in view.code.chars().enumerate() {
                if index == 3 {
                    x += gap - between;
                }
                let rect = egui::Rect::from_min_size(egui::pos2(x, row.top()), digit);
                ui.painter().rect_filled(rect, 7.0, ui.visuals().extreme_bg_color);
                ui.painter().text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    character,
                    egui::FontId::monospace(21.0),
                    ui.visuals().strong_text_color(),
                );
                x += digit.x + between;
            }
            let left = view.code_until.saturating_duration_since(now).as_secs_f32();
            let fraction = (left / CodeSchedule::INTERVAL.as_secs_f32()).clamp(0.0, 1.0);
            let color = if left < 5.0 { Color32::from_rgb(255, 159, 10) } else { ui.visuals().selection.bg_fill };
            ui.add(egui::ProgressBar::new(fraction).desired_height(4.0).fill(color));
            let text = match &view.typing_client {
                Some(name) => tf(T::Typing, name),
                None => t(T::EnterCode).to_owned(),
            };
            ui.label(RichText::new(text).size(11.5).weak());
        }
        let closes = view.window_end.saturating_duration_since(now).as_secs();
        ui.label(RichText::new(tf(T::ClosesIn, format!("{}:{:02}", closes / 60, closes % 60))).size(10.5).weak());
    });
}

/// The Tailscale card: signed in or not, and the button that changes it.
fn tailscale(ui: &mut egui::Ui, tailnet: &Arc<crate::tailnet::Access>) {
    use crate::tailnet::Phase;
    let phase = tailnet.phase();
    let (text, warn) = match &phase {
        Phase::Off => (t(T::TailnetOff).to_owned(), false),
        Phase::SigningIn => (t(T::TailnetSigningIn).to_owned(), false),
        Phase::On(status) if status.connected => (tf(T::TailnetOn, format!("{} · {}", status.account, status.ipv4)), false),
        Phase::On(_) => (t(T::TailnetConnecting).to_owned(), true),
        Phase::Failed(error) => (tf(T::TailnetFailed, error), true),
    };
    ui.horizontal(|ui| {
        status_line(ui, &text, warn);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let signed_in = matches!(phase, Phase::On(_) | Phase::SigningIn);
            if signed_in {
                if ui.button(t(T::TailnetSignOut)).clicked() {
                    tailnet.sign_out();
                }
            } else if ui.button(t(T::TailnetSignIn)).clicked() {
                tailnet.sign_in();
            }
        });
    });
}

/// The Cloudflare card: off, what signing in makes in the account, the sign-in under way, and on.
fn cloudflare(ui: &mut egui::Ui, remote: &Arc<crate::remote::Access>) {
    use crate::remote::Phase;
    match remote.phase() {
        Phase::Off => {
            ui.horizontal(|ui| {
                status_line(ui, t(T::RemoteOff), false);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button(t(T::TailnetSignIn)).clicked() {
                        remote.confirm();
                    }
                });
            });
        }
        Phase::Confirming => {
            ui.label(RichText::new(t(T::CloudflarePermissionsIntro)).size(11.0).weak());
            for (title, detail) in [
                (T::CloudflareD1Title, T::CloudflareD1Detail),
                (T::CloudflareRealtimeTitle, T::CloudflareRealtimeDetail),
                (T::CloudflareAccountTitle, T::CloudflareAccountDetail),
                (T::CloudflareOfflineTitle, T::CloudflareOfflineDetail),
            ] {
                ui.label(RichText::new(t(title)).size(11.5).strong());
                ui.label(RichText::new(t(detail)).size(10.5).weak());
            }
            ui.separator();
            ui.label(RichText::new(t(T::CloudflareFreeTier)).size(10.5).weak());
            ui.horizontal(|ui| {
                if ui.button(t(T::Cancel)).clicked() {
                    remote.cancel();
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button(t(T::RemoteContinue)).clicked() {
                        remote.turn_on();
                    }
                });
            });
        }
        Phase::SigningIn => {
            ui.horizontal(|ui| {
                ui.spinner();
                status_line(ui, t(T::RemoteWaitingForBrowser), false);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button(t(T::Cancel)).clicked() {
                        remote.cancel();
                    }
                });
            });
        }
        Phase::SettingUp | Phase::TurningOff => {
            let text = if matches!(remote.phase(), Phase::SettingUp) {
                t(T::RemoteSettingUp)
            } else {
                t(T::RemoteTurningOff)
            };
            ui.horizontal(|ui| {
                ui.spinner();
                status_line(ui, text, false);
            });
        }
        Phase::On(account) => {
            ui.horizontal(|ui| {
                status_line(ui, &tf(T::RemoteOn, account), false);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.menu_button(t(T::RemoteTurnOffMenu), |ui| {
                        if ui.button(t(T::RemoteTurnOff)).clicked() {
                            remote.turn_off(false);
                            ui.close();
                        }
                        let delete = RichText::new(t(T::RemoteTurnOffAndDelete)).color(Color32::from_rgb(255, 69, 58));
                        if ui.button(delete).clicked() {
                            remote.turn_off(true);
                            ui.close();
                        }
                    });
                });
            });
        }
    }
    if let Some(failure) = remote.failure() {
        ui.label(RichText::new(failure).size(11.0).color(Color32::from_rgb(255, 159, 10)));
    }
}

fn caption(ui: &mut egui::Ui, text: &str) {
    ui.add_space(2.0);
    ui.label(RichText::new(text).size(11.5).weak());
}

/// A rounded box of rows, as the Mac panel's `SectionBox`.
fn card(ui: &mut egui::Ui, content: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(ui.visuals().faint_bg_color)
        .stroke(ui.visuals().widgets.noninteractive.bg_stroke)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(11, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            content(ui);
        });
}

fn status_line(ui: &mut egui::Ui, text: &str, warn: bool) {
    let color = if warn { Color32::from_rgb(255, 159, 10) } else { ui.visuals().text_color() };
    ui.add(egui::Label::new(RichText::new(text).size(12.5).color(color)).wrap());
}

/// A switch, as the Mac's.
fn toggle(on: &mut bool) -> impl egui::Widget + '_ {
    move |ui: &mut egui::Ui| {
        let size = Vec2::new(30.0, 17.0);
        let (rect, mut response) = ui.allocate_exact_size(size, Sense::click());
        if response.clicked() {
            *on = !*on;
            response.mark_changed();
        }
        let progress = ui.ctx().animate_bool_responsive(response.id, *on);
        let visuals = ui.style().interact_selectable(&response, *on);
        let radius = rect.height() / 2.0;
        let fill = if *on { ui.visuals().selection.bg_fill } else { ui.visuals().widgets.inactive.bg_fill };
        ui.painter().rect_filled(rect, radius, fill);
        let x = egui::lerp((rect.left() + radius)..=(rect.right() - radius), progress);
        ui.painter().circle(egui::pos2(x, rect.center().y), radius - 2.0, Color32::WHITE, visuals.fg_stroke);
        response
    }
}

// MARK: Windows

/// Makes the panel a flyout as the system's own: rounded, with the acrylic Windows 11 gives transient surfaces
/// (`DWMSBT_TRANSIENTWINDOW`, flyouts' and menus'). False where Windows has no such backdrop (before 11 22H2): the
/// panel then draws its own background. With "transparency effects" off, Windows makes the backdrop a plain color.
fn make_flyout(window: HWND) -> bool {
    // SAFETY: attributes of this process's own window, each value living for its call.
    unsafe {
        let corners = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            window,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw const corners).cast(),
            size_of_val(&corners) as u32,
        );
        let backdrop = DWMSBT_TRANSIENTWINDOW;
        let set = DwmSetWindowAttribute(
            window,
            DWMWA_SYSTEMBACKDROP_TYPE,
            (&raw const backdrop).cast(),
            size_of_val(&backdrop) as u32,
        );
        if let Err(error) = set {
            log::info!("The panel has no acrylic, as this Windows has none: {error}");
            return false;
        }
        // The backdrop goes behind the whole window, not only its frame, which it hasn't.
        let whole = MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 };
        if let Err(error) = DwmExtendFrameIntoClientArea(window, &whole) {
            log::info!("The panel's acrylic won't show through: {error}");
            return false;
        }
        true
    }
}

/// Makes the window's frame, and the acrylic's tint, dark or light.
fn set_dark_frame(window: HWND, dark: bool) {
    let value = BOOL::from(dark);
    // SAFETY: an attribute of this process's own window, the value living for the call.
    unsafe {
        let _ = DwmSetWindowAttribute(
            window,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const value).cast(),
            size_of::<BOOL>() as u32,
        );
    }
}

/// Puts the panel by the tray icon at `icon` (or the pointer, its place unknown), as the system's flyouts: off the
/// taskbar's edge of the monitor by a gap, centered on the icon along it, within the work area. Gives the way toward
/// the taskbar, for the content to slide in from.
fn place_by_tray(window: HWND, icon: Option<RECT>) -> Vec2 {
    // SAFETY: plain queries and a move of this process's own window.
    unsafe {
        let anchor = match icon {
            Some(icon) => POINT { x: (icon.left + icon.right) / 2, y: (icon.top + icon.bottom) / 2 },
            None => {
                let mut pointer = POINT::default();
                let _ = GetCursorPos(&mut pointer);
                pointer
            }
        };
        let monitor = MonitorFromPoint(anchor, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return Vec2::DOWN;
        }
        let mut frame = RECT::default();
        if GetWindowRect(window, &mut frame).is_err() {
            return Vec2::DOWN;
        }
        let size = (frame.right - frame.left, frame.bottom - frame.top);
        let gap = GAP * GetDpiForWindow(window).max(96) as i32 / 96;
        let (x, y, from) = flyout_position(anchor, icon, size, info.rcMonitor, info.rcWork, gap);
        let _ = SetWindowPos(window, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        from
    }
}

/// Where a flyout of `size` goes for an icon at `anchor` (its rectangle `icon`, when known) on a monitor of `screen`
/// and `work` area: by the screen edge nearest the icon, where the taskbar is, `gap` off the taskbar (or the icon,
/// should the bar hide itself), and centered on the icon along it, kept `gap` within the work area. With the way to
/// that edge.
fn flyout_position(
    anchor: POINT,
    icon: Option<RECT>,
    (width, height): (i32, i32),
    screen: RECT,
    work: RECT,
    gap: i32,
) -> (i32, i32, Vec2) {
    let icon = icon.unwrap_or(RECT { left: anchor.x, top: anchor.y, right: anchor.x, bottom: anchor.y });
    let clamp = |value: i32, low: i32, high: i32| value.min(high).max(low);
    let along_x = clamp(anchor.x - width / 2, work.left + gap, work.right - width - gap);
    let along_y = clamp(anchor.y - height / 2, work.top + gap, work.bottom - height - gap);
    let distances = [
        (screen.bottom - anchor.y, Vec2::DOWN),
        (anchor.y - screen.top, Vec2::UP),
        (screen.right - anchor.x, Vec2::RIGHT),
        (anchor.x - screen.left, Vec2::LEFT),
    ];
    let (_, from) = distances.into_iter().min_by_key(|(distance, _)| *distance).unwrap_or((0, Vec2::DOWN));
    let (x, y) = if from == Vec2::DOWN {
        (along_x, work.bottom.min(icon.top) - height - gap)
    } else if from == Vec2::UP {
        (along_x, work.top.max(icon.bottom) + gap)
    } else if from == Vec2::RIGHT {
        (work.right.min(icon.left) - width - gap, along_y)
    } else {
        (work.left.max(icon.right) + gap, along_y)
    };
    (x.max(work.left), y.max(work.top), from)
}

fn open_file(path: &std::path::Path) {
    if let Err(error) = crate::system::open_for_user(&path.to_string_lossy()) {
        log::warn!("Couldn't open {}: {error}", path.display());
    }
}

/// This PC's IPv4 addresses on its networks, as a phone types them: not a virtual machine's, a VPN's or a TUN proxy's,
/// which no phone on the network reaches.
pub(crate) fn addresses() -> Vec<String> {
    let mut found: Vec<String> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|interface| !interface.is_loopback() && !interface.is_p2p())
        .filter_map(|interface| match interface.ip() {
            std::net::IpAddr::V4(ip) if reachable_from_the_network(&interface.name, ip) => Some(ip.to_string()),
            _ => None,
        })
        .collect();
    found.sort();
    found.dedup();
    found
}

/// The kinds of adapter Core leaves out of its physical links (`interfaces.rs`), matched anywhere in the lowercased
/// name: Hyper-V's and WSL's `vEthernet (…)`, the hypervisors' host-only networks, VPN clients' and TUN proxies'.
const VIRTUAL_ADAPTERS: &[&str] = &[
    "vethernet", "hyper-v", "vmware", "virtualbox", "tailscale", "wireguard", "zerotier", "openvpn", "tap-windows",
    "wintun", "loopback", "bluetooth", "npcap", "mihomo", "clash",
];

fn reachable_from_the_network(adapter: &str, ip: std::net::Ipv4Addr) -> bool {
    let adapter = adapter.to_lowercase();
    // 198.18.0.0/15 is what Clash and Mihomo hand out as Fake-IPs and give their TUN adapter.
    let fake = matches!(ip.octets(), [198, 18 | 19, ..]);
    !ip.is_link_local() && !fake && !VIRTUAL_ADAPTERS.iter().any(|kind| adapter.contains(kind))
}

fn look_at_autostart(autostart: Arc<Mutex<Autostart>>, ctx: egui::Context) {
    std::thread::spawn(move || {
        let on = crate::autostart::is_on();
        autostart.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).on = Some(on);
        ctx.request_repaint();
    });
}

fn look_at_service(service: Arc<Mutex<ServiceSetup>>, ctx: egui::Context) {
    std::thread::spawn(move || {
        let installed = crate::service::is_installed();
        service.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).installed = Some(installed);
        ctx.request_repaint();
    });
}

/// Installs and starts the system service, which Windows asks an administrator to approve, then quits: the service
/// starts the host again, as `SYSTEM`, and it takes the port this one leaves.
fn turn_on_service(service: Arc<Mutex<ServiceSetup>>, ctx: egui::Context) {
    service.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).busy = true;
    std::thread::spawn(move || {
        let installed = std::env::current_exe()
            .map_err(anyhow::Error::from)
            .and_then(|program| crate::autostart::run_as_administrator(&program, "--install-service"));
        match installed {
            Ok(0) => {
                log::info!("The system service is on; this host quits for it");
                std::process::exit(0);
            }
            Ok(code) => log::warn!("Installing the system service failed ({code})"),
            Err(error) => log::warn!("Installing the system service failed: {error}"),
        }
        let mut state = service.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        *state = ServiceSetup { installed: Some(crate::service::is_installed()), busy: false, failed: true };
        drop(state);
        ctx.request_repaint();
    });
}

fn change_autostart(autostart: Arc<Mutex<Autostart>>, ctx: egui::Context, on: bool) {
    autostart.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).busy = true;
    std::thread::spawn(move || {
        let result = crate::autostart::set(on);
        if let Err(error) = &result {
            log::warn!("Opening at sign-in wasn't changed: {error}");
        }
        let now = crate::autostart::is_on();
        let mut state = autostart.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        *state = Autostart { on: Some(now), busy: false, failed: result.is_err() };
        drop(state);
        ctx.request_repaint();
    });
}

// MARK: Icon

/// The app's icon at `size` pixels, as RGBA: a white sail on a dark rounded square, as the Mac app's icon, with an
/// ember waterline.
pub fn app_icon(size: u32) -> Vec<u8> {
    const SAMPLES: u32 = 4;
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    let sail = sail_outline();
    for y in 0..size {
        for x in 0..size {
            let (mut background, mut white, mut ember) = (0u32, 0u32, 0u32);
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let u = (x as f32 + (sx as f32 + 0.5) / SAMPLES as f32) / size as f32;
                    let v = (y as f32 + (sy as f32 + 0.5) / SAMPLES as f32) / size as f32;
                    if !in_rounded_square(u, v, 0.22) {
                        continue;
                    }
                    if inside(&sail, u, v) {
                        white += 1;
                    } else if (0.80..0.855).contains(&v) && (0.22..0.80).contains(&u) {
                        ember += 1;
                    } else {
                        background += 1;
                    }
                }
            }
            let total = SAMPLES * SAMPLES;
            let covered = background + white + ember;
            if covered == 0 {
                continue;
            }
            // The background darkens downward, as the Mac icon's gradient.
            let v = y as f32 / size as f32;
            let back = [egui::lerp(25.0..=13.0, v), egui::lerp(28.0..=13.0, v), egui::lerp(34.0..=19.0, v)];
            let colors = [(back, background), ([250.0, 250.0, 252.0], white), ([255.0, 122.0, 61.0], ember)];
            let mut pixel = [0.0f32; 3];
            for (color, count) in colors {
                for channel in 0..3 {
                    pixel[channel] += color[channel] * count as f32 / covered as f32;
                }
            }
            let at = ((y * size + x) * 4) as usize;
            rgba[at] = pixel[0] as u8;
            rgba[at + 1] = pixel[1] as u8;
            rgba[at + 2] = pixel[2] as u8;
            rgba[at + 3] = (255 * covered / total) as u8;
        }
    }
    rgba
}

/// The sail, as points in the unit square: a curved leech from the masthead to the clew, a straight foot, and a
/// luff that bows a little.
fn sail_outline() -> Vec<(f32, f32)> {
    let mut points = Vec::new();
    let quadratic = |from: (f32, f32), control: (f32, f32), to: (f32, f32), points: &mut Vec<(f32, f32)>| {
        for step in 0..=16 {
            let s = step as f32 / 16.0;
            let a = (1.0 - s) * (1.0 - s);
            let b = 2.0 * (1.0 - s) * s;
            let c = s * s;
            points.push((a * from.0 + b * control.0 + c * to.0, a * from.1 + b * control.1 + c * to.1));
        }
    };
    quadratic((0.50, 0.16), (0.76, 0.40), (0.78, 0.74), &mut points);
    quadratic((0.30, 0.74), (0.43, 0.48), (0.50, 0.16), &mut points);
    points
}

fn in_rounded_square(u: f32, v: f32, radius: f32) -> bool {
    let dx = (radius - u).max(u - (1.0 - radius)).max(0.0);
    let dy = (radius - v).max(v - (1.0 - radius)).max(0.0);
    dx * dx + dy * dy <= radius * radius
}

/// Whether `(u, v)` is inside `polygon`, by the even-odd rule.
fn inside(polygon: &[(f32, f32)], u: f32, v: f32) -> bool {
    let mut inside = false;
    let mut previous = polygon[polygon.len() - 1];
    for &point in polygon {
        if (point.1 > v) != (previous.1 > v) && u < (previous.0 - point.0) * (v - point.1) / (previous.1 - point.1) + point.0 {
            inside = !inside;
        }
        previous = point;
    }
    inside
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: RECT = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };

    #[test]
    fn the_panel_rises_off_a_bottom_taskbar_by_its_icon() {
        let work = RECT { bottom: 1032, ..SCREEN };
        let icon = RECT { left: 1700, top: 1040, right: 1724, bottom: 1072 };
        let (x, y, from) = flyout_position(POINT { x: 1712, y: 1056 }, Some(icon), (340, 540), SCREEN, work, 12);
        assert_eq!((x, y, from), (1712 - 170, 1032 - 540 - 12, Vec2::DOWN));
    }

    #[test]
    fn the_panel_keeps_off_the_screens_edge() {
        let work = RECT { bottom: 1032, ..SCREEN };
        let icon = RECT { left: 1880, top: 1040, right: 1904, bottom: 1072 };
        let (x, _, _) = flyout_position(POINT { x: 1892, y: 1056 }, Some(icon), (340, 540), SCREEN, work, 12);
        assert_eq!(x, 1920 - 340 - 12);
    }

    #[test]
    fn the_panel_hangs_from_a_top_taskbar() {
        let work = RECT { top: 48, ..SCREEN };
        let icon = RECT { left: 1700, top: 8, right: 1724, bottom: 40 };
        let (_, y, from) = flyout_position(POINT { x: 1712, y: 24 }, Some(icon), (340, 540), SCREEN, work, 12);
        assert_eq!((y, from), (48 + 12, Vec2::UP));
    }

    #[test]
    fn the_panel_rises_off_a_hidden_taskbars_icon() {
        // A taskbar that hides itself leaves the work area the whole screen, the icon on it.
        let icon = RECT { left: 1700, top: 1040, right: 1724, bottom: 1072 };
        let (_, y, _) = flyout_position(POINT { x: 1712, y: 1056 }, Some(icon), (340, 540), SCREEN, SCREEN, 12);
        assert_eq!(y, 1040 - 540 - 12);
    }

    #[test]
    fn only_addresses_a_phone_on_the_network_reaches_are_shown() {
        let ip = |text: &str| text.parse::<std::net::Ipv4Addr>().unwrap();
        for (adapter, address) in [("以太网 2", "192.168.31.10"), ("Ethernet", "10.0.0.8"), ("WLAN", "172.20.10.3")] {
            assert!(reachable_from_the_network(adapter, ip(address)), "{adapter} {address}");
        }
        for (adapter, address) in [
            ("vEthernet (Default Switch)", "172.22.208.1"),
            ("VMware Network Adapter VMnet8", "192.168.110.1"),
            ("Mihomo", "198.18.0.1"),
            ("以太网", "169.254.255.177"),
            ("Some TUN", "198.19.0.1"),
        ] {
            assert!(!reachable_from_the_network(adapter, ip(address)), "{adapter} {address}");
        }
    }

    #[test]
    fn the_icon_has_a_sail_on_a_rounded_square() {
        let size = 64;
        let icon = app_icon(size);
        let pixel = |x: u32, y: u32| &icon[((y * size + x) * 4) as usize..((y * size + x) * 4 + 4) as usize];
        assert_eq!(pixel(0, 0)[3], 0, "the corner is clear");
        assert_eq!(pixel(32, 40), &[250, 250, 252, 255], "the sail is white");
        assert!(pixel(8, 32)[0] < 40, "the background is dark");
    }
}
