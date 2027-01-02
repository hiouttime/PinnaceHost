//! What the phone's launcher lists (feature `launcher`), as the Mac host's `AppLauncher` lists the Mac's: the PC's
//! open windows front to back, the taskbar's apps, every app in Start, and their icons and previews.
//!
//! An app is keyed by the path it opens from, as on the Mac: a program's `.exe`, a taskbar pin's `.lnk`, or
//! `shell:AppsFolder\…` for an entry of Start, which covers Store apps too. Each key opens with `ShellExecuteEx`, and
//! the shell draws each one's icon.
//!
//! The functions here use COM: call them on a thread that initialized it.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use jpeg_encoder::{ColorType, Encoder};
use pinnace_protocol::codec::{DockApp, LauncherApp, LauncherContents, LauncherWindow};
use windows::Win32::Foundation::{FILETIME, HANDLE, HWND, LPARAM, RECT, SIZE};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleBitmap, CreateCompatibleDC, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, GetDC, GetDIBits, GetObjectW, HALFTONE, HBITMAP, HDC, ReleaseDC, SRCCOPY, SelectObject,
    SetStretchBltMode, StretchBlt,
};
use windows::Win32::Storage::EnhancedStorage::{PKEY_AppUserModel_ID, PKEY_Link_TargetParsingPath};
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ};
use windows::Win32::System::RemoteDesktop::{WTS_PROCESS_INFOW, WTSEnumerateProcessesW, WTSFreeMemory};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, GetProcessTimes, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, IShellItem, IShellItem2, IShellItemImageFactory, IShellLinkW,
    KF_FLAG_DEFAULT, SHCreateItemFromParsingName, SHGetKnownFolderItem, SIGDN, SIGDN_NORMALDISPLAY,
    SIGDN_PARENTRELATIVEPARSING, SIIGBF_ICONONLY, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GW_OWNER, GWL_EXSTYLE, GetClassNameW, GetWindow, GetWindowLongW,
    GetWindowPlacement, GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsHungAppWindow,
    IsIconic, IsWindowVisible, WINDOWPLACEMENT, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, HSTRING, Interface, Owned, PWSTR};

use crate::system::taken;

/// An app's icon goes out at 160 × 160, as the Mac's.
const ICON: i32 = 160;
/// A window's preview is at most this wide or tall.
const THUMBNAIL: i32 = 600;
/// What the path of an entry of Start begins with; its AppUserModelID follows.
const APPS_FOLDER: &str = "shell:AppsFolder\\";

/// The launcher's lists, with `apps` as Start's (`crate::apps`). `scale` is the stage's, to give the windows' sizes in
/// points.
pub fn contents(scale: f64, apps: Vec<LauncherApp>) -> LauncherContents {
    let windows = windows(scale);
    let open = windows.iter().filter_map(|window| window_taskbar_app(window, &apps)).collect();
    LauncherContents { dock: taskbar(pins(), open), apps, windows, notice: None }
}

/// The windows a person switches between with Alt+Tab, front to back.
pub fn app_windows() -> Vec<HWND> {
    top_windows().into_iter().filter(|window| is_app_window(*window)).collect()
}

/// Every top-level window on the desktop this thread is attached to, front to back.
pub fn top_windows() -> Vec<HWND> {
    unsafe extern "system" fn found(window: HWND, list: LPARAM) -> BOOL {
        // SAFETY: `list` is the Vec `top_windows` passed, alive for the enumeration.
        unsafe { (*(list.0 as *mut Vec<HWND>)).push(window) };
        true.into()
    }
    let mut list: Vec<HWND> = Vec::new();
    // SAFETY: the callback only touches `list`, which outlives the call.
    unsafe {
        let _ = EnumWindows(Some(found), LPARAM(&mut list as *mut Vec<HWND> as isize));
    }
    list
}

pub fn class_name(window: HWND) -> String {
    let mut buffer = [0u16; 128];
    // SAFETY: the buffer's length bounds what is written.
    let length = unsafe { GetClassNameW(window, &mut buffer) };
    String::from_utf16_lossy(&buffer[..length.max(0) as usize])
}

