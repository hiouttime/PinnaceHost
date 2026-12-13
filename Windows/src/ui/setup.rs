//! The welcome guide, as the Mac host's `SetupView`: a window of its own that walks someone at the PC through what the
//! host needs before a phone can use it. The welcome; preparing the PC, which on Windows is the virtual display driver
//! (`driver`) and where the tray icon is; how phones find it; and adding the first one. Opened at launch until finished
//! once, and again from the tray icon's menu.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Color32, ColorImage, CornerRadius, Layout, Margin, RichText, TextureHandle, TextureOptions, Vec2,
    ViewportBuilder, ViewportCommand, ViewportId,
};

use super::{App, addresses, app_icon, card, change_autostart, cloudflare, pairing, tailscale};
use crate::i18n::{T, t, tf};

/// The guide's window, in points: the Mac's.
const SIZE: Vec2 = Vec2::new(600.0, 620.0);
/// Where phones download the client.
const DOWNLOAD: &str = "https://pinnace.app";
const ACCENT: Color32 = Color32::from_rgb(255, 122, 61);
const GREEN: Color32 = Color32::from_rgb(52, 199, 89);
const ORANGE: Color32 = Color32::from_rgb(255, 159, 10);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Step {
    Welcome,
    Prepare,
    Network,
    Devices,
}

const STEPS: [Step; 4] = [Step::Welcome, Step::Prepare, Step::Network, Step::Devices];

/// The guide while it shows.
pub(super) struct Setup {
    step: Step,
    /// When the step showed, for the welcome's words fading in.
    shown_at: Instant,
    /// Opening at sign-in, checked by default and applied on Done, as the Mac's.
    opens_at_login: bool,
    icon: Option<TextureHandle>,
    download_code: Option<TextureHandle>,
    /// Where the window opens: the middle of the monitor the panel is on, worked out once.
    placed: bool,
}

/// The virtual display driver being installed from the guide or the panel's Settings, or why it wasn't.
#[derive(Default)]
pub(super) struct DisplayInstall {
    pub busy: bool,
    pub failed: bool,
}

impl Setup {
    pub fn new() -> Self {
        Setup {
            step: Step::Welcome,
            shown_at: Instant::now(),
            opens_at_login: true,
            icon: None,
            download_code: None,
            placed: false,
        }
    }

    /// Whether the guide opens at launch: until it was finished once, in a host the person runs. The system service's
    /// host keeps its data elsewhere and starts before anyone is there to read it.
    pub fn opens_at_launch() -> bool {
        !crate::system::is_agent() && !finished_marker().exists()
    }

    fn go(&mut self, step: Step) {
        self.step = step;
        self.shown_at = Instant::now();
    }

    fn previous(&self) -> Option<Step> {
        let index = STEPS.iter().position(|step| *step == self.step)?;
        index.checked_sub(1).map(|index| STEPS[index])
    }

    fn next(&self) -> Option<Step> {
        let index = STEPS.iter().position(|step| *step == self.step)?;
        STEPS.get(index + 1).copied()
    }
}

fn finished_marker() -> std::path::PathBuf {
    crate::system::data_dir().join("setup-finished")
}

/// Installs the virtual display driver this host carries, which Windows asks an administrator to approve.
pub(super) fn install_display_driver(state: Arc<Mutex<DisplayInstall>>, ctx: egui::Context) {
    state.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).busy = true;
    std::thread::spawn(move || {
        let installed = std::env::current_exe()
            .map_err(anyhow::Error::from)
            .and_then(|program| crate::autostart::run_as_administrator(&program, "--install-display-driver"));
        let failed = match installed {
            Ok(0) => false,
            Ok(code) => {
                log::warn!("Installing the virtual display driver failed ({code}); driver.log says why");
                true
            }
            Err(error) => {
                log::warn!("Installing the virtual display driver failed: {error}");
                true
            }
        };
        *state.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = DisplayInstall { busy: false, failed };
        ctx.request_repaint();
    });
}

/// The virtual display's row: installed, or a button that installs it.
pub(super) fn display_driver_row(ui: &mut egui::Ui, state: &Arc<Mutex<DisplayInstall>>) {
    let (busy, failed) = {
        let state = state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        (state.busy, state.failed)
    };
    let installed = crate::vdisplay::adapter_installed();
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if installed {
            ui.label(RichText::new(format!("✔ {}", t(T::DisplayInstalled))).color(GREEN));
        } else if busy {
            ui.spinner();
        } else if ui.button(t(T::DisplayInstall)).clicked() {
            install_display_driver(Arc::clone(state), ui.ctx().clone());
        }
    });
    if failed && !installed {
        ui.label(RichText::new(t(T::DisplayInstallFailed)).size(11.0).color(ORANGE));
    }
}

