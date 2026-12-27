//! Keeping the host up to date, as the Mac host's `HostUpdater`: GitHub Releases' feed names the newest release of this
//! build's channel, test builds or releases, whose Windows build takes this program's place and starts in its stead. It
//! looks every hour and installs by itself once nothing has been busy for `IDLE_FOR`, unless that is turned off; the
//! panel, or an approved phone, may ask at once.
//!
//! A release has a build for this PC as `PinnaceHost-<version>-windows-<arch>.exe`; one without, as a Mac-only release,
//! is no update here. What is downloaded must say it is that version (`--version`) before it replaces this program,
//! which is kept beside it until the next start, as Windows doesn't let a running program be deleted.

use std::ffi::c_void;
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use pinnace_core::wire::UpdateStage;
use pinnace_host_common::Trust;
use ring::signature::{ED25519, UnparsedPublicKey};
use windows::Win32::Networking::WinHttp::{
    INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_DISABLE_REDIRECTS, WINHTTP_FLAG_SECURE,
    WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle,
    WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;
use windows::core::{HSTRING, PCWSTR, w};

use crate::hub::Hub;
use crate::i18n::{T, t, tf};
use crate::service::IN_BACKGROUND;

/// The releases, on github.com.
const FEED: &str = "/hiouttime/PinnaceHost/releases.atom";
const DOWNLOADS: &str = "/hiouttime/PinnaceHost/releases/download";
const CHECK_EVERY: Duration = Duration::from_secs(60 * 60);
/// How long nothing must be busy before an update installs by itself, and how often that is looked at.
const IDLE_FOR: Duration = Duration::from_secs(30);
const IDLE_POLL: Duration = Duration::from_secs(5);
/// Given to the host started in this one's place, which waits for this one to quit.
pub const UPDATED: &str = "--updated";
/// Kept in the data folder while updates don't install by themselves.
const MANUAL: &str = "no-automatic-updates";
/// The public half of the key Pinnace's Windows builds are signed with (ed25519): a build is installed only with its
/// signature of the whole file beside it, as `<build>.sig`.
const SIGNED_BY: &[u8] = &[
    0xf5, 0x51, 0x49, 0x13, 0x88, 0xd9, 0x54, 0xfc, 0x05, 0xd8, 0x7d, 0xfa, 0x8c, 0xa6, 0x99, 0xc1, 0x43, 0x16, 0xfb, 0x4a,
    0x64, 0x47, 0x7c, 0x71, 0x81, 0x29, 0x91, 0xac, 0x58, 0x5a, 0x88, 0xba,
];

#[derive(Clone, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Checking,
    UpToDate,
    /// A newer version, with a build for this PC.
    Available(String),
    Updating(String),
    /// Why the last check or install failed, in the person's words.
    Failed(String),
}

pub struct Updater {
    hub: Arc<Hub>,
    trust: Arc<Trust>,
    phase: Mutex<Phase>,
}

impl Updater {
    pub fn new(hub: Arc<Hub>, trust: Arc<Trust>) -> Arc<Self> {
        Arc::new(Updater { hub, trust, phase: Mutex::new(Phase::Idle) })
    }

    pub fn phase(&self) -> Phase {
        self.lock().clone()
    }

    /// The newer version found, which phones offer to install.
    pub fn available(&self) -> Option<String> {
        match self.phase() {
            Phase::Available(version) => Some(version),
            _ => None,
        }
    }

    /// Looks every hour, and installs what it finds once nothing has been busy for a while, unless that is turned off.
    /// Not in a debug build, which a release would replace.
    pub fn run(self: Arc<Self>) {
        if cfg!(debug_assertions) {
            return;
        }
        std::thread::spawn(move || {
            let mut checked: Option<Instant> = None;
            let mut idle_since: Option<Instant> = None;
            loop {
                if checked.is_none_or(|checked| checked.elapsed() >= CHECK_EVERY) {
                    checked = Some(Instant::now());
                    self.check(false);
                }
                let waiting = automatic() && self.available().is_some() && !self.busy(None);
                idle_since = waiting.then(|| idle_since.unwrap_or_else(Instant::now));
                if idle_since.is_some_and(|since| since.elapsed() >= IDLE_FOR) {
                    idle_since = None;
                    self.install_available();
                }
                std::thread::sleep(IDLE_POLL);
            }
        });
    }