pub fn window_title(window: HWND) -> String {
    // SAFETY: plain queries; the buffer's length bounds what is written.
    unsafe {
        let length = GetWindowTextLengthW(window);
        if length <= 0 {
            return String::new();
        }
        let mut buffer = vec![0u16; length as usize + 1];
        let copied = GetWindowTextW(window, &mut buffer);
        String::from_utf16_lossy(&buffer[..copied.max(0) as usize])
    }
}

pub fn window_pid(window: HWND) -> u32 {
    let mut pid = 0;
    // SAFETY: a plain query.
    unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    pid
}

/// Hidden by the compositor: a Store app's window while suspended, or one on another virtual desktop.
pub fn is_cloaked(window: HWND) -> bool {
    let mut cloaked = 0u32;
    // SAFETY: the attribute is a u32, written into `cloaked`.
    unsafe {
        DwmGetWindowAttribute(window, DWMWA_CLOAKED, (&mut cloaked as *mut u32).cast(), size_of::<u32>() as u32).is_ok()
            && cloaked != 0
    }
}

/// A top-level window of an app, as Alt+Tab lists them: shown, not a tool window or owned by another, titled, and not
/// the desktop or the taskbar.
pub fn is_app_window(window: HWND) -> bool {
    // SAFETY: plain queries on a window that may be gone, which then answer nothing.
    unsafe {
        if !IsWindowVisible(window).as_bool() || GetWindow(window, GW_OWNER).is_ok_and(|owner| !owner.is_invalid()) {
            return false;
        }
        if GetWindowLongW(window, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0 || GetWindowTextLengthW(window) <= 0 {
            return false;
        }
    }
    if window_pid(window) == unsafe { GetCurrentProcessId() } || is_cloaked(window) {
        return false;
    }
    !matches!(class_name(window).as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
}

/// The window's size when it isn't minimized, in pixels.
fn normal_size(window: HWND) -> (i32, i32) {
    // SAFETY: plain queries into structures of the right size.
    unsafe {
        if IsIconic(window).as_bool() {
            let mut placement = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
            if GetWindowPlacement(window, &mut placement).is_ok() {
                let rect = placement.rcNormalPosition;
                return (rect.right - rect.left, rect.bottom - rect.top);
            }
        }
        let mut rect = RECT::default();
        let _ = GetWindowRect(window, &mut rect);
        (rect.right - rect.left, rect.bottom - rect.top)
    }
}

/// Process `pid`, to ask Windows about; closed as it drops.
pub fn open_process(pid: u32) -> Option<Owned<HANDLE>> {
    // SAFETY: nothing else closes the handle.
    unsafe { Some(Owned::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?)) }
}

/// The program a process runs.
pub fn process_path(pid: u32) -> Option<String> {
    let process = open_process(pid)?;
    let mut buffer = [0u16; 1024];
    let mut size = buffer.len() as u32;
    // SAFETY: the process is open; the buffer's length is passed in `size`.
    unsafe { QueryFullProcessImageNameW(*process, PROCESS_NAME_WIN32, PWSTR(buffer.as_mut_ptr()), &mut size) }.ok()?;
    Some(String::from_utf16_lossy(&buffer[..size as usize]))
}

/// Whether `path` is ApplicationFrameHost, which frames Store apps' windows: the app's own process is another.
pub fn is_app_frame(path: &str) -> bool {
    path.to_lowercase().ends_with("\\applicationframehost.exe")
}

/// The process behind a window. A Store app's window belongs to ApplicationFrameHost, which frames the app's own
/// window inside it: that one's process is the app.
pub fn window_app(window: HWND) -> (u32, Option<String>) {
    let pid = window_pid(window);
    let path = process_path(pid);
    if path.as_deref().is_some_and(is_app_frame) {
        unsafe extern "system" fn child(window: HWND, found: LPARAM) -> BOOL {
            // SAFETY: `found` is the pair `window_app` passed, alive for the enumeration.
            let found = unsafe { &mut *(found.0 as *mut (u32, u32)) };
            let pid = window_pid(window);
            if pid != found.0 {
                found.1 = pid;
                return false.into();
            }
            true.into()
        }
        let mut found = (pid, 0u32);
        // SAFETY: the callback only touches `found`, which outlives the call.
        unsafe {
            let _ = EnumChildWindows(Some(window), Some(child), LPARAM(&mut found as *mut (u32, u32) as isize));
        }
        if found.1 != 0 {
            return (found.1, process_path(found.1));
        }
    }
    (pid, path)
}

fn wide(text: &str) -> HSTRING {
    HSTRING::from(text)
}

/// What a program calls itself: its file description, such as "Notepad", else its file name.
pub fn program_name(path: &str) -> String {
    file_description(path).filter(|name| !name.trim().is_empty()).unwrap_or_else(|| {
        Path::new(path).file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default()
    })
}

fn file_description(path: &str) -> Option<String> {
    let path = wide(path);
    // SAFETY: the version block is read only within `data`, through the pointers VerQueryValueW gives into it.
    unsafe {
        let size = GetFileVersionInfoSizeW(&path, None);
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        GetFileVersionInfoW(&path, None, size, data.as_mut_ptr().cast()).ok()?;
        let mut pointer: *mut core::ffi::c_void = std::ptr::null_mut();
        let mut length = 0u32;
        if !VerQueryValueW(data.as_ptr().cast(), &wide("\\VarFileInfo\\Translation"), &mut pointer, &mut length).as_bool()
            || length < 4
        {
            return None;
        }
        let translation = std::slice::from_raw_parts(pointer as *const u16, 2);
        let key = format!("\\StringFileInfo\\{:04x}{:04x}\\FileDescription", translation[0], translation[1]);
        if !VerQueryValueW(data.as_ptr().cast(), &wide(&key), &mut pointer, &mut length).as_bool() || length == 0 {
            return None;
        }
        let text = std::slice::from_raw_parts(pointer as *const u16, length as usize);
        let end = text.iter().position(|unit| *unit == 0).unwrap_or(text.len());
        Some(String::from_utf16_lossy(&text[..end]))
    }
}

fn windows(scale: f64) -> Vec<LauncherWindow> {
    app_windows()
        .into_iter()
        .filter_map(|window| {
            let (width, height) = normal_size(window);
            if width < 100 || height < 100 {
                return None;
            }
            let (pid, path) = window_app(window);
            let app_name = path.as_deref().map(program_name).unwrap_or_default();
            Some(LauncherWindow {
                id: window.0 as usize as u32,
                pid: pid as i32,
                title: window_title(window),
                app_name,
                app_path: path,
                width: f64::from(width) / scale,
                height: f64::from(height) / scale,
            })
        })
        .collect()
}

/// What tells an app's windows from another's.
pub struct AppIdentity {
    /// Its AppUserModelID, by which Windows gathers an app's windows under its button. Not every app has one.
    id: Option<String>,
    program: Option<String>,
}

impl AppIdentity {
    /// The app `path` opens. `program` is what Start says it starts, for one of Start's.
    pub fn of_app(path: &str, program: Option<String>) -> AppIdentity {
        if let Some(entry) = path.strip_prefix(APPS_FOLDER) {
            return AppIdentity { id: Some(entry.into()), program };
        }
        if path.to_lowercase().ends_with(".lnk") {
            return AppIdentity::of_link(Path::new(path));
        }
        AppIdentity { id: None, program: Some(path.into()) }
    }

    fn of_link(path: &Path) -> AppIdentity {
        let link = load_link(path);
        AppIdentity {
            id: link.as_ref().and_then(|link| app_id(&link.cast().ok()?)),
            program: link.as_ref().and_then(link_target),
        }
    }

    /// The app `window` belongs to, whose process `pid` runs `program` (`window_app`).
    pub fn of_window(window: HWND, pid: u32, program: String) -> AppIdentity {
        AppIdentity { id: window_app_id(window, pid, &program), program: Some(program) }
    }

    pub fn is_same_app(&self, other: &AppIdentity) -> bool {
        same(&self.id, &other.id) || same(&self.program, &other.program)
    }

    /// The processor time the processes running its program have used, which tells an app still starting from one at
    /// rest; `None` when none runs.
    pub fn processor_time(&self) -> Option<Duration> {
        self.program.as_ref()?;
        let mut list: *mut WTS_PROCESS_INFOW = std::ptr::null_mut();
        let mut count = 0u32;
        // SAFETY: the call allocates `count` entries, copied before they are freed.
        let pids: Vec<u32> = unsafe {
            WTSEnumerateProcessesW(None, 0, 1, &mut list, &mut count).ok()?;
            let processes = std::slice::from_raw_parts(list, count as usize);
            let pids = processes.iter().map(|process| process.ProcessId).collect();
            WTSFreeMemory(list.cast());
            pids
        };
        let own = pids.into_iter().filter(|pid| same(&process_path(*pid), &self.program));
        own.filter_map(process_time).reduce(|a, b| a + b)
    }
}

/// The processor time process `pid` has used, in programs and in Windows itself.
fn process_time(pid: u32) -> Option<Duration> {
    let process = open_process(pid)?;
    let (mut created, mut ended, mut kernel, mut user) = Default::default();
    // SAFETY: the process is open; each time is written into one of its own.
    unsafe { GetProcessTimes(*process, &mut created, &mut ended, &mut kernel, &mut user) }.ok()?;
    // In units of 100 ns.
    let time = |time: FILETIME| {
        Duration::from_nanos(((u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)) * 100)
    };
    Some(time(kernel) + time(user))
}

fn same(one: &Option<String>, other: &Option<String>) -> bool {
    matches!((one, other), (Some(one), Some(other)) if one.to_lowercase() == other.to_lowercase())
}

/// An app as the taskbar knows it: a pin, or what an open window belongs to.
struct TaskbarApp {
    /// What opens it.
    path: String,
    name: String,
    identity: AppIdentity,
}

/// The taskbar's apps: the pins, running or not, then those only running, by name.
fn taskbar(pins: Vec<TaskbarApp>, mut open: Vec<TaskbarApp>) -> Vec<DockApp> {
    open.sort_by_key(|app| app.name.to_lowercase());
    let mut bar: Vec<(TaskbarApp, bool)> = pins.into_iter().map(|pin| (pin, false)).collect();
    for app in open {
        let place = bar
            .iter()
            .position(|(shown, _)| same(&shown.identity.id, &app.identity.id))
            .or_else(|| bar.iter().position(|(shown, _)| same(&shown.identity.program, &app.identity.program)));
        match place {
            Some(place) => bar[place].1 = true,
            None => bar.push((app, true)),
        }
    }
    bar.into_iter()
        .map(|(app, is_running)| DockApp { path: app.path, name: app.name, is_running, badge: None })
        .collect()
}

/// The app `window` belongs to, as Start has it where Start does, for its name there and since a Store app's program
/// can't be started by its path.
fn window_taskbar_app(window: &LauncherWindow, apps: &[LauncherApp]) -> Option<TaskbarApp> {
    let program = window.app_path.clone()?;
    let identity = AppIdentity::of_window(HWND(window.id as usize as *mut _), window.pid as u32, program.clone());
    let entry = identity.id.as_ref().map(|id| format!("{APPS_FOLDER}{id}").to_lowercase());
    let listed = apps.iter().find(|app| Some(app.path.to_lowercase()) == entry);
    Some(TaskbarApp {
        path: listed.map_or(program, |app| app.path.clone()),
        name: listed.map_or_else(|| window.app_name.clone(), |app| app.name.clone()),
        identity,
    })
}

/// The AppUserModelID of `window`: the one set on it, else its process's, which every Store app has.
fn window_app_id(window: HWND, pid: u32, program: &str) -> Option<String> {
    // SAFETY: queries on a window that may be gone, which then answers nothing, and on an open process; the buffer's
    // length is passed in `length`.
    unsafe {
        let set = SHGetPropertyStoreForWindow::<IPropertyStore>(window).ok().and_then(|store| app_id(&store));
        if set.is_some() {
            return set;
        }
        // File Explorer's pin has this and no program to tell it by.
        if program.to_lowercase().ends_with("\\explorer.exe") {
            return Some("Microsoft.Windows.Explorer".into());
        }
        let process = open_process(pid)?;
        let mut buffer = [0u16; 256];
        let mut length = buffer.len() as u32;
        let answer = GetApplicationUserModelId(*process, &mut length, Some(PWSTR(buffer.as_mut_ptr())));
        // The length counts the null at the end.
        answer.is_ok().then(|| String::from_utf16_lossy(&buffer[..(length as usize).saturating_sub(1)]))
    }
}

fn app_id(store: &IPropertyStore) -> Option<String> {
    // SAFETY: a COM call on an interface that lives for it; the value is freed as it drops.
    let id = unsafe { store.GetValue(&PKEY_AppUserModel_ID) }.ok()?.to_string();
    (!id.is_empty()).then_some(id)
}

/// The taskbar's pins, which Windows keeps as shortcuts in a folder of the user's.
fn pins() -> Vec<TaskbarApp> {
    let Some(roaming) = crate::system::user_app_data() else { return vec![] };
    let pinned = roaming.join("Microsoft\\Internet Explorer\\Quick Launch\\User Pinned\\TaskBar");
    let Ok(entries) = std::fs::read_dir(pinned) else { return vec![] };
    let mut pins: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("lnk")))
        .collect();
    pins.sort();
    pins.into_iter()
        .map(|path| TaskbarApp {
            name: path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default(),
            identity: AppIdentity::of_link(&path),
            path: path.to_string_lossy().into_owned(),
        })
        .collect()
}

