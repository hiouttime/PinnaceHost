//! The program on a PC without the host, as the person downloads it: all it shows is the welcome guide's first two
//! steps (`guide.slint`), Welcome and Install. Nothing serves devices from here, as only the system service runs the
//! host (`service`). Install has Windows ask an administrator to allow it and installs the host in the folder chosen
//! (`install`), whose service starts it. That host opens its own guide where this one shows, at Install, now done,
//! and only then has this one go (`HANDED_OVER`): to the person the guide never closes, and goes on to the rest.

use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, Timer};
use windows::Win32::Foundation::{ERROR_CANCELLED, HWND, WAIT_OBJECT_0};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, IBindCtx,
};
use windows::Win32::System::Threading::{INFINITE, WaitForMultipleObjects};
use windows::Win32::UI::Shell::{
    FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, IShellItem, SHCreateItemFromParsingName,
    SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
use windows::core::{HRESULT, HSTRING};

use super::{Guide, HANDED_OVER, Host, SHOW, Setting, administered, new_guide, select_backend, window_of};
use crate::i18n::{T, t};

/// How long the installed host gets to show its guide in this one's place, before this one goes all the same.
const HANDOVER: Duration = Duration::from_secs(20);

/// Shows the guide on this thread until it is closed, or the host it installed has taken its place.
pub fn run() -> anyhow::Result<()> {
    select_backend()?;
    let guide = new_guide(None)?;
    let host = guide.global::<Host>();
    host.set_version(env!("CARGO_PKG_VERSION").into());
    host.set_has_camera(crate::camera::is_supported());
    host.set_install_folder(crate::install::folder().display().to_string().into());
    show(&host, false, "");
    let on_guide = |action: fn(&Guide)| {
        let guide = guide.as_weak();
        move || action(&guide.unwrap())
    };
    host.on_choose_install_folder(on_guide(choose_folder));
    host.on_install(on_guide(install));

    // Opened again while the guide shows, it comes forward; and once the host shows its own in this one's place, it
    // goes.
    let shown = guide.as_weak();
    std::thread::spawn(move || {
        let (Ok(opened), Ok(handed_over)) =
            (crate::system::shared_event(SHOW), crate::system::shared_event(HANDED_OVER))
        else {
            return log::warn!("Couldn't listen for the program opened again, or for the host");
        };
        let events = [opened, handed_over];
        loop {
            // SAFETY: both events were made above and stay open for the life of the process.
            match unsafe { WaitForMultipleObjects(&events, false, INFINITE) }.0 {
                x if x == WAIT_OBJECT_0.0 => {
                    let _ = shown.upgrade_in_event_loop(|guide| {
                        guide.window().set_minimized(false);
                        guide.window().with_winit_window(|window| window.focus_window());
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
    });
    guide.show()?;
    // Until its window closes.
    slint::run_event_loop()?;
    Ok(())
}

/// Shows what Install installs: all of it under way (`busy`), or the host not installed and why (`note`). What is on
/// this PC already, as a virtual display another app brought, shows as installed.
fn show(host: &Host, busy: bool, note: &str) {
    let row = |done: bool| Setting { done, busy, ..Default::default() };
    host.set_service(Setting { busy, note: note.into(), ..Default::default() });
    host.set_display(row(crate::vdisplay::adapter_installed()));
    host.set_camera(row(crate::camera::is_installed()));
    host.set_microphone(row(crate::microphone::is_installed()));
}

/// Installs the host in the folder shown, as an administrator. Once it is in, its service has started the host, whose
/// guide takes this one's place and has it go (`run`); should none come, it goes after a while all the same. Not
/// approved, or failed, the guide says so and stays for another try; install.log says why.
fn install(guide: &Guide) {
    let host = guide.global::<Host>();
    let arguments = format!("{} \"{}\"", crate::install::INSTALL, host.get_install_folder());
    show(&host, true, "");
    let guide = guide.as_weak();
    std::thread::spawn(move || {
        let installed = administered(&arguments, "the host");
        let _ = guide.upgrade_in_event_loop(move |guide| {
            if !installed {
                return show(&guide.global::<Host>(), false, t(T::NeedsApproval));
            }
            log::info!("Installed: the system service runs the host from here on");
            // SAFETY: a plain call. The host runs as `SYSTEM`, which may otherwise not bring its guide to the front.
            let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
            Timer::single_shot(HANDOVER, || {
                let _ = slint::quit_event_loop();
            });
        });
    });
}

/// Asks, over the guide, for the folder to install the host in: a `Pinnace` folder in the one chosen.
fn choose_folder(guide: &Guide) {
    let host = guide.global::<Host>();
    let shown = PathBuf::from(host.get_install_folder().as_str());
    match pick_folder(window_of(guide.window()), &shown) {
        Ok(chosen) => host.set_install_folder(crate::install::within(&chosen).display().to_string().into()),
        Err(error) if error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) => {}
        Err(error) => log::warn!("Couldn't choose a folder: {error}"),
    }
}

/// The shell's folder picker over `owner`, opened at the folder holding `start`, which needn't exist yet.
fn pick_folder(owner: Option<HWND>, start: &Path) -> windows::core::Result<PathBuf> {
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
