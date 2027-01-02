//! The files crossing a session's connection (section 8): those its device sends, to the host's Downloads folder, to where
//! it let go of them, or to be pasted, and those its person drags or copies here, for it to ask for.

use std::collections::HashMap;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

use pinnace_protocol::codec::{ControlResponse, DragItem, FileMessage, HOST_TRANSFERS};
use pinnace_protocol::files::{Transfer, Transfers};

use crate::Reply;
use crate::agents::AgentReplySink;

/// Where a host keeps the files its device sends. Called from threads of the files' own.
pub trait Downloads: Send + Sync + 'static {
    /// Called on a thread before it reads or writes files for the device: a host that runs as another user than the
    /// person becomes them there. Nothing is read or written if that fails.
    fn enter(&self) -> io::Result<()> {
        Ok(())
    }
    /// Whether the host may keep files there, asked before one comes: the first look may wait for the person at the host
    /// to allow it.
    fn is_open(&self) -> bool {
        true
    }
    /// The person's folder for what nobody misses, where files to be pasted go.
    fn temp(&self) -> PathBuf {
        std::env::temp_dir()
    }
    /// Where a file is while it comes, a folder `keep` can move it from.
    fn arrivals(&self) -> PathBuf {
        self.temp()
    }
    /// Moves the file or folder at `path` there as `name`, or with a number added, and answers the name it got.
    fn keep(&self, path: &Path, name: String) -> Option<String>;
}

/// The files crossing a session's connection, either way.
pub struct Files {
    /// The connection's number.
    id: u64,
    reply: Reply,
    downloads: Arc<dyn Downloads>,
    transfers: Mutex<Transfers>,
    /// All that was dragged or copied here so far, which the device may ask for: numbered from `HOST_TRANSFERS` on.
    offered: Arc<Mutex<Vec<PathBuf>>>,
    /// Where those are that the device sent to be pasted.
    pasted: Arc<Mutex<HashMap<u32, PathBuf>>>,
    /// What the device asked for, sent in turn.
    asked: Sender<(Transfer, PathBuf)>,
}

impl Files {
    pub fn new(id: u64, reply: Reply, downloads: Arc<dyn Downloads>) -> Self {
        let (asked, queue) = mpsc::channel::<(Transfer, PathBuf)>();
        let place = Arc::clone(&downloads);
        thread::spawn(move || {
            for (transfer, path) in queue {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let sent = refusing(transfer, place.enter()).and_then(|(transfer, ())| transfer.send(&path, &name, false));
                if let Err(error) = sent {
                    log::warn!("A file wasn't sent: {error}");
                }
            }
        });
        Files { id, reply, downloads, transfers: Mutex::default(), offered: Arc::default(), pasted: Arc::default(), asked }
    }

    /// Takes a step the device sent.
    pub fn receive(&self, message: FileMessage) {
        match message {
            FileMessage::Ask { transfer } => {
                return match self.offered(transfer) {
                    Some(path) => drop(self.asked.send((self.open(transfer), path))),
                    None => self.reply.file(FileMessage::Cancel { transfer }),
                };
            }
            // One that wasn't asked for.
            FileMessage::Offer { transfer, to_downloads, .. } if !self.transfers().is_open(transfer) => {
                self.take(transfer, if to_downloads { Place::Downloads } else { Place::Paste }, |_| {});
            }
            _ => {}
        }
        self.transfers().receive(message);
    }

    /// Tells the device that its pointer drags the files and folders at `paths` here. It is sent each it asks for.
    pub fn drag(&self, paths: Vec<PathBuf>) {
        self.offer(paths, |items| ControlResponse::Dragging { items });
    }