fn load_link(path: &Path) -> Option<IShellLinkW> {
    // SAFETY: COM calls on this thread's apartment.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        link.cast::<IPersistFile>().ok()?.Load(&wide(&path.to_string_lossy()), STGM_READ).ok()?;
        Some(link)
    }
}

/// The program a shortcut starts, when it starts one by its path.
fn link_target(link: &IShellLinkW) -> Option<String> {
    let mut buffer = [0u16; 1024];
    // SAFETY: the buffer's length bounds what GetPath writes.
    unsafe { link.GetPath(&mut buffer, std::ptr::null_mut(), 0) }.ok()?;
    let end = buffer.iter().position(|unit| *unit == 0).unwrap_or(buffer.len());
    (end > 0).then(|| String::from_utf16_lossy(&buffer[..end]))
}

fn display_name(item: &IShellItem, kind: SIGDN) -> Option<String> {
    // SAFETY: a COM call on an interface that lives for it.
    unsafe { item.GetDisplayName(kind) }.ok().and_then(taken)
}

/// The program an entry of Start starts, which a Store app has none of.
fn start_program(item: &IShellItem) -> Option<String> {
    // SAFETY: a COM call on an interface that lives for it.
    unsafe { item.cast::<IShellItem2>().ok()?.GetString(&PKEY_Link_TargetParsingPath) }.ok().and_then(taken)
}

