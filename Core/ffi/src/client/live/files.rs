//! The files a session moves (`Protocol/v1.md`, section 8): those sent to the host, one at a time in the order given, to
//! its Downloads folder, to be pasted there, or to where the person let go of them, and those taken from it.

use std::collections::HashMap;
use std::ops::Range;
use std::path::Path;
use std::sync::mpsc::Receiver;

use pinnace_protocol::files::Transfers;

use crate::codec::{DragItem, FileMessage, Integer};

/// A file or folder to send.
#[derive(Debug, Clone, uniffi::Record)]
pub struct OutgoingFile {
    pub path: String,
    pub name: String,
    /// The file is a copy made for sending, removed once it was sent or given up. The person's own files stay.
    pub is_copy: bool,
}

impl OutgoingFile {
    /// Nothing more is to be sent of it.
    pub fn discard(&self) {
        if self.is_copy {
            // A folder isn't taken by the first.
            let _ = std::fs::remove_file(&self.path).or_else(|_| std::fs::remove_dir_all(&self.path));
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FileStage {
    Waiting,
    Sending,
    Receiving,
    /// The host kept it in Downloads under this name, which may have a number added.
    Kept { name: String },
    /// It is where the person let go of it, on the host or this device, or there to be pasted.
    Placed,
    Failed,
}

impl FileStage {
    fn is_over(&self) -> bool {
        !matches!(self, Self::Waiting | Self::Sending | Self::Receiving)
    }
}

/// A file on its way, or that just finished.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FileTransfer {
    pub id: u32,
    pub name: String,
    /// How much of it has crossed, in whole percent.
    pub percent: u8,
    pub stage: FileStage,
}

struct Moving {
    shown: FileTransfer,
    /// What is to be sent, until it is.
    file: Option<OutgoingFile>,
    /// It goes to the host's Downloads folder. Anything else waits for it, for as long as the connection lasts.
    to_downloads: bool,
}

impl Moving {
    fn waiting(id: u32, file: OutgoingFile, to_downloads: bool) -> Self {
        let shown = FileTransfer { id, name: file.name.clone(), percent: 0, stage: FileStage::Waiting };
        Moving { shown, file: Some(file), to_downloads }
    }
}

/// Files that are pasted together, once the host kept them all.
struct Batch {
    files: Range<u32>,
    /// How many of them the host has.
    kept: usize,
    /// One of them failed.
    failed: bool,
}

/// What was last copied, on this device or the host, as far as pasting goes.
struct Paste {
    /// This device's number for its own last copy.
    copy: Integer,
    /// The files of it still to get onto the host's pasteboard; `None` once that has them, or something newer.
    batch: Option<Batch>,
    /// Nothing was done on the host since, so the paste still goes where the person meant it to.
    presses: bool,
}

#[derive(Default)]
pub struct Files {
    moving: Vec<Moving>,
    transfers: Transfers,
    /// The number the last file of this device's was given; each is new to the session.
    last: u32,
    paste: Option<Paste>,
    /// What the person drags over the host, or last did, with the numbers it knows it by.
    carried: Vec<(u32, OutgoingFile)>,
    /// What they let go of there, which it may ask for.
    dropped: HashMap<u32, OutgoingFile>,
}

impl Files {
    pub fn shown(&self) -> Vec<FileTransfer> {
        self.moving.iter().map(|moving| moving.shown.clone()).collect()
    }

    /// Adds files for the host's Downloads folder.
    pub fn add(&mut self, files: Vec<OutgoingFile>) {
        let files = self.number(files);
        self.moving.extend(files.into_iter().map(|(id, file)| Moving::waiting(id, file, true)));
    }

    fn number(&mut self, files: Vec<OutgoingFile>) -> Vec<(u32, OutgoingFile)> {
        let first = self.last + 1;
        self.last += files.len() as u32;
        (first..).zip(files).collect()
    }

    /// Adds the files of `copy` to be pasted, unless that was done. Whether they are still on their way; if not, the host
    /// pastes what it has.
    pub fn paste(&mut self, copy: Integer, files: Vec<OutgoingFile>) -> bool {
        let is_known = self.paste.as_ref().is_some_and(|paste| {
            // Pasting again sends them all again when one failed.
            paste.copy == copy && paste.batch.as_ref().is_none_or(|batch| !batch.failed)
        });
        if !is_known {
            let first = self.last + 1;
            let files = self.number(files);
            self.moving.extend(files.into_iter().map(|(id, file)| Moving::waiting(id, file, false)));
            let files = first..self.last + 1;
            let batch = (!files.is_empty()).then(|| Batch { files, kept: 0, failed: false });
            self.paste = Some(Paste { copy, batch, presses: true });
        }
        self.paste.as_mut().is_some_and(|paste| {
            paste.presses = true;
            paste.batch.is_some()
        })
    }

    /// Something was copied on the host after `copy` was here.
    pub fn host_copied(&mut self, copy: Integer) {
        self.paste = Some(Paste { copy, batch: None, presses: false });
    }

    /// The session ended; by the next, the host's pasteboard may hold anything.
    pub fn forget_paste(&mut self) {
        self.paste = None;
    }

    /// The person did something else on the host, so what they pasted isn't pasted by itself any more.
    pub fn acted(&mut self) {
        self.paste.iter_mut().for_each(|paste| paste.presses = false);
    }

    /// The person drags `files` over the host. Answers them as it is to hear of them.
    pub fn carry(&mut self, files: Vec<OutgoingFile>) -> Vec<DragItem> {
        self.carried = self.number(files);
        let items = self.carried.iter().map(|(transfer, file)| DragItem {
            transfer: *transfer,
            name: file.name.clone(),
            is_folder: Path::new(&file.path).is_dir(),
        });
        items.collect()
    }

    /// The person let go of what they carried. What nobody there takes isn't asked for.
    pub fn drop(&mut self) {
        self.dropped.extend(self.carried.drain(..));
    }

    /// The host asks for a file let go of over it. False when there is none of that number.
    pub fn asked(&mut self, id: u32) -> bool {
        let file = self.dropped.remove(&id);
        let is_there = file.is_some();
        self.moving.extend(file.map(|file| Moving::waiting(id, file, false)));
        is_there
    }

    /// The numbers of the files to paste once the host has them all, given once, and whether to paste them by itself.
    pub fn pasted(&mut self) -> Option<(Vec<u32>, bool)> {
        let paste = self.paste.as_mut()?;
        let batch = paste.batch.take_if(|batch| batch.kept == batch.files.len())?;
        Some((batch.files.collect(), paste.presses))
    }

    /// Whether every file came to its end.
    pub fn is_done(&self) -> bool {
        self.moving.iter().all(|moving| moving.shown.stage.is_over())
    }

    /// The next file waiting, unless one is going, whether it goes to Downloads, and what the host will say of it.
    pub fn next(&mut self) -> Option<(u32, OutgoingFile, bool, Receiver<FileMessage>)> {
        if self.moving.iter().any(|moving| moving.shown.stage == FileStage::Sending) {
            return None;
        }
        let (moving, file) = self.moving.iter_mut().find_map(|moving| moving.file.take().map(|file| (moving, file)))?;
        moving.shown.stage = FileStage::Sending;
        Some((moving.shown.id, file, moving.to_downloads, self.transfers.open(moving.shown.id)))
    }

    /// Begins to take the host's file `id`, called `name` here.
    pub fn fetch(&mut self, id: u32, name: String) -> Receiver<FileMessage> {
        // It may be asked for again, and the host numbers its files anew with each connection.
        self.moving.retain(|moving| moving.shown.id != id);
        let shown = FileTransfer { id, name, percent: 0, stage: FileStage::Receiving };
        self.moving.push(Moving { shown, file: None, to_downloads: false });
        self.transfers.open(id)
    }

    pub fn receive(&mut self, message: FileMessage) {
        self.transfers.receive(message);
    }

    pub fn progress(&mut self, id: u32, percent: u8) {
        self.moving.iter_mut().filter(|moving| moving.shown.id == id).for_each(|moving| moving.shown.percent = percent);
    }

    /// The file came to its end: kept under a name, or not.
    pub fn finish(&mut self, id: u32, kept: Option<String>) {
        let batch = self.paste.as_mut().and_then(|paste| paste.batch.as_mut());
        if let Some(batch) = batch.filter(|batch| batch.files.contains(&id)) {
            batch.kept += usize::from(kept.is_some());
            batch.failed |= kept.is_none();
        }
        for moving in self.moving.iter_mut().filter(|moving| moving.shown.id == id) {
            moving.shown.stage = match &kept {
                None => FileStage::Failed,
                Some(name) if moving.to_downloads => FileStage::Kept { name: name.clone() },
                Some(_) => FileStage::Placed,
            };
        }
    }

    /// The connection ended: those going are lost, and so are those pasted or let go of, which nothing on the host waits for
    /// any more. The others waiting go on once there is another.
    pub fn disconnected(&mut self) {
        self.give_up(|moving| !moving.to_downloads);
    }

    /// Gives up those going and every one waiting, and answers the numbers of the latter, which the host doesn't know yet.
    pub fn stop(&mut self) -> Vec<u32> {
        self.give_up(|_| true)
    }

    fn give_up(&mut self, waiting: impl Fn(&Moving) -> bool) -> Vec<u32> {
        self.transfers.clear();
        self.dropped.drain().for_each(|(_, file)| file.discard());
        let waiting = self.moving.iter_mut().filter(|moving| waiting(moving));
        let given_up: Vec<_> = waiting.filter_map(|moving| Some((moving.shown.id, moving.file.take()?))).collect();
        for (id, file) in &given_up {
            file.discard();
            self.finish(*id, None);
        }
        given_up.into_iter().map(|(id, _)| id).collect()
    }

    /// Stops showing the ones that finished.
    pub fn clear_finished(&mut self) {
        self.moving.retain(|moving| !moving.shown.stage.is_over());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::HOST_TRANSFERS;

    fn files(names: &[&str]) -> Vec<OutgoingFile> {
        names.iter().map(|name| OutgoingFile { path: "/nowhere".into(), name: (*name).into(), is_copy: false }).collect()
    }

    fn stages(files: &Files) -> Vec<FileStage> {
        files.shown().into_iter().map(|shown| shown.stage).collect()
    }

    /// The host keeps the next file under its number.
    fn keep(files: &mut Files) {
        let (id, ..) = files.next().unwrap();
        files.finish(id, Some(id.to_string()));
    }

    #[test]
    fn files_go_one_after_another() {
        let mut moving = Files::default();
        moving.add(files(&["a", "b", "c"]));
        let (id, file, _, _steps) = moving.next().unwrap();
        assert_eq!((id, file.name.as_str(), moving.next().is_none()), (1, "a", true));
        moving.disconnected();
        moving.finish(1, None);
        assert_eq!(stages(&moving), [FileStage::Failed, FileStage::Waiting, FileStage::Waiting]);
        keep(&mut moving);
        assert!(!moving.is_done());
        moving.stop();
        assert_eq!(stages(&moving)[1..], [FileStage::Kept { name: "2".into() }, FileStage::Failed]);
        assert!(moving.is_done() && moving.next().is_none());
        moving.clear_finished();
        assert!(moving.shown().is_empty());
    }

    #[test]
    fn a_copy_is_sent_once_and_pasted_when_all_of_it_is_there() {
        let mut moving = Files::default();
        let copy = |moving: &mut Files, number| moving.paste(Integer(number), files(&["p", "q"]));
        assert!(copy(&mut moving, 7));
        keep(&mut moving);
        assert_eq!(moving.pasted(), None);
        moving.acted();
        assert!(copy(&mut moving, 7), "it is on its way");
        keep(&mut moving);
        assert_eq!(moving.pasted(), Some((vec![1, 2], true)));
        assert_eq!((stages(&moving), moving.pasted()), (vec![FileStage::Placed; 2], None));
        assert!(!copy(&mut moving, 7), "the host has it");

        assert!(copy(&mut moving, 8));
        moving.acted();
        keep(&mut moving);
        keep(&mut moving);
        assert_eq!(moving.pasted(), Some((vec![3, 4], false)), "the person went on");

        assert!(copy(&mut moving, 9));
        let (id, ..) = moving.next().unwrap();
        moving.finish(id, None);
        keep(&mut moving);
        assert_eq!(moving.pasted(), None, "one of them failed");
        assert!(copy(&mut moving, 9), "so pasting sends them again");
        keep(&mut moving);
        moving.disconnected();
        assert_eq!(moving.pasted(), None, "the host forgot the first with the connection");
        assert!(copy(&mut moving, 9), "so both go again");
        moving.host_copied(Integer(9));
        assert!(!copy(&mut moving, 9), "the host's own copy is newer");
        assert!(!moving.paste(Integer(10), vec![]), "no files were copied");
    }

    #[test]
    fn a_file_let_go_of_is_sent_once_the_host_asks_for_it() {
        let mut moving = Files::default();
        let carry = |moving: &mut Files, names: &[&str]| {
            moving.carry(files(names)).into_iter().map(|item| item.transfer).collect::<Vec<_>>()
        };
        assert_eq!(carry(&mut moving, &["z"]), [1]);
        assert_eq!(carry(&mut moving, &["a", "b", "c"]), [2, 3, 4]);
        assert!(!moving.asked(3), "the person still holds it");
        moving.drop();
        assert!(moving.shown().is_empty() && moving.next().is_none());
        assert!(!moving.asked(1), "it left again");
        assert!(moving.asked(3) && !moving.asked(3) && !moving.asked(9));
        keep(&mut moving);
        assert_eq!(moving.shown().iter().map(|shown| (shown.id, shown.name.as_str())).collect::<Vec<_>>(), [(3, "b")]);
        assert_eq!(stages(&moving), [FileStage::Placed]);

        moving.add(files(&["d"]));
        assert!(moving.asked(4));
        assert_eq!(moving.stop(), [5, 4], "the host waits for the last");
        assert!(!moving.asked(2), "the person stopped them all");
        moving.clear_finished();

        moving.add(files(&["e"]));
        assert_eq!(carry(&mut moving, &["f", "g"]), [7, 8]);
        moving.drop();
        assert!(moving.asked(7));
        moving.disconnected();
        assert_eq!(stages(&moving), [FileStage::Waiting, FileStage::Failed]);
        assert!(!moving.asked(8));
    }

    #[test]
    fn files_taken_from_the_host_come_side_by_side() {
        let mut moving = Files::default();
        let (first, second) = (HOST_TRANSFERS, HOST_TRANSFERS + 1);
        let _steps = [moving.fetch(first, "a".into()), moving.fetch(second, "b".into())];
        moving.progress(first, 40);
        assert_eq!((moving.shown()[0].percent, moving.is_done(), moving.next().is_none()), (40, false, true));
        moving.finish(first, Some("a".into()));
        moving.finish(second, None);
        assert_eq!((moving.is_done(), stages(&moving)), (true, vec![FileStage::Placed, FileStage::Failed]));
        let _again = moving.fetch(second, "b".into());
        assert_eq!(stages(&moving), [FileStage::Placed, FileStage::Receiving]);
    }
}
