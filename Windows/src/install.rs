//! Installing the host. The program the person downloads installs itself from the guide, Windows asking an
//! administrator to allow it (`--install [FOLDER]`): it copies itself to the folder the person chose,
//! `Program Files\Pinnace` unless they chose another, which it lets only administrators change, installs the virtual
//! display driver (`driver`), lets devices in through Windows Firewall, registers the system service to run it from
//! there (`service`), and adds it to the Start menu and to Settings › Apps, whose entry records the folder and
//! uninstalls it (`--uninstall`). An update installs the same way, by the service's own host, once the new program is
//! in place, naming no folder: it stays where it is. What the host keeps in `%APPDATA%\Pinnace` stays when it is
//! uninstalled.

use std::os::windows::ffi::OsStringExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{HLOCAL, LocalFree, VARIANT_TRUE};
use windows::Win32::NetworkManagement::WindowsFirewall::{
    INetFwPolicy2, INetFwRule, INetFwRules, NET_FW_ACTION_ALLOW, NET_FW_PROFILE2_ALL, NET_FW_RULE_DIR_IN, NetFwPolicy2,
    NetFwRule,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1, SE_FILE_OBJECT, SetNamedSecurityInfoW,
};
use windows::Win32::Security::{
    DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, GetSecurityDescriptorOwner, OWNER_SECURITY_INFORMATION,
    PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, IPersistFile};
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegGetValueW, RegSetValueExW,
};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;
use windows::Win32::UI::Shell::{FOLDERID_CommonPrograms, FOLDERID_ProgramFiles, IShellLinkW, ShellLink};
use windows::core::{BOOL, BSTR, HSTRING, Interface, PCWSTR, w};

pub const INSTALL: &str = "--install";
pub const BUNDLED: &str = "--bundled";
pub const UNINSTALL: &str = "--uninstall";
/// Its entry in Settings › Apps.
const APPS_ENTRY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\PinnaceHost";
/// `pinnace-host://open`, `enable` and `disable`, from another app's switch for remote control.
const PROTOCOL: &str = r"SOFTWARE\Classes\pinnace-host";
/// Machine-wide `REG_DWORD` under `APPS_ENTRY` (`1` while another app manages remote control), shared between elevated
/// administrator installs and `SYSTEM` updates so neither user-profile `%APPDATA%` divergence nor self-updates restore
/// a duplicate Start menu shortcut.
const HIDDEN: &str = "HiddenFromStart";
const PROGRAM: &str = "PinnaceHost.exe";
/// Its rule in Windows Firewall.
const FIREWALL_RULE: &str = "Pinnace Host";

/// Puts this program in `folder`, or where the host is installed already, if it isn't there, installs the virtual
/// display driver if it isn't, lets devices in through the firewall, and has the service run it. `bundled` marks an
/// install carried inside a combined desktop installer, hiding the separate Start menu shortcut from the outset. Needs
/// an administrator.
pub fn install(folder: Option<PathBuf>, bundled: bool) -> anyhow::Result<()> {
    let here = std::env::current_exe()?;
    let folder = folder.map_or_else(self::folder, |chosen| within(&chosen));
    let program = folder.join(PROGRAM);
    let hidden = bundled || self::hidden();
    // When a combined installer adopts an already-installed standalone host that auto-updated to a newer release, keep
    // the newer binary on disk and only fold its Start menu entry and URL protocol into the combined setup.
    if bundled && program.exists() && newer_installed() {
        add_protocol(&program)?;
        set_hidden(&program, true);
        log::info!("Adopted newer installed host at {}", program.display());
        return Ok(());
    }
    crate::service::stop()?;
    let in_place =
        std::fs::canonicalize(&program).is_ok_and(|program| std::fs::canonicalize(&here).is_ok_and(|here| here == program));
    if !in_place {
        std::fs::create_dir_all(&folder)?;
        protect(&folder)?;
        // The program there may still be running, as the service's host quitting: Windows lets it be moved aside, not
        // overwritten. The host deletes it when it next starts (`updater::clean_up`).
        let old = program.with_extension("old");
        let _ = std::fs::remove_file(&old);
        if program.exists() {
            std::fs::rename(&program, &old)?;
        }
        std::fs::copy(&here, &program)?;
    }
    add_to_apps(&program, hidden)?;
    add_protocol(&program)?;
    sync_shortcut(&program, hidden)?;
    // Before the service starts the host, which then finds it. Failing, the host still runs, on the PC's monitor, and the
    // guide offers the driver alone again.
    if let Err(error) = crate::driver::install() {
        log::error!("The virtual display driver isn't installed: {error:#}");
    }
    // Before the host listens. Failing, as with the firewall's service turned off, the host still runs.
    if let Err(error) = allow_through_firewall(&program) {
        log::error!("Windows Firewall has no rule for the host: {error}");
    }
    crate::service::install(&program)?;
    log::info!("Installed {} at {}", env!("CARGO_PKG_VERSION"), program.display());
    Ok(())
}