impl App {
    /// Shows the guide's window while it is open; it closes on Done, or with its close button until the next launch.
    pub(super) fn show_setup(&mut self, ctx: &egui::Context) {
        let Some(setup) = self.setup.as_mut() else { return };
        let mut builder = ViewportBuilder::default()
            .with_title("Pinnace Host")
            .with_inner_size(SIZE)
            // A window as any other, not the panel's see-through flyout.
            .with_transparent(false)
            .with_resizable(false)
            .with_maximize_button(false)
            .with_icon(Arc::new(egui::IconData { rgba: app_icon(64), width: 64, height: 64 }));
        if !setup.placed {
            if let Some(monitor) = ctx.input(|input| input.viewport().monitor_size) {
                builder = builder.with_position(((monitor - SIZE) / 2.0).max(Vec2::ZERO).to_pos2());
            }
            setup.placed = true;
        }
        let closed = ctx.show_viewport_immediate(ViewportId::from_hash_of("setup"), builder, |ui, _| {
            let closed = ui.ctx().input(|input| input.viewport().close_requested());
            self.setup_window(ui);
            closed
        });
        if closed {
            self.setup = None;
        }
    }

    fn setup_window(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let Some(setup) = self.setup.as_mut() else { return };
        if setup.icon.is_none() {
            setup.icon = Some(ctx.load_texture(
                "setup-icon",
                ColorImage::from_rgba_unmultiplied([128, 128], &app_icon(128)),
                TextureOptions::LINEAR,
            ));
        }
        if setup.download_code.is_none() {
            setup.download_code = download_code(&ctx);
        }
        let step = setup.step;
        // Opaque, whatever the panel clears its own window to for the acrylic.
        let background = ui.visuals().panel_fill.to_opaque();
        ui.painter().rect_filled(ui.max_rect(), 0.0, background);
        egui::Frame::new().fill(background).inner_margin(Margin::ZERO).show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            let footer = 64.0;
            egui::ScrollArea::vertical()
                .id_salt(step as usize)
                .max_height(ui.available_height() - footer)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    egui::Frame::new().inner_margin(Margin { left: 40, right: 40, top: 32, bottom: 12 }).show(ui, |ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(8.0, 10.0);
                        match step {
                            Step::Welcome => self.welcome_step(ui),
                            Step::Prepare => self.prepare_step(ui),
                            Step::Network => self.network_step(ui),
                            Step::Devices => self.devices_step(ui),
                        }
                    });
                });
            ui.separator();
            egui::Frame::new().inner_margin(Margin::symmetric(24, 10)).show(ui, |ui| self.setup_footer(ui));
        });
        // The pairing code counts down, and the addresses and the driver can change.
        ctx.request_repaint_after(Duration::from_millis(if self.panel.trust.is_pairing_open() { 100 } else { 1000 }));
        if self.addresses_at.elapsed() >= Duration::from_secs(2) {
            self.addresses = addresses();
            self.addresses_at = Instant::now();
        }
    }

    fn welcome_step(&mut self, ui: &mut egui::Ui) {
        let Some(setup) = self.setup.as_ref() else { return };
        // The words rise and fade in, as the Mac's.
        let progress = (setup.shown_at.elapsed().as_secs_f32() / 0.7).min(1.0);
        let eased = 1.0 - (1.0 - progress).powi(3);
        if progress < 1.0 {
            ui.ctx().request_repaint();
        }
        let icon = setup.icon.clone();
        ui.vertical_centered(|ui| {
            if let Some(icon) = icon {
                ui.image((icon.id(), Vec2::splat(112.0)));
            }
            ui.add_space(6.0 + 12.0 * (1.0 - eased));
            ui.multiply_opacity(eased);
            ui.label(RichText::new(t(T::WelcomeTitle)).size(28.0).strong());
            ui.label(RichText::new(t(T::WelcomeSubtitle)).size(16.0).weak());
        });
        ui.multiply_opacity(eased);
        ui.add_space(18.0);
        for (symbol, title, detail) in [
            ("☝", T::FeatureMobileTitle, T::FeatureMobileDetail),
            ("🔗", T::FeatureConnectionTitle, T::FeatureConnectionDetail),
            ("🔒", T::FeaturePrivacyTitle, T::FeaturePrivacyDetail),
        ] {
            ui.horizontal_top(|ui| {
                ui.add_sized([36.0, 28.0], egui::Label::new(RichText::new(symbol).size(22.0).color(ACCENT)));
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(RichText::new(t(title)).size(14.0).strong());
                    ui.add(egui::Label::new(RichText::new(t(detail)).size(13.0).weak()).wrap());
                });
            });
            ui.add_space(6.0);
        }
    }

    fn prepare_step(&mut self, ui: &mut egui::Ui) {
        header(ui, T::PrepareTitle, T::PrepareDetail);
        rows_card(ui, |ui| {
            ui.horizontal_top(|ui| {
                symbol(ui, "🖵");
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(t(T::VirtualDisplay)).size(14.0).strong());
                        display_driver_row(ui, &self.display_install);
                    });
                    ui.add(egui::Label::new(RichText::new(t(T::VirtualDisplayDetail)).size(12.5).weak()).wrap());
                });
            });
            ui.separator();
            ui.horizontal_top(|ui| {
                symbol(ui, "⌃");
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(RichText::new(t(T::TrayIconTitle)).size(14.0).strong());
                    ui.add(egui::Label::new(RichText::new(t(T::TrayIconDetail)).size(12.5).weak()).wrap());
                });
            });
        });
        ui.add(egui::Label::new(RichText::new(t(T::ServiceLater)).size(12.5).weak()).wrap());
    }

    fn network_step(&mut self, ui: &mut egui::Ui) {
        header(ui, T::NetworkTitle, T::NetworkDetail);
        section_title(ui, t(T::LocalNetwork));
        let local_name = format!("{}.local", self.panel.computer_name);
        let rows: Vec<String> = std::iter::once(local_name).chain(self.addresses.iter().cloned()).collect();
        card(ui, |ui| {
            for (index, row) in rows.iter().enumerate() {
                if index > 0 {
                    ui.separator();
                }
                ui.horizontal(|ui| {
                    ui.label(RichText::new(row).monospace().size(13.0));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| self.copy_button(ui, row));
                });
            }
            if self.addresses.is_empty() {
                ui.separator();
                ui.label(RichText::new(t(T::NoLocalNetwork)).color(ORANGE));
            }
        });
        footnote(ui, t(T::LocalNetworkFooter));

        section_title(ui, "Tailscale");
        card(ui, |ui| {
            ui.add(egui::Label::new(RichText::new(t(T::TailscaleIntro)).size(12.5).weak()).wrap());
            ui.separator();
            tailscale(ui, &self.panel.tailnet);
        });

        if let Some(remote) = self.panel.remote.clone() {
            section_title(ui, "Cloudflare");
            card(ui, |ui| {
                ui.add(egui::Label::new(RichText::new(t(T::CloudflareIntro)).size(12.5).weak()).wrap());
                ui.separator();
                cloudflare(ui, &remote);
            });
        }
    }

    fn devices_step(&mut self, ui: &mut egui::Ui) {
        header(ui, T::ClientsTitle, T::ClientsDetail);
        let code = self.setup.as_ref().and_then(|setup| setup.download_code.clone());
        rows_card(ui, |ui| {
            ui.horizontal(|ui| {
                if let Some(code) = code {
                    egui::Frame::new().fill(Color32::WHITE).corner_radius(CornerRadius::same(8)).inner_margin(6).show(
                        ui,
                        |ui| {
                            ui.image((code.id(), Vec2::splat(84.0)));
                        },
                    );
                }
                ui.add_space(8.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    ui.label(RichText::new(t(T::DownloadTitle)).size(14.0).strong());
                    ui.add(egui::Label::new(RichText::new(t(T::DownloadDetail)).size(12.5).weak()).wrap());
                });
            });
        });

        section_title(ui, t(T::ClientsSection));
        let trust = Arc::clone(&self.panel.trust);
        card(ui, |ui| {
            for device in trust.approved() {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(device.shown_name()).size(13.0));
                    ui.weak(RichText::new(crate::trust::kind_name(device.kind)).size(11.0));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(format!("✔ {}", t(T::Allowed))).size(12.0).color(GREEN));
                    });
                });
                ui.separator();
            }
            match trust.window_view() {
                Some(view) => pairing(ui, &view),
                None => {
                    ui.vertical_centered(|ui| {
                        let add = egui::Button::new(RichText::new(t(T::AddNewDeviceButton)).color(ui.visuals().hyperlink_color))
                            .frame(false);
                        if ui.add(add).clicked() {
                            trust.open_pairing_window();
                        }
                    });
                }
            }
        });
        let address = self.addresses.first().cloned().unwrap_or_else(|| format!("{}.local", self.panel.computer_name));
        footnote(ui, &tf(T::ManualGuide, address));

        if !crate::system::is_agent() {
            ui.add_space(8.0);
            if let Some(setup) = self.setup.as_mut() {
                ui.checkbox(&mut setup.opens_at_login, t(T::OpenAtLogin));
            }
        }
    }

    fn setup_footer(&mut self, ui: &mut egui::Ui) {
        let Some(setup) = self.setup.as_ref() else { return };
        let (step, previous, next) = (setup.step, setup.previous(), setup.next());
        ui.horizontal_centered(|ui| {
            for item in STEPS {
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(9.0), egui::Sense::hover());
                let color = if item == step { ACCENT } else { ui.visuals().widgets.inactive.bg_fill };
                ui.painter().circle_filled(rect.center(), 3.5, color);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let primary = |text: &str| {
                    egui::Button::new(RichText::new(text).size(14.0).color(Color32::WHITE))
                        .fill(ACCENT)
                        .min_size(Vec2::new(96.0, 32.0))
                };
                match next {
                    Some(next) => {
                        if ui.add(primary(t(T::SetupContinue))).clicked() {
                            if let Some(setup) = self.setup.as_mut() {
                                setup.go(next);
                            }
                        }
                    }
                    None => {
                        if ui.add(primary(t(T::SetupDone))).clicked() {
                            self.finish_setup(ui.ctx());
                        }
                    }
                }
                if let Some(previous) = previous {
                    let back = egui::Button::new(RichText::new(t(T::SetupBack)).size(14.0)).min_size(Vec2::new(80.0, 32.0));
                    if ui.add(back).clicked() {
                        if let Some(setup) = self.setup.as_mut() {
                            setup.go(previous);
                        }
                    }
                }
            });
        });
    }

    /// Done: the guide won't open at launch again, and opening at sign-in is as it was left checked.
    fn finish_setup(&mut self, ctx: &egui::Context) {
        let Some(setup) = self.setup.take() else { return };
        if let Err(error) = std::fs::write(finished_marker(), b"") {
            log::warn!("The welcome guide will open again: {error}");
        }
        if !crate::system::is_agent() {
            change_autostart(Arc::clone(&self.autostart), ctx.clone(), setup.opens_at_login);
        }
        ctx.send_viewport_cmd_to(ViewportId::from_hash_of("setup"), ViewportCommand::Close);
    }
}

