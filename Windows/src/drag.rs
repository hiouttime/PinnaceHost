//! Files dragged between the operating device's screen and the PC's as if both were one computer's (section 8). A drag
//! that comes over the picture goes on as one of Windows' own, so programs show where they take the files and take them
//! as from any other, and the device hears which files its pointer drags here, to go on with them past the picture.
//!
//! Programs take a drag from, and show one to, only a process of the person signed in. So for each drag the host starts
//! this program again as them (`serve`) and talks to that run through pipes, a line of JSON each way: a word, and the
//! files it is about. The host itself moves the pointer and its button, which that run may not over every window.
//!
//! The files a program copied are out of `SYSTEM`'s reach in the same way, so such a run reads them too.

use std::cell::Cell;
use std::io::{BufRead, BufReader, PipeReader, PipeWriter, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use anyhow::Context;
use pinnace_host_common::{Files, new_folder};
use pinnace_protocol::codec::DragItem;
use pinnace_protocol::files::local_name;
use windows::Win32::Foundation::{
    COLORREF, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, HANDLE, HWND, LPARAM, LRESULT, POINT,
    POINTL, S_OK, WPARAM,
};
use windows::Win32::System::Com::{
    COWAIT_DISPATCH_CALLS, COWAIT_DISPATCH_WINDOW_MESSAGES, CoWaitForMultipleHandles, DVASPECT_CONTENT, FORMATETC,
    IDataObject, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::{
    CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE, DoDragDrop, IDropSource,
    IDropSource_Impl, IDropTarget, IDropTarget_Impl, OleInitialize, RegisterDragDrop, RevokeDragDrop,
};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent};
use windows::Win32::UI::Shell::{
    CFSTR_PREFERREDDROPEFFECT, FO_MOVE, FOF_NO_UI, FOLDERID_Downloads, SHCreateDataObject,
    SHFILEOPSTRUCTW, SHFileOperationW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GUITHREADINFO, GetClassNameW, GetCursorPos,
    GetGUIThreadInfo, GetMessageW, GetSystemMetrics, HWND_TOPMOST, LWA_ALPHA, MSG, PostQuitMessage, RegisterClassW,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_HIDE, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_SHOWWINDOW, SetLayeredWindowAttributes, SetTimer, SetWindowPos, ShowWindow, WM_LBUTTONDOWN,
    WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WindowFromPoint,
};
use windows::core::{BOOL, HRESULT, HSTRING, PCWSTR, Ref, implement, w};

use crate::{clipboard, files, input, system};

/// The argument that makes a run of this program the one that drags, or reads what was copied (`serve`).
pub const DRAG: &str = "--drag";

/// A word, and the files it is about.
type Line = (String, Vec<String>);

// What the host says: first one of these, then whether the device dropped the drag or left.
/// Tells which files are dragged under the pointer.
const LOOK: &str = "look";
/// Tells which files were copied.
const COPIED: &str = "copied";
/// Drags these files of the PC's.
const CARRY: &str = "carry";
/// Drags files of these names, which the device has.
const BRING: &str = "bring";
const DROP: &str = "drop";
const LEAVE: &str = "leave";
/// Every file `FETCH` asked for came.
const FETCHED: &str = "fetched";
const FAILED: &str = "failed";

// What it hears.
/// The pane is there. For `BRING`, with where each file is to be.
const READY: &str = "ready";
/// The press came, and the drag runs.
const BEGAN: &str = "began";
/// The files are to come now.
const FETCH: &str = "fetch";
const FOUND: &str = "found";
/// The drag is over; what became of it, for the log.
const ENDED: &str = "ended";

/// How long a drag may take to begin, which is most of all that run's start.
const BEGINS_IN: Duration = Duration::from_secs(3);

// MARK: - The host

/// The files the device carries over the stage, dragged by a run of this program.
pub struct Carried(Arc<Mutex<PipeWriter>>);

impl Carried {
    /// Begins to drag `items` under the pointer: the device's own, still to come by its session's `files`, or the PC's,
    /// coming back. `press` holds the left button down. None when no drag began.
    pub fn begin(items: Vec<DragItem>, files: &Arc<Files>, press: impl FnOnce()) -> Option<Self> {
        let own: Option<Vec<PathBuf>> = items.iter().map(|item| files.offered(item.transfer)).collect();
        let (word, about) = match own {
            Some(paths) => (CARRY, named(&paths)),
            None => (BRING, items.iter().map(|item| local_name(&item.name)).collect()),
        };
        let (to, from) = start(word, about).inspect_err(|error| log::warn!("No drag for the device's: {error}")).ok()?;
        let to = Arc::new(Mutex::new(to));
        let (steps, heard) = mpsc::channel();
        let (answers, files) = (Arc::clone(&to), Arc::clone(files));
        thread::spawn(move || {
            let mut places = Vec::new();
            for (word, about) in lines(from) {
                match word.as_str() {
                    FETCH => {
                        let transfers = items.iter().map(|item| item.transfer);
                        let word = if fetch(&files, transfers.zip(&places)) { FETCHED } else { FAILED };
                        say(&mut *answers.lock().unwrap_or_else(PoisonError::into_inner), word, vec![]);
                    }
                    ENDED => log::info!("A drag of {} files ended: {}", items.len(), about.join(" ")),
                    _ => {
                        if word == READY {
                            places = about.into_iter().map(PathBuf::from).collect();
                        }
                        let _ = steps.send(word);
                    }
                }
            }
        });
        let hears = |word| heard.recv_timeout(BEGINS_IN).is_ok_and(|heard| heard == word);
        if hears(READY) {
            press();
            if hears(BEGAN) {
                return Some(Carried(to));
            }
        }
        log::warn!("A drag of the device's didn't begin");
        None
    }

    /// The device let go of the files: what is under the pointer as its button goes up takes them, once they are here.
    pub fn drop(self) {
        say(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner), DROP, vec![]);
    }

    /// The files are dropped nowhere once the pointer's button goes up.
    pub fn leave(self) {
        say(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner), LEAVE, vec![]);
    }
}