/// Removes the service, the virtual display driver, the firewall's rule, the Start menu's shortcut, Settings' entry and
/// the program, asking an administrator to allow it first, as Settings › Apps starts it as the user.
pub fn uninstall() -> anyhow::Result<()> {
    if !crate::system::is_elevated() {
        let code = crate::system::run_as_administrator(&std::env::current_exe()?, UNINSTALL)?;
        anyhow::ensure!(code == 0, "uninstalling as an administrator failed ({code})");
        return Ok(());
    }
    crate::service::uninstall()?;
    if let Err(error) = crate::driver::uninstall() {
        log::error!("The virtual display driver stays: {error:#}");
    }
    // SAFETY: a plain call.
    if let Err(error) = firewall_rules().and_then(|rules| unsafe { rules.Remove(&BSTR::from(FIREWALL_RULE)) }) {
        log::error!("Windows Firewall's rule stays: {error}");
    }
    let _ = std::fs::remove_file(shortcut()?);
    let installed = installed_folder();
    // SAFETY: plain calls. Already gone is fine.
    let _ = unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, &HSTRING::from(PROTOCOL)) };
    let _ = unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, &HSTRING::from(APPS_ENTRY)) };
    if let Some(folder) = installed {
        // A running program can't delete itself, nor the folder it is in: a command does once this one has quit,
        // about three seconds on, from outside the folder. It deletes the host's own files and then the folder only if
        // nothing else is left in it, as the person may have chosen one that holds more.
        let files = [PROGRAM, "PinnaceHost.new.exe", "PinnaceHost.old"]
            .map(|name| format!("\"{}\"", folder.join(name).display()))
            .join(" ");
        let root = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        std::process::Command::new(root.join("System32").join("cmd.exe"))
            .raw_arg(format!(
                "/c ping -n 4 127.0.0.1 > nul & del /f /q {files} 2> nul & rd \"{}\" 2> nul",
                folder.display()
            ))
            .current_dir(&root)
            .creation_flags(CREATE_NO_WINDOW.0)
            .spawn()?;
    }
    log::info!("Uninstalled");
    Ok(())
}

/// Where the host is installed, or goes unless the person chooses another folder: `Program Files\Pinnace`.
pub fn folder() -> PathBuf {
    installed_folder().unwrap_or_else(|| {
        crate::system::known_folder(&FOLDERID_ProgramFiles, None)
            .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"))
            .join("Pinnace")
    })
}

/// The host's own folder in the one chosen, unless that is one already: choosing a drive or `Program Files` puts it in
/// a `Pinnace` folder there, not loose among everything else.
pub fn within(chosen: &Path) -> PathBuf {
    if chosen.file_name().is_some_and(|name| name.eq_ignore_ascii_case("Pinnace")) {
        return chosen.to_path_buf();
    }
    chosen.join("Pinnace")
}

/// The folder Settings › Apps' entry records, while the host is installed.
fn installed_folder() -> Option<PathBuf> {
    read_app_string("InstallLocation").map(PathBuf::from)
}