    /// Looks for a newer version. When the person asked (`manual`), it shows that it looks, that there is none for a
    /// moment, and that it couldn't look.
    pub fn check(&self, manual: bool) {
        {
            let mut phase = self.lock();
            if matches!(*phase, Phase::Updating(_)) {
                return;
            }
            if manual {
                *phase = Phase::Checking;
            }
        }
        match newest() {
            Ok(Some(version)) => self.set(Phase::Available(version)),
            Ok(None) if manual => {
                self.set(Phase::UpToDate);
                std::thread::sleep(Duration::from_secs(3));
                let mut phase = self.lock();
                if *phase == Phase::UpToDate {
                    *phase = Phase::Idle;
                }
            }
            Ok(None) => self.set(Phase::Idle),
            Err(error) => {
                log::warn!("Couldn't check for updates: {error:#}");
                let mut phase = self.lock();
                if manual && *phase == Phase::Checking {
                    *phase = Phase::Failed(t(T::Unreachable).to_owned());
                }
            }
        }
    }

    /// Installs the newer version found, as the panel's button, or nothing busy for a while, asks.
    pub fn install_available(&self) {
        let Some(version) = self.available() else { return };
        if !self.begin(&version) {
            return;
        }
        match replace(&version) {
            Ok(exe) => self.relaunch(&exe),
            Err(message) => self.fail(message),
        }
    }

    /// Updates the host for the phone with `key` (section 3, update stream), telling it each stage: when no other
    /// phone is using the PC, to the newest version, looked for first.
    pub fn install_for(&self, key: &str, report: impl Fn(UpdateStage)) {
        if matches!(self.phase(), Phase::Updating(_)) {
            return self.follow(report);
        }
        if self.busy(Some(key)) {
            return report(UpdateStage::Busy);
        }
        report(UpdateStage::Checking);
        let newest = newest().or_else(|error| {
            log::warn!("Couldn't check for updates: {error:#}");
            self.available().map(Some).ok_or(())
        });
        let Ok(newest) = newest else {
            self.set(Phase::Failed(t(T::Unreachable).to_owned()));
            return report(UpdateStage::Failed);
        };
        let Some(version) = newest else {
            self.set(Phase::Idle);
            return report(UpdateStage::UpToDate);
        };
        if !self.begin(&version) {
            return self.follow(report);
        }
        report(UpdateStage::Installing);
        match replace(&version) {
            Ok(exe) => {
                report(UpdateStage::Restarting);
                // For the phone to hear it before the connection ends.
                std::thread::sleep(Duration::from_millis(300));
                self.relaunch(&exe);
            }
            Err(message) => self.fail(message),
        }
        report(UpdateStage::Failed);
    }

    /// Tells a phone that asks while an update is being installed how it goes: failed, should it end with the host
    /// still here.
    fn follow(&self, report: impl Fn(UpdateStage)) {
        report(UpdateStage::Installing);
        while matches!(self.phase(), Phase::Updating(_)) {
            std::thread::sleep(Duration::from_millis(250));
        }
        report(UpdateStage::Failed);
    }

    /// Whether restarting now would cut off a phone other than the one with `except`, or one pairing.
    fn busy(&self, except: Option<&str>) -> bool {
        self.hub.busy(except) || self.trust.window().is_some()
    }

    /// Starts installing `version`, unless an update is being installed already.
    fn begin(&self, version: &str) -> bool {
        let mut phase = self.lock();
        if matches!(*phase, Phase::Updating(_)) {
            return false;
        }
        log::info!("Installing {version}");
        *phase = Phase::Updating(version.to_owned());
        true
    }

    /// Moves to `next`, unless an update is being installed: that ends only in failing or restarting.
    fn set(&self, next: Phase) {
        let mut phase = self.lock();
        if !matches!(*phase, Phase::Updating(_)) {
            *phase = next;
        }
    }

    fn fail(&self, message: String) {
        log::error!("{message}");
        *self.lock() = Phase::Failed(message);
    }

    /// Starts the program now at `exe` in this one's place and quits. Returns only when it couldn't.
    fn relaunch(&self, exe: &Path) {
        if crate::system::is_agent() {
            // Installing stops the service, which ends this host before it returns, and starts it from the new program.
            let installed = Command::new(exe).arg(crate::install::INSTALL).creation_flags(CREATE_NO_WINDOW.0).status();
            return self.fail(tf(T::Failed, installed.map_or_else(|error| error.to_string(), |status| status.to_string())));
        }
        let kept = std::env::args().skip(1).filter(|argument| !["--pair", IN_BACKGROUND, UPDATED].contains(&argument.as_str()));
        if let Err(error) = Command::new(exe).args(kept).args([IN_BACKGROUND, UPDATED]).spawn() {
            return self.fail(tf(T::Failed, error));
        }
        log::info!("Updated; restarting");
        // Quitting the panel takes its icon away first.
        let _ = slint::quit_event_loop();
        std::thread::sleep(Duration::from_secs(2));
        std::process::exit(0);
    }