/// Gets each file to its place. Asked for all at once, so the device lists them all. Whether every one came.
fn fetch<'a>(files: &Files, wanted: impl Iterator<Item = (u32, &'a PathBuf)>) -> bool {
    let (came, all) = mpsc::channel();
    for (transfer, place) in wanted {
        let came = came.clone();
        files.fetch(transfer, Some(place.clone()), move |name| {
            let _ = came.send(name.is_some());
        });
    }
    drop(came);
    all.iter().fold(true, |every, came| every && came)
}

/// Whether a program in front drags something: OLE holds the mouse with a window of its own for as long.
pub fn under_way() -> bool {
    let mut info = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
    let mut class = [0u16; 32];
    // SAFETY: plain queries, which fill what they are given within its size.
    let length = unsafe {
        if GetGUIThreadInfo(0, &mut info).is_err() || info.hwndCapture.is_invalid() {
            return false;
        }
        GetClassNameW(info.hwndCapture, &mut class)
    };
    String::from_utf16_lossy(&class[..length as usize]) == "CLIPBRDWNDCLASS"
}

/// Tells the device, by its session's `files`, which files a program here drags under its pointer, if any.
pub fn look(files: &Files) -> anyhow::Result<()> {
    let (_to, from) = start(LOOK, vec![])?;
    for (word, about) in lines(from) {
        match word.as_str() {
            // A drag looks at what is under it as it moves.
            READY => input::nudge(),
            FOUND if !about.is_empty() => {
                log::info!("The device's pointer drags {} files", about.len());
                files.drag(about.into_iter().map(PathBuf::from).collect());
            }
            FOUND => log::info!("The device's pointer drags something else than files"),
            ENDED => log::warn!("What the device's pointer drags can't be told: {}", about.join(" ")),
            _ => {}
        }
    }
    Ok(())
}

/// The files copied on the PC, if that is what its clipboard holds.
pub fn copied() -> anyhow::Result<Vec<PathBuf>> {
    let (_to, from) = start(COPIED, vec![])?;
    let (word, about) = lines(from).next().context("no answer came")?;
    anyhow::ensure!(word == FOUND, "{}", about.join(" "));
    Ok(about.into_iter().map(PathBuf::from).collect())
}

fn start(word: &str, about: Vec<String>) -> anyhow::Result<(PipeWriter, BufReader<PipeReader>)> {
    let (mut to, from) = system::start_own(DRAG)?;
    say(&mut to, word, about);
    Ok((to, from))
}

/// `paths` as a line has them.
fn named(paths: &[PathBuf]) -> Vec<String> {
    paths.iter().map(|path| path.to_string_lossy().into_owned()).collect()
}