fn read_app_string(name: &str) -> Option<String> {
    let (key, value) = (HSTRING::from(APPS_ENTRY), HSTRING::from(name));
    let mut size = 0u32;
    // SAFETY: the first call only measures the text; the second writes at most `size` bytes into a buffer that large.
    unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, &key, &value, RRF_RT_REG_SZ, None, None, Some(&mut size)).ok().ok()?;
        let mut text = vec![0u16; size as usize / 2];
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            &key,
            &value,
            RRF_RT_REG_SZ,
            None,
            Some(text.as_mut_ptr().cast()),
            Some(&mut size),
        )
        .ok()
        .ok()?;
        let length = text.iter().position(|&unit| unit == 0).unwrap_or(text.len());
        Some(std::ffi::OsString::from_wide(&text[..length]).to_string_lossy().into_owned())
    }
}

fn newer_installed() -> bool {
    read_app_string("DisplayVersion").is_some_and(|v| crate::updater::newer(&v, env!("CARGO_PKG_VERSION")))
}

/// Gives the folder Program Files' protection, since the service runs the program in it as `SYSTEM`: owned by the
/// administrators, who with the system may change it, while users may only read and run it. A folder made elsewhere,
/// as at the root of another drive, would otherwise let any user replace the program.
fn protect(folder: &Path) -> anyhow::Result<()> {
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: the owner and access list point into the descriptor the conversion allocates, which is freed only after
    // they are applied.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            w!("O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)"),
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )?;
        let (mut owner, mut list) = (PSID::default(), std::ptr::null_mut());
        let (mut present, mut defaulted) = (BOOL::default(), BOOL::default());
        let protected = GetSecurityDescriptorOwner(descriptor, &mut owner, &mut defaulted)
            .and_then(|()| GetSecurityDescriptorDacl(descriptor, &mut present, &mut list, &mut defaulted))
            .and_then(|()| {
                SetNamedSecurityInfoW(
                    &HSTRING::from(folder.as_os_str()),
                    SE_FILE_OBJECT,
                    OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                    Some(owner),
                    None,
                    Some(list.cast_const()),
                    None,
                )
                .ok()
            });
        LocalFree(Some(HLOCAL(descriptor.0)));
        protected?;
    }
    Ok(())
}

/// The Start menu's shortcut, for everyone on the PC.
fn shortcut() -> anyhow::Result<PathBuf> {
    let programs =
        crate::system::known_folder(&FOLDERID_CommonPrograms, None).ok_or_else(|| anyhow::anyhow!("no Start menu"))?;
    Ok(programs.join("Pinnace Host.lnk"))
}

fn add_to_apps(program: &Path, hidden: bool) -> windows::core::Result<()> {
    let location = program.parent().unwrap_or(program).display().to_string();
    let icon = program.display().to_string();
    let uninstall = format!("\"{}\" {UNINSTALL}", program.display());
    let kilobytes = std::fs::metadata(program).map_or(0, |metadata| (metadata.len() / 1024) as u32);
    write_key(
        APPS_ENTRY,
        &[
            ("DisplayName", "Pinnace Host"),
            ("DisplayVersion", env!("CARGO_PKG_VERSION")),
            ("Publisher", "Pinnace"),
            ("DisplayIcon", &icon),
            ("InstallLocation", &location),
            ("UninstallString", &uninstall),
            ("URLInfoAbout", "https://pinnace.app"),
        ],
        &[("NoModify", 1), ("NoRepair", 1), ("EstimatedSize", kilobytes), (HIDDEN, u32::from(hidden))],
    )
}

/// Whether another app's remote-control switch hides the host's own Start menu shortcut.
pub fn hidden() -> bool {
    let (key, value) = (HSTRING::from(APPS_ENTRY), HSTRING::from(HIDDEN));
    let mut number = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: reads at most 4 bytes into `number`.
    unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            &key,
            &value,
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut number).cast()),
            Some(&mut size),
        )
        .is_ok()
            && number != 0
    }
}

/// Hides or restores the Start menu shortcut, keeping the program in place for the service, updates and URL commands.
pub fn set_hidden(program: &Path, hidden: bool) {
    let _ = write_key(APPS_ENTRY, &[], &[(HIDDEN, u32::from(hidden))]);
    if let Err(error) = sync_shortcut(program, hidden) {
        log::warn!("Couldn't restore the Start menu shortcut: {error}");
    }
}