    fn lock(&self) -> MutexGuard<'_, Phase> {
        self.phase.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Whether updates install by themselves: unless turned off.
pub fn automatic() -> bool {
    !crate::system::data_dir().join(MANUAL).exists()
}

pub fn set_automatic(on: bool) {
    let marker = crate::system::data_dir().join(MANUAL);
    let changed = if on { std::fs::remove_file(&marker) } else { std::fs::write(&marker, b"") };
    if let Err(error) = changed {
        log::warn!("Couldn't turn automatic updates {}: {error}", if on { "on" } else { "off" });
    }
}

/// Deletes the programs updates replaced. One still running, as the system service's until it restarts, stays.
pub fn clean_up() {
    let Ok(exe) = std::env::current_exe() else { return };
    let (Some(dir), Some(stem)) = (exe.parent(), exe.file_stem()) else { return };
    let prefix = format!("{}.", stem.to_string_lossy());
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(&prefix) && name.ends_with(".old") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// The newest release of this build's channel, when it is newer than this host and has a build for this PC. A test
/// build, whose version has a pre-release suffix (`0.1.9-beta.1`), takes only test builds, and a release only releases:
/// a PC stays on the channel of the build it was installed from.
fn newest() -> anyhow::Result<Option<String>> {
    let mut feed = Vec::new();
    let status = fetch("GET", FEED, true, &mut feed)?;
    anyhow::ensure!(status == 200, "the releases feed answered {status}");
    let feed = String::from_utf8_lossy(&feed);
    let current = env!("CARGO_PKG_VERSION");
    let Some(version) = feed
        .split("<entry>")
        .skip(1)
        .filter_map(|entry| entry.split("/releases/tag/").nth(1))
        .filter_map(|tag| tag.split('"').next())
        .map(|tag| tag.trim_start_matches('v'))
        .find(|version| version.contains('-') == current.contains('-'))
    else {
        return Ok(None);
    };
    if !newer(version, current) {
        return Ok(None);
    }
    let version = version.to_owned();
    match fetch("HEAD", &build(&version), false, &mut std::io::sink())? {
        200 | 302 => Ok(Some(version)),
        404 => {
            log::info!("{version} has no build for this PC");
            Ok(None)
        }
        status => anyhow::bail!("{version}'s build answered {status}"),
    }
}

/// Compares two SemVer strings (`X.Y.Z` or `X.Y.Z-pre.N`): stable outranks pre-release of the same `X.Y.Z`, and numeric
/// segments compare by value (`beta.10` > `beta.9`).
pub fn newer(version: &str, than: &str) -> bool {
    let key = |v: &str| {
        let (main, pre) = v.split_once('-').unwrap_or((v, ""));
        let mut parts: Vec<u64> = main.split('.').map(|part| part.parse().unwrap_or(0)).collect();
        parts.push(u64::from(pre.is_empty()));
        parts.extend(pre.split(|c: char| !c.is_ascii_digit()).filter_map(|s| s.parse::<u64>().ok()));
        parts
    };
    key(version) > key(than)
}

/// Where `version`'s build for this PC is, on github.com.
fn build(version: &str) -> String {
    let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "x64" };
    format!("{DOWNLOADS}/v{version}/PinnaceHost-{version}-windows-{arch}.exe")
}

/// Downloads `version`'s build and puts it where this program is, once it is signed with Pinnace's key and says it is
/// that version; answers where, or why it couldn't, in the person's words.
fn replace(version: &str) -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|error| tf(T::Failed, error))?;
    let path = build(version);
    let downloaded = download(&path).and_then(|build| Ok((build, download(&format!("{path}.sig"))?)));
    let (build, signature) = downloaded.map_err(|error| {
        log::error!("Couldn't download {version}: {error:#}");
        t(T::DownloadFailed).to_owned()
    })?;
    if UnparsedPublicKey::new(&ED25519, SIGNED_BY).verify(&build, &signature).is_err() {
        log::error!("{version}'s build isn't signed with Pinnace's key");
        return Err(t(T::SignatureInvalid).to_owned());
    }
    let new = exe.with_extension("new.exe");
    std::fs::write(&new, &build).map_err(|error| tf(T::Failed, error))?;
    // A signed build of another version, as an older one put up again under a newer tag, isn't installed.
    let said = Command::new(&new).arg("--version").output();
    let said = said.map(|said| String::from_utf8_lossy(&said.stdout).trim().to_owned());
    if !said.as_ref().is_ok_and(|said| said == version) {
        log::error!("{version}'s build says it is {said:?}");
        let _ = std::fs::remove_file(&new);
        return Err(t(T::SignatureInvalid).to_owned());
    }
    let old = exe.with_extension("old");
    let _ = std::fs::remove_file(&old);
    if let Err(error) = std::fs::rename(&exe, &old) {
        let _ = std::fs::remove_file(&new);
        return Err(tf(T::Failed, error));
    }
    if let Err(error) = std::fs::rename(&new, &exe) {
        let _ = std::fs::rename(&old, &exe);
        return Err(tf(T::Failed, error));
    }
    Ok(exe)
}