fn header(ui: &mut egui::Ui, title: T, detail: T) {
    ui.label(RichText::new(t(title)).size(26.0).strong());
    ui.add(egui::Label::new(RichText::new(t(detail)).size(13.5).weak()).wrap());
    ui.add_space(8.0);
}

fn section_title(ui: &mut egui::Ui, text: &str) {
    ui.add_space(4.0);
    ui.label(RichText::new(text).size(14.0).strong());
}

fn footnote(ui: &mut egui::Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).size(12.0).weak()).wrap());
}

/// A card with room for larger rows, as the guide's are.
fn rows_card(ui: &mut egui::Ui, content: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(ui.visuals().faint_bg_color)
        .stroke(ui.visuals().widgets.noninteractive.bg_stroke)
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            content(ui);
        });
}

fn symbol(ui: &mut egui::Ui, text: &str) {
    ui.add_sized([32.0, 24.0], egui::Label::new(RichText::new(text).size(20.0).color(ACCENT)));
}

/// The download page as a QR code, a module a pixel with a quiet zone of four, scaled when drawn.
fn download_code(ctx: &egui::Context) -> Option<TextureHandle> {
    let code = qrcode::QrCode::with_error_correction_level(DOWNLOAD, qrcode::EcLevel::M).ok()?;
    let width = code.width();
    let side = width + 8;
    let mut pixels = vec![Color32::WHITE; side * side];
    for (index, color) in code.to_colors().into_iter().enumerate() {
        if color == qrcode::Color::Dark {
            let (x, y) = (index % width + 4, index / width + 4);
            pixels[y * side + x] = Color32::BLACK;
        }
    }
    let image = ColorImage::new([side, side], pixels);
    Some(ctx.load_texture("download-code", image, TextureOptions::NEAREST))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_steps_go_in_order_and_stop_at_the_ends() {
        let mut setup = Setup::new();
        assert_eq!(setup.previous(), None);
        let mut seen = vec![setup.step];
        while let Some(next) = setup.next() {
            setup.go(next);
            seen.push(next);
        }
        assert_eq!(seen, STEPS);
        assert_eq!(setup.previous(), Some(Step::Network));
    }

    #[test]
    fn the_download_code_reads_as_the_page() {
        let code = qrcode::QrCode::with_error_correction_level(DOWNLOAD, qrcode::EcLevel::M).unwrap();
        assert_eq!(code.width(), 25, "a version 2 code, which scans from across a desk");
    }
}