/// What the shell calls whatever `path` opens, such as an app in Start or a shortcut.
pub fn shell_name(path: &str) -> Option<String> {
    // SAFETY: a COM call on this thread's apartment.
    let item: IShellItem = unsafe { SHCreateItemFromParsingName(&wide(path), None) }.ok()?;
    display_name(&item, SIGDN_NORMALDISPLAY)
}

/// An app in Start, with the program it starts when it isn't a Store app.
pub type StartApp = (LauncherApp, Option<String>);

/// Every app in Start, sorted by name: what the Apps folder holds, Store apps included, without its documents and
/// uninstallers. `SYSTEM` gets none: `crate::apps` asks as the person signed in.
pub fn apps() -> windows::core::Result<Vec<StartApp>> {
    let mut apps = Vec::new();
    // SAFETY: COM calls on this thread's apartment; each item is released when dropped.
    unsafe {
        let folder: IShellItem = SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)?;
        let items: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
        let mut seen = HashSet::new();
        loop {
            let mut slot = [None];
            let mut fetched = 0u32;
            if items.Next(&mut slot, Some(&mut fetched)).is_err() || fetched == 0 {
                break;
            }
            let Some(item) = slot[0].take() else { break };
            let (Some(name), Some(parsing)) =
                (display_name(&item, SIGDN_NORMALDISPLAY), display_name(&item, SIGDN_PARENTRELATIVEPARSING))
            else {
                continue;
            };
            if !is_app(&name, &parsing) || !seen.insert(parsing.to_lowercase()) {
                continue;
            }
            let file_name = if parsing.contains('\\') || parsing.contains('/') {
                Path::new(&parsing.replace('/', "\\"))
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
                    .unwrap_or_else(|| name.clone())
            } else {
                name.clone()
            };
            let program = start_program(&item);
            apps.push((LauncherApp { path: format!("{APPS_FOLDER}{parsing}"), name, file_name }, program));
        }
    }
    apps.sort_by_key(|(app, _)| app.name.to_lowercase());
    Ok(apps)
}