/// The other end may be gone, which reading from it tells.
fn say(to: &mut impl Write, word: &str, about: Vec<String>) {
    let _ = serde_json::to_writer(&mut *to, &(word, about));
    let _ = writeln!(to);
    let _ = to.flush();
}

/// What the other end says, until it is gone.
fn lines(from: impl BufRead) -> impl Iterator<Item = Line> {
    from.lines().map_while(|line| serde_json::from_str(&line.ok()?).ok())
}

// MARK: - The run that drags

/// Does what the host asks as the person signed in: one drag, or one look at theirs or at what they copied. Ends with it, or with the host,
/// whose log has why it failed.
pub fn serve() -> anyhow::Result<()> {
    crate::see_physical_pixels();
    run().inspect_err(|error| tell(ENDED, vec![error.to_string()]))
}

fn run() -> anyhow::Result<()> {
    // SAFETY: once, on the thread all of this runs on, for the life of the process.
    unsafe { OleInitialize(None)? };
    let host = Rc::new(Host::listen()?);
    let Some((word, about)) = host.next() else { return Ok(()) };
    match word.as_str() {
        LOOK => show_target()?,
        COPIED => tell(FOUND, named(&clipboard::files())),
        CARRY => drag(host, about.into_iter().map(PathBuf::from).collect(), false)?,
        BRING => {
            let folder = new_folder(&std::env::temp_dir())?;
            drag(host, about.iter().map(|name| folder.join(name)).collect(), true)?;
            // Only once it is empty, its files moved on or never here.
            let _ = std::fs::remove_dir(folder);
        }
        other => anyhow::bail!("unknown task {other}"),
    }
    Ok(())
}

fn tell(word: &str, about: Vec<String>) {
    say(&mut std::io::stdout().lock(), word, about);
}

/// The host, heard on a thread of its own, so that what it says can be waited for while COM and the windows go on.
struct Host {
    lines: Receiver<Line>,
    /// Set with each line, and as the host goes.
    more: HANDLE,
}

impl Host {
    fn listen() -> windows::core::Result<Self> {
        let (heard, lines) = mpsc::channel();
        // SAFETY: an event of this process's own, open until it ends.
        let more = unsafe { CreateEventW(None, false, false, None)? };
        let event = more.0 as usize;
        thread::spawn(move || {
            let mut heard = Some(heard);
            let mut from = self::lines(std::io::stdin().lock());
            while heard.is_some() {
                match from.next() {
                    Some(line) => drop(heard.as_ref().map(|heard| heard.send(line))),
                    None => heard = None,
                }
                // SAFETY: as above.
                let _ = unsafe { SetEvent(HANDLE(event as *mut _)) };
            }
        });
        Ok(Host { lines, more })
    }

    /// The next thing the host says; none once it is gone.
    fn next(&self) -> Option<Line> {
        loop {
            match self.lines.try_recv() {
                Ok(line) => return Some(line),
                Err(TryRecvError::Disconnected) => return None,
                Err(TryRecvError::Empty) => {
                    let flags = COWAIT_DISPATCH_CALLS.0 | COWAIT_DISPATCH_WINDOW_MESSAGES.0;
                    // SAFETY: a live event. What is under the drag may call on it meanwhile.
                    unsafe { CoWaitForMultipleHandles(flags as u32, INFINITE, &[self.more]) }.ok()?;
                }
            }
        }
    }
}

/// Drags `paths` from the press the host gives the pane. They still have to `come` when they are the device's: they do
/// once it dropped them, before what is under the pointer gets them, so any program takes them that takes files. Those
/// nothing takes go to Downloads.
fn drag(host: Rc<Host>, paths: Vec<PathBuf>, come: bool) -> anyhow::Result<()> {
    let data = data_object(&paths, come)?;
    let source = Rc::new(Source { host, come, effect: Cell::default(), came: Cell::default(), taken: Cell::default() });
    let pane = Pane::new()?;
    pane.show()?;
    tell(READY, named(&paths));
    anyhow::ensure!(pane.is_pressed(), "the press didn't come");
    pane.hide();
    tell(BEGAN, vec![]);
    let allowed = if come { DROPEFFECT_COPY | DROPEFFECT_MOVE } else { DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK };
    let mut effect = DROPEFFECT_NONE;
    let dropping: IDropSource = DropSource(Rc::clone(&source)).into();
    // SAFETY: on this thread, which initialized OLE; both objects outlive the call.
    let _ = unsafe { DoDragDrop(&data, &dropping, allowed, &mut effect) };
    if come && source.came.get() && !source.taken.get() {
        let downloads = system::known_folder(&FOLDERID_Downloads, None).unwrap_or_default();
        for path in &paths {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            files::keep(&downloads, path, &name, move_by_shell);
        }
    }
    let how = match (source.taken.get(), source.came.get()) {
        (true, _) => format!("taken, as {}", effect.0),
        (false, true) => "nothing took them".into(),
        (false, false) => "dropped nowhere".into(),
    };
    tell(ENDED, vec![how]);
    if source.taken.get() {
        // What took them may still ask the drag about them, as the Explorer does while it moves them.
        pane.wait(Duration::from_secs(30), |_| false);
    }
    Ok(())
}