fn sync_shortcut(program: &Path, hidden: bool) -> anyhow::Result<()> {
    if hidden {
        if let Ok(link) = shortcut() {
            let _ = std::fs::remove_file(link);
        }
        Ok(())
    } else {
        add_to_start(program)
    }
}

fn add_protocol(program: &Path) -> windows::core::Result<()> {
    let icon = format!("\"{}\",0", program.display());
    let command = format!("\"{}\" \"%1\"", program.display());
    write_key(PROTOCOL, &[("", "URL:Pinnace Host"), ("URL Protocol", "")], &[])?;
    write_key(&format!(r"{PROTOCOL}\DefaultIcon"), &[("", &icon)], &[])?;
    write_key(&format!(r"{PROTOCOL}\shell\open\command"), &[("", &command)], &[])
}

fn write_key(subkey: &str, strings: &[(&str, &str)], dwords: &[(&str, u32)]) -> windows::core::Result<()> {
    let mut key = HKEY::default();
    // SAFETY: the key is closed below; every value buffer outlives the call that writes it.
    unsafe {
        RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            &HSTRING::from(subkey),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut key,
            None,
        )
        .ok()?;
        let written = strings
            .iter()
            .map(|(name, text)| {
                let bytes: Vec<u8> = text.encode_utf16().chain(Some(0)).flat_map(u16::to_le_bytes).collect();
                let wide = HSTRING::from(*name);
                let ptr = if name.is_empty() { PCWSTR::null() } else { PCWSTR(wide.as_ptr()) };
                RegSetValueExW(key, ptr, None, REG_SZ, Some(&bytes)).ok()
            })
            .chain(dwords.iter().map(|(name, number)| {
                RegSetValueExW(key, &HSTRING::from(*name), None, REG_DWORD, Some(&number.to_le_bytes())).ok()
            }))
            .collect::<windows::core::Result<()>>();
        let _ = RegCloseKey(key);
        written
    }
}

fn add_to_start(program: &std::path::Path) -> anyhow::Result<()> {
    let shortcut = shortcut()?;
    // SAFETY: COM is set up on this thread before the shell's link is made; the strings outlive the calls.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(program.as_os_str()))?;
        link.SetDescription(&HSTRING::from("Pinnace Host"))?;
        link.cast::<IPersistFile>()?.Save(&HSTRING::from(shortcut.as_os_str()), true)?;
    }
    Ok(())
}

/// Lets devices reach `program` on any network and port: Windows calls a new network public until told otherwise, and
/// besides its own port the host listens for discovery and for the ways devices find through a NAT. Who gets in is the
/// host's to decide.
fn allow_through_firewall(program: &Path) -> windows::core::Result<()> {
    let rules = firewall_rules()?;
    // SAFETY: COM is set up on this thread by `firewall_rules`; the strings outlive the calls.
    unsafe {
        let rule: INetFwRule = CoCreateInstance(&NetFwRule, None, CLSCTX_INPROC_SERVER)?;
        rule.SetName(&BSTR::from(FIREWALL_RULE))?;
        rule.SetApplicationName(&BSTR::from(program.display().to_string()))?;
        rule.SetDirection(NET_FW_RULE_DIR_IN)?;
        rule.SetProfiles(NET_FW_PROFILE2_ALL.0)?;
        rule.SetAction(NET_FW_ACTION_ALLOW)?;
        rule.SetEnabled(VARIANT_TRUE)?;
        // Adding one of the same name keeps both, the other perhaps for a folder the host has left.
        rules.Remove(&BSTR::from(FIREWALL_RULE))?;
        rules.Add(&rule)
    }
}

fn firewall_rules() -> windows::core::Result<INetFwRules> {
    // SAFETY: COM is set up on this thread before the firewall's policy is made.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        CoCreateInstance::<_, INetFwPolicy2>(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER)?.Rules()
    }
}