/// Start lists documents, web links and uninstallers beside the apps; the launcher keeps only apps.
fn is_app(name: &str, parsing: &str) -> bool {
    let lower = parsing.to_lowercase();
    let document = [".url", ".chm", ".txt", ".pdf", ".htm", ".html", ".ini", ".rtf", ".md", ".log", ".hlp"]
        .iter()
        .any(|extension| lower.ends_with(extension));
    let name = name.to_lowercase();
    !document && !lower.starts_with("http") && !name.starts_with("uninstall") && !name.contains("卸载")
}

/// The pixels of `bitmap`, top to bottom, BGRA, with its size.
pub fn bitmap_pixels(dc: HDC, bitmap: HBITMAP) -> Option<(i32, i32, Vec<u8>)> {
    let mut description = BITMAP::default();
    // SAFETY: GetObjectW writes a BITMAP into `description`; GetDIBits writes `height` rows into the buffer it sized.
    unsafe {
        if GetObjectW(bitmap.into(), size_of::<BITMAP>() as i32, Some((&mut description as *mut BITMAP).cast())) == 0 {
            return None;
        }
        let (width, height) = (description.bmWidth, description.bmHeight.abs());
        if width <= 0 || height <= 0 {
            return None;
        }
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bgra = vec![0u8; width as usize * height as usize * 4];
        let rows = GetDIBits(dc, bitmap, 0, height as u32, Some(bgra.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS);
        (rows == height).then_some((width, height, bgra))
    }
}

/// The icon of whatever `path` opens, 160 px square, as PNG.
pub fn icon_png(path: &str) -> Option<Vec<u8>> {
    // SAFETY: COM and GDI calls; the bitmap and the DC made here are released on every path.
    let (width, height, mut bgra) = unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&wide(path), None).ok()?;
        let factory: IShellItemImageFactory = item.cast().ok()?;
        let bitmap = factory.GetImage(SIZE { cx: ICON, cy: ICON }, SIIGBF_ICONONLY).ok()?;
        let dc = CreateCompatibleDC(None);
        let pixels = bitmap_pixels(dc, bitmap);
        let _ = DeleteDC(dc);
        let _ = DeleteObject(bitmap.into());
        pixels?
    };
    lighten_dark_logo(&mut bgra);
    png(width as u32, height as u32, &bgra)
}