/// `paths` as what is dragged, as the Explorer puts files there.
fn data_object(paths: &[PathBuf], come: bool) -> windows::core::Result<IDataObject> {
    // SAFETY: each memory is the object's once it took it.
    unsafe {
        let data: IDataObject = SHCreateDataObject(None, None, None::<&IDataObject>)?;
        let set = |format: u16, bytes: &[u8]| {
            let medium = STGMEDIUM {
                tymed: TYMED_HGLOBAL.0 as u32,
                u: STGMEDIUM_0 { hGlobal: clipboard::global(bytes)? },
                pUnkForRelease: std::mem::ManuallyDrop::new(None),
            };
            data.SetData(&memory(format), &medium, true)
        };
        set(CF_HDROP.0, &clipboard::file_list(paths))?;
        if come {
            // The copies here are of no use to anyone, on whichever drive the files are dropped.
            set(RegisterClipboardFormatW(CFSTR_PREFERREDDROPEFFECT) as u16, &DROPEFFECT_MOVE.0.to_le_bytes())?;
        }
        Ok(data)
    }
}

fn memory(format: u16) -> FORMATETC {
    FORMATETC {
        cfFormat: format,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

/// Moves a file or folder, to another drive too.
fn move_by_shell(from: &Path, to: &Path) -> bool {
    let list = |path: &Path| HSTRING::from(format!("{}\0", path.display()));
    let (from, to) = (list(from), list(to));
    let mut operation = SHFILEOPSTRUCTW {
        wFunc: FO_MOVE,
        pFrom: PCWSTR(from.as_ptr()),
        pTo: PCWSTR(to.as_ptr()),
        fFlags: FOF_NO_UI.0 as u16,
        ..Default::default()
    };
    // SAFETY: both lists end with two NULs, the second the string's own, and outlive the call.
    unsafe { SHFileOperationW(&mut operation) == 0 && !operation.fAnyOperationsAborted.as_bool() }
}

/// How a drag goes, as what it is dragged from hears it.
struct Source {
    host: Rc<Host>,
    come: bool,
    /// What the program under the pointer would do with the files.
    effect: Cell<DROPEFFECT>,
    came: Cell<bool>,
    taken: Cell<bool>,
}

#[implement(IDropSource)]
struct DropSource(Rc<Source>);

impl IDropSource_Impl for DropSource_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        if escape.as_bool() {
            return DRAGDROP_S_CANCEL;
        }
        if keys.contains(MK_LBUTTON) {
            return S_OK;
        }
        // The host says why the button went up, before or after.
        let source = &self.0;
        let hears = |word| source.host.next().is_some_and(|(heard, _)| heard == word);
        if !hears(DROP) {
            return DRAGDROP_S_CANCEL;
        }
        if source.come {
            tell(FETCH, vec![]);
            source.came.set(hears(FETCHED));
        }
        source.taken.set(source.came.get() == source.come && source.effect.get() != DROPEFFECT_NONE);
        if source.taken.get() { DRAGDROP_S_DROP } else { DRAGDROP_S_CANCEL }
    }

    fn GiveFeedback(&self, effect: DROPEFFECT) -> HRESULT {
        self.0.effect.set(effect);
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// Puts the pane under a drag, and tells which files that is of. It takes nothing, and is gone at once.
fn show_target() -> anyhow::Result<()> {
    let pane = Pane::new()?;
    let target: IDropTarget = DropTarget(pane.0).into();
    // SAFETY: the window is this thread's, and the target is taken off again before it goes. Before the window shows, as
    // a drag over it asks only once whether it has one.
    unsafe { RegisterDragDrop(pane.0, &target)? };
    pane.show()?;
    tell(READY, vec![]);
    // Until the drag has left it again.
    pane.wait(Duration::from_secs(1), |_| false);
    // SAFETY: as above.
    unsafe { RevokeDragDrop(pane.0)? };
    Ok(())
}

#[implement(IDropTarget)]
struct DropTarget(HWND);

impl IDropTarget_Impl for DropTarget_Impl {
    fn DragEnter(
        &self,
        data: Ref<IDataObject>,
        _: MODIFIERKEYS_FLAGS,
        _: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        tell(FOUND, named(&data.as_ref().map(clipboard::files_in).unwrap_or_default()));
        // SAFETY: OLE gives a place for the effect, and the window is this thread's.
        unsafe {
            *effect = DROPEFFECT_NONE;
            let _ = ShowWindow(self.0, SW_HIDE);
        }
        Ok(())
    }

    fn DragOver(&self, _: MODIFIERKEYS_FLAGS, _: &POINTL, effect: *mut DROPEFFECT) -> windows::core::Result<()> {
        // SAFETY: as in `DragEnter`.
        unsafe { *effect = DROPEFFECT_NONE };
        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        // SAFETY: ends this thread's wait.
        unsafe { PostQuitMessage(0) };
        Ok(())
    }

    fn Drop(
        &self,
        _: Ref<IDataObject>,
        _: MODIFIERKEYS_FLAGS,
        _: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        // SAFETY: as in `DragEnter`.
        unsafe { *effect = DROPEFFECT_NONE };
        self.DragLeave()
    }
}

/// A window over every display that can't be seen: what is pressed there is the files, and what is dragged there shows
/// itself, however fast the pointer goes. Above every program, or it might be another's.
struct Pane(HWND);

impl Pane {
    fn new() -> anyhow::Result<Self> {
        // SAFETY: a window of a class registered here, whose messages this thread reads.
        unsafe {
            let instance = GetModuleHandleW(None)?;
            let class = w!("PinnaceDrag");
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(procedure),
                hInstance: instance.into(),
                lpszClassName: class,
                ..Default::default()
            });
            let style = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED;
            let every = [SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN];
            let [left, top, width, height] = every.map(|metric| GetSystemMetrics(metric));
            let instance = Some(instance.into());
            let window =
                CreateWindowExW(style, class, class, WS_POPUP, left, top, width, height, None, None, instance, None)?;
            let pane = Pane(window);
            // A window with nothing to see at all would let the pointer through.
            SetLayeredWindowAttributes(window, COLORREF(0), 1, LWA_ALPHA)?;
            Ok(pane)
        }
    }

    fn show(&self) -> anyhow::Result<()> {
        // SAFETY: a live window of this thread's, and plain queries.
        unsafe {
            for _ in 0..50 {
                let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW;
                SetWindowPos(self.0, Some(HWND_TOPMOST), 0, 0, 0, 0, flags)?;
                let mut at = POINT::default();
                GetCursorPos(&mut at)?;
                if WindowFromPoint(at) == self.0 {
                    return Ok(());
                }
                thread::sleep(Duration::from_millis(10));
            }
        }
        anyhow::bail!("another window is under the pointer")
    }

    fn hide(&self) {
        // SAFETY: a live window of this thread's.
        let _ = unsafe { ShowWindow(self.0, SW_HIDE) };
    }

    /// Waits for the host to press the button over it.
    fn is_pressed(&self) -> bool {
        self.wait(BEGINS_IN, |message| message == WM_LBUTTONDOWN)
    }

    /// Lets the windows and COM go on until a message is the one `wanted`, for `time` at most. Whether one was.
    fn wait(&self, time: Duration, wanted: impl Fn(u32) -> bool) -> bool {
        // SAFETY: a timer and the messages of this thread's own.
        unsafe {
            SetTimer(Some(self.0), 1, time.as_millis() as u32, None);
            let mut message = MSG::default();
            while GetMessageW(&mut message, None, 0, 0).as_bool() {
                if wanted(message.message) {
                    return true;
                }
                if message.message == WM_TIMER && message.hwnd == self.0 {
                    return false;
                }
                DispatchMessageW(&message);
            }
            false
        }
    }
}

impl Drop for Pane {
    fn drop(&mut self) {
        // SAFETY: made by this thread, and destroyed once.
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: the system's own handling.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}