/// Downloads a release's file at `path`.
fn download(path: &str) -> anyhow::Result<Vec<u8>> {
    let mut body = Vec::new();
    let status = fetch("GET", path, true, &mut body)?;
    anyhow::ensure!(status == 200, "{path} answered {status}");
    Ok(body)
}

/// A WinHTTP handle, closed when dropped.
struct Internet(*mut c_void);

impl Internet {
    fn new(handle: *mut c_void) -> windows::core::Result<Self> {
        if handle.is_null() {
            return Err(windows::core::Error::from_win32());
        }
        Ok(Internet(handle))
    }
}

impl Drop for Internet {
    fn drop(&mut self) {
        // SAFETY: a handle WinHTTP opened, closed once.
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

/// Asks github.com for `path`, writing what comes back to `body`, and answers the status. Redirects are followed only
/// when `follow`: GitHub sends a release's files from elsewhere.
fn fetch(verb: &str, path: &str, follow: bool, body: &mut impl Write) -> anyhow::Result<u32> {
    // SAFETY: each handle is closed before the one it was opened from (dropped in reverse), and every buffer outlives
    // the call that fills it.
    unsafe {
        let session = Internet::new(WinHttpOpen(
            w!("Pinnace Host"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ))?;
        WinHttpSetTimeouts(session.0, 10_000, 10_000, 30_000, 30_000)?;
        let connection = Internet::new(WinHttpConnect(session.0, w!("github.com"), INTERNET_DEFAULT_HTTPS_PORT, 0))?;
        let request = Internet::new(WinHttpOpenRequest(
            connection.0,
            &HSTRING::from(verb),
            &HSTRING::from(path),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ))?;
        if !follow {
            WinHttpSetOption(
                Some(request.0.cast_const()),
                WINHTTP_OPTION_DISABLE_FEATURE,
                Some(&WINHTTP_DISABLE_REDIRECTS.to_le_bytes()),
            )?;
        }
        WinHttpSendRequest(request.0, None, None, 0, 0, 0)?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())?;
        let mut status = 0u32;
        let mut size = size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&raw mut status).cast()),
            &mut size,
            std::ptr::null_mut(),
        )?;
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let mut read = 0u32;
            WinHttpReadData(request.0, buffer.as_mut_ptr().cast(), buffer.len() as u32, &mut read)?;
            if read == 0 {
                return Ok(status);
            }
            body.write_all(&buffer[..read as usize])?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `SIGNED_BY` is the release signing key's: this is its signature of "Pinnace Host".
    #[test]
    fn signing_key() {
        let signature = "08b7323af578eaf7bab15d9f3a83dfa64b75fc9c1715b044fd9aa347b66d07a6\
                         71f18e7d14a9e3f0ce9d6d5db3bbc75aeae011396e6be43fd92c5522ac8e3205";
        let signature: Vec<u8> =
            (0..signature.len()).step_by(2).map(|at| u8::from_str_radix(&signature[at..at + 2], 16).unwrap()).collect();
        assert!(UnparsedPublicKey::new(&ED25519, SIGNED_BY).verify(b"Pinnace Host", &signature).is_ok());
        assert!(UnparsedPublicKey::new(&ED25519, SIGNED_BY).verify(b"Pinnace Hosts", &signature).is_err());
    }
}