/// A device shows icons on black and keeps each one, whatever the PC's theme is or becomes. But the shell draws a
/// Store app's logo in one colour for the theme of the moment, dark on a PC set to light. So a picture without
/// colour, and with nothing lighter than mid-grey, becomes its negative, which is how the dark theme has it.
fn lighten_dark_logo(bgra: &mut [u8]) {
    let mut drawn = bgra.chunks(4).filter(|pixel| pixel[3] != 0).peekable();
    let is_dark_logo = drawn.peek().is_some()
        && drawn.all(|pixel| {
            let &[blue, green, red, alpha] = pixel else { return false };
            let (lightest, darkest) = (blue.max(green).max(red), blue.min(green).min(red));
            // Premultiplied: a colour is at most its alpha.
            u16::from(lightest) * 2 < u16::from(alpha) && u16::from(lightest - darkest) * 16 <= u16::from(alpha)
        });
    if is_dark_logo {
        for pixel in bgra.chunks_mut(4) {
            let alpha = pixel[3];
            pixel[..3].iter_mut().for_each(|color| *color = alpha.saturating_sub(*color));
        }
    }
}

/// Premultiplied BGRA, as the shell draws, to a PNG. A picture with no alpha at all is opaque.
fn png(width: u32, height: u32, bgra: &[u8]) -> Option<Vec<u8>> {
    let has_alpha = bgra.chunks(4).any(|pixel| pixel[3] != 0);
    let rgba: Vec<u8> = bgra
        .chunks(4)
        .flat_map(|pixel| {
            let alpha = if has_alpha { pixel[3] } else { 255 };
            let straight = |channel: u8| {
                if !has_alpha || alpha == 255 || alpha == 0 {
                    channel
                } else {
                    ((u32::from(channel) * 255 + u32::from(alpha) / 2) / u32::from(alpha)).min(255) as u8
                }
            };
            [straight(pixel[2]), straight(pixel[1]), straight(pixel[0]), alpha]
        })
        .collect();
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().ok()?;
        writer.write_image_data(&rgba).ok()?;
    }
    Some(out)
}