    /// Tells the device that the files and folders at `paths` were copied here, with `text` for a pasteboard that takes no
    /// files. It is sent each it asks for.
    pub fn copy(&self, text: String, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return self.reply.control(ControlResponse::Pasteboard { text, items: vec![] });
        }
        self.offer(paths, |items| ControlResponse::Pasteboard { text, items });
    }

    /// Adds `paths` to those the device may ask for, and tells it of them with `response`.
    fn offer(&self, paths: Vec<PathBuf>, response: impl FnOnce(Vec<DragItem>) -> ControlResponse + Send + 'static) {
        let (reply, downloads, offered) = (self.reply.clone(), Arc::clone(&self.downloads), Arc::clone(&self.offered));
        thread::spawn(move || {
            // Whether each is a folder is for the person's eyes.
            if let Err(error) = downloads.enter() {
                return log::warn!("The device isn't told of {} files: {error}", paths.len());
            }
            let mut offered = offered.lock().unwrap_or_else(PoisonError::into_inner);
            let items = (HOST_TRANSFERS + offered.len() as u32..).zip(&paths).map(|(transfer, path)| DragItem {
                transfer,
                name: path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
                is_folder: path.is_dir(),
            });
            reply.control(response(items.collect()));
            offered.extend(paths);
        });
    }

    /// Where the file is that the device was told of as `transfer`; none for one of the device's own.
    pub fn offered(&self, transfer: u32) -> Option<PathBuf> {
        let offered = self.offered.lock().unwrap_or_else(PoisonError::into_inner);
        offered.get(transfer.checked_sub(HOST_TRANSFERS)? as usize).cloned()
    }

    /// Where the files are that the device sent to be pasted as `transfers`; none unless all of them came.
    pub fn pasted(&self, transfers: &[u32]) -> Option<Vec<PathBuf>> {
        let pasted = self.pasted.lock().unwrap_or_else(PoisonError::into_inner);
        transfers.iter().map(|transfer| pasted.get(transfer).cloned()).collect()
    }

    /// Takes a file the device let go of here, by its number in the drag, to `path`, where nothing is yet, or without one
    /// to Downloads. `taken` hears the name it has there, none if not all of it came.
    pub fn fetch(&self, transfer: u32, path: Option<PathBuf>, taken: impl FnOnce(Option<String>) + Send + 'static) {
        self.take(transfer, path.map_or(Place::Downloads, Place::At), taken);
        self.reply.file(FileMessage::Ask { transfer });
    }

    /// Gives up every file still going, as the connection ended.
    pub fn stop(&self) {
        self.transfers().clear();
    }

    fn transfers(&self) -> MutexGuard<'_, Transfers> {
        self.transfers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes a file to `place`, on a thread of its own. `taken` hears the name it has there.
    fn take(&self, id: u32, place: Place, taken: impl FnOnce(Option<String>) + Send + 'static) {
        let (transfer, downloads, pasted) = (self.open(id), Arc::clone(&self.downloads), Arc::clone(&self.pasted));
        let arrival = format!("Pinnace-{}-{}-{id}", std::process::id(), self.id);
        thread::spawn(move || {
            let arrival = downloads.enter().and_then(|()| match &place {
                Place::At(path) => Ok(path.clone()),
                Place::Paste => Ok(new_folder(&downloads.temp())?.join(arrival)),
                Place::Downloads if downloads.is_open() => Ok(downloads.arrivals().join(arrival)),
                Place::Downloads => Err(ErrorKind::PermissionDenied.into()),
            });
            let name = refusing(transfer, arrival).and_then(|(transfer, arrival)| {
                transfer.receive(&arrival, |name| match place {
                    Place::At(path) => Some(path.file_name().map_or(name, |name| name.to_string_lossy().into_owned())),
                    Place::Paste => {
                        let path = arrival.with_file_name(&name);
                        fs::rename(&arrival, &path).ok()?;
                        pasted.lock().unwrap_or_else(PoisonError::into_inner).insert(id, path);
                        Some(name)
                    }
                    Place::Downloads => downloads.keep(&arrival, name),
                })
            });
            match &name {
                Ok(_) => log::info!("Kept a file the device sent"),
                Err(error) => log::warn!("A file the device sent wasn't kept: {error}"),
            }
            taken(name.ok());
        });
    }

    fn open(&self, transfer: u32) -> Transfer {
        let reply = self.reply.clone();
        Transfer {
            id: transfer,
            steps: self.transfers().open(transfer),
            tell: Box::new(move |message| reply.file(message)),
            progress: Box::new(|_| {}),
        }
    }
}

/// Where a file the device sends goes.
enum Place {
    Downloads,
    /// Where it was let go of, where nothing is yet.
    At(PathBuf),
    /// A folder of its own, out of sight, until it is pasted.
    Paste,
}

/// `transfer` with what it goes on with, if it may. If not, the device hears that it doesn't.
fn refusing<T>(transfer: Transfer, may: io::Result<T>) -> io::Result<(Transfer, T)> {
    if may.is_err() {
        (transfer.tell)(FileMessage::Cancel { transfer: transfer.id });
    }
    may.map(|with| (transfer, with))
}

/// An empty folder in `temp`, for files that go on from there by their own names. What a program took a copy of stays in
/// it, as some read a file only later; folders of an earlier day go.
pub fn new_folder(temp: &Path) -> io::Result<PathBuf> {
    static MADE: AtomicU32 = AtomicU32::new(0);
    let folders = temp.join("Pinnace");
    fs::create_dir_all(&folders)?;
    for folder in fs::read_dir(&folders)?.flatten() {
        let age = folder.metadata().and_then(|about| about.modified()).ok().and_then(|at| at.elapsed().ok());
        if age.is_some_and(|age| age > Duration::from_secs(24 * 60 * 60)) {
            let _ = fs::remove_dir_all(folder.path());
        }
    }
    let now = UNIX_EPOCH.elapsed().unwrap_or_default().as_millis();
    let folder = folders.join(format!("{now}-{}-{}", std::process::id(), MADE.fetch_add(1, Ordering::Relaxed)));
    fs::create_dir(&folder)?;
    Ok(folder)
}