/// A preview of window `id`, at most 600 px on its longer side, as JPEG; `None` for a minimized or unresponsive one,
/// which has nothing to draw.
pub fn thumbnail_jpeg(id: u32) -> Option<Vec<u8>> {
    let window = HWND(id as usize as *mut _);
    // SAFETY: GDI objects made here are released on every path; PrintWindow draws into our own bitmap.
    unsafe {
        if IsIconic(window).as_bool() || IsHungAppWindow(window).as_bool() || !IsWindowVisible(window).as_bool() {
            return None;
        }
        let mut rect = RECT::default();
        GetWindowRect(window, &mut rect).ok()?;
        let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
        if width <= 0 || height <= 0 {
            return None;
        }
        let shrink = (f64::from(THUMBNAIL) / f64::from(width.max(height))).min(1.0);
        let (small_width, small_height) =
            (((f64::from(width) * shrink) as i32).max(1), ((f64::from(height) * shrink) as i32).max(1));
        let screen = GetDC(None);
        let full = CreateCompatibleDC(Some(screen));
        let full_bitmap = CreateCompatibleBitmap(screen, width, height);
        let full_previous = SelectObject(full, full_bitmap.into());
        // PW_RENDERFULLCONTENT: what the compositor shows, which a window drawn by its GPU needs.
        let printed = PrintWindow(window, full, PRINT_WINDOW_FLAGS(2)).as_bool();
        let small = CreateCompatibleDC(Some(screen));
        let small_bitmap = CreateCompatibleBitmap(screen, small_width, small_height);
        let small_previous = SelectObject(small, small_bitmap.into());
        SetStretchBltMode(small, HALFTONE);
        let _ = StretchBlt(small, 0, 0, small_width, small_height, Some(full), 0, 0, width, height, SRCCOPY);
        SelectObject(small, small_previous);
        let pixels = bitmap_pixels(small, small_bitmap);
        SelectObject(full, full_previous);
        let _ = DeleteObject(full_bitmap.into());
        let _ = DeleteObject(small_bitmap.into());
        let _ = DeleteDC(full);
        let _ = DeleteDC(small);
        ReleaseDC(None, screen);
        let (width, height, bgra) = pixels.filter(|_| printed)?;
        // A window that drew nothing comes out black: no preview is better than that.
        if bgra.chunks(4).all(|pixel| pixel[..3] == [0, 0, 0]) {
            return None;
        }
        let mut jpeg = Vec::new();
        Encoder::new(&mut jpeg, 60).encode(&bgra, width as u16, height as u16, ColorType::Bgra).ok()?;
        Some(jpeg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_keeps_apps_and_leaves_out_documents_and_uninstallers() {
        assert!(is_app("Notepad", "Microsoft.WindowsNotepad_8wekyb3d8bbwe!App"));
        assert!(is_app("Visual Studio Code", "{6D809377-6AF0-444B-8957-A3773F02200E}\\Microsoft VS Code\\Code.exe"));
        assert!(!is_app("Uninstall Foo", "{7C5A40EF-A0FB-4BFC-874A-C0F2E0B9FA8E}\\Foo\\uninstall.exe"));
        assert!(!is_app("Foo Help", "{7C5A40EF-A0FB-4BFC-874A-C0F2E0B9FA8E}\\Foo\\help.chm"));
        assert!(!is_app("Website", "https://example.com/"));
    }

    #[test]
    fn the_taskbar_has_its_pins_then_what_else_is_open() {
        let app = |name: &str, id: Option<&str>, program: Option<&str>| TaskbarApp {
            path: name.into(),
            name: name.into(),
            identity: AppIdentity { id: id.map(Into::into), program: program.map(Into::into) },
        };
        let pins = vec![
            app("Edge", Some("MSEdge"), Some("C:\\Edge\\msedge.exe")),
            app("Explorer", Some("Microsoft.Windows.Explorer"), None),
            app("Paint", None, Some("C:\\paint.exe")),
        ];
        let open = vec![
            app("Terminal", Some("Terminal!App"), Some("C:\\wt.exe")),
            app("Clash Verge", None, Some("C:\\clash-verge.exe")),
            app("explorer", Some("microsoft.windows.explorer"), Some("C:\\Windows\\explorer.exe")),
            app("Clash Verge", None, Some("C:\\Clash-Verge.exe")),
            app("msedge", Some("MSEdge.Profile1"), Some("c:\\edge\\msedge.exe")),
        ];
        let bar: Vec<_> = taskbar(pins, open).into_iter().map(|app| (app.name, app.is_running)).collect();
        let expected = [("Edge", true), ("Explorer", true), ("Paint", false), ("Clash Verge", true), ("Terminal", true)];
        assert_eq!(bar, expected.map(|(name, is_running)| (name.to_string(), is_running)));
    }

    #[test]
    fn an_apps_windows_are_told_by_its_id_or_its_program() {
        let window = |id: Option<&str>, program: &str| AppIdentity {
            id: id.map(Into::into),
            program: Some(program.into()),
        };
        let settings = AppIdentity::of_app("shell:AppsFolder\\Settings!App", None);
        assert!(settings.is_same_app(&window(Some("settings!app"), "C:\\SystemSettings.exe")));
        assert!(!settings.is_same_app(&window(None, "C:\\SearchHost.exe")));
        let cursor = AppIdentity::of_app("shell:AppsFolder\\Anysphere.Cursor", Some("C:\\Cursor\\Cursor.exe".into()));
        assert!(cursor.is_same_app(&window(None, "c:\\cursor\\cursor.exe")), "its windows don't say its ID");
        let program = AppIdentity::of_app("C:\\paint.exe", None);
        assert!(program.is_same_app(&window(Some("Paint"), "C:\\Paint.exe")));
        assert!(!program.is_same_app(&settings), "neither says anything the other does");
    }

    #[test]
    fn premultiplied_pixels_come_out_straight() {
        let png = png(1, 1, &[64, 32, 16, 128]).unwrap();
        let decoder = png::Decoder::new(std::io::Cursor::new(png));
        let mut reader = decoder.read_info().unwrap();
        let mut pixel = vec![0; reader.output_buffer_size()];
        reader.next_frame(&mut pixel).unwrap();
        assert_eq!(pixel, [32, 64, 128, 128]);
    }

    #[test]
    fn a_logo_drawn_dark_for_the_light_theme_comes_out_light() {
        // Premultiplied BGRA: nothing, black at full and at half strength, then dark grey.
        let mut logo = [0, 0, 0, 0, 0, 0, 0, 255, 0, 0, 0, 128, 40, 40, 40, 255];
        lighten_dark_logo(&mut logo);
        assert_eq!(logo, [0, 0, 0, 0, 255, 255, 255, 255, 128, 128, 128, 128, 215, 215, 215, 255]);

        let kept = |pixels: &[u8]| {
            let mut drawn = pixels.to_vec();
            lighten_dark_logo(&mut drawn);
            assert_eq!(drawn, pixels);
        };
        kept(&[0, 0, 0, 255, 255, 255, 255, 255]); // A white mark on a black tile shows as it is.
        kept(&[96, 16, 0, 255, 0, 0, 0, 80]); // A dark blue one has a colour, whatever its shadow.
        kept(&[200, 200, 200, 255]); // A light one is the dark theme's already.
        kept(&[0, 0, 0, 0, 0, 0, 0, 0]); // A picture with no alpha at all is opaque, not a logo.
    }

    /// Needs the PC's desktop, so it runs only when asked: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn the_launcher_lists_this_pc() {
        // SAFETY: COM for this test's thread.
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
        let (apps, programs): (Vec<_>, Vec<_>) = apps().expect("Start's apps").into_iter().unzip();
        println!("{} of {} apps say their program", programs.iter().flatten().count(), programs.len());
        let contents = contents(1.0, apps);
        println!("{} windows, {} on the taskbar, {} apps", contents.windows.len(), contents.dock.len(), contents.apps.len());
        for window in &contents.windows {
            println!("window {} {:?} {:?} {:?}", window.id, window.title, window.app_name, window.app_path);
        }
        for app in &contents.dock {
            println!("taskbar {:?} running {} {:?}", app.name, app.is_running, app.path);
        }
        for app in contents.apps.iter().take(15) {
            println!("app {:?} {:?} {:?}", app.name, app.file_name, app.path);
        }
        assert!(!contents.apps.is_empty(), "Start has apps");
        let icon = icon_png(&contents.apps[0].path).expect("an icon");
        assert_eq!(&icon[1..4], b"PNG");
    }
}
