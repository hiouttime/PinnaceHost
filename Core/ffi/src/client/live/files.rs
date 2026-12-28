//! The files a session sends to the host's Downloads folder, one at a time, in the order given (`Protocol/v1.md`,
//! section 8).

use std::fs::File;
use std::io::Read;
use std::path::Path;

use crate::codec::{FileMessage, file_window, max_file_data};

/// A file to send.
#[derive(Debug, Clone, uniffi::Record)]
pub struct OutgoingFile {
    pub path: String,
    pub name: String,
    /// The file is a copy made for sending, removed once it was sent or given up. The person's own files stay.
    pub is_copy: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FileStage {
    Waiting,
    Sending,
    /// The host kept it in Downloads under this name, which may have a number added.
    Kept { name: String },
    Failed,
}

/// A file on its way, or that just finished.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FileUpload {
    pub id: u32,
    pub name: String,
    /// How much of it the host took, in whole percent.
    pub percent: u8,
    pub stage: FileStage,
}

struct Upload {
    shown: FileUpload,
    file: OutgoingFile,
}

/// The file going now. It is never read further than the window past what the host last said it took, so the device's
/// input never waits long behind one.
struct Transfer {
    id: u32,
    source: File,
    size: u64,
    sent: u64,
    took: u64,
    ended: bool,
}

#[derive(Default)]
pub struct Files {
    uploads: Vec<Upload>,
    transfer: Option<Transfer>,
    /// The number the last file was given; each is new to the session, and tells its messages from another's.
    last: u32,
}

impl Files {
    pub fn shown(&self) -> Vec<FileUpload> {
        self.uploads.iter().map(|upload| upload.shown.clone()).collect()
    }

    pub fn add(&mut self, files: Vec<OutgoingFile>) {
        for file in files {
            self.last += 1;
            let shown = FileUpload { id: self.last, name: file.name.clone(), percent: 0, stage: FileStage::Waiting };
            self.uploads.push(Upload { shown, file });
        }
    }

    /// Whether every file came to its end.
    pub fn is_done(&self) -> bool {
        self.transfer.is_none() && self.uploads.iter().all(|upload| upload.shown.stage != FileStage::Waiting)
    }

    /// Stops showing the ones that finished.
    pub fn clear_finished(&mut self) {
        self.uploads.retain(|upload| matches!(upload.shown.stage, FileStage::Waiting | FileStage::Sending));
    }

    /// Starts the next file waiting, unless one is going.
    pub fn next(&mut self, send: &mut dyn FnMut(FileMessage)) {
        while self.transfer.is_none()
            && let Some(upload) = self.uploads.iter_mut().find(|upload| upload.shown.stage == FileStage::Waiting)
        {
            let id = upload.shown.id;
            let source = File::open(&upload.file.path).and_then(|file| Ok((file.metadata()?.len(), file)));
            let Ok((size, source)) = source else {
                self.finish(id, FileStage::Failed);
                continue;
            };
            upload.shown.stage = FileStage::Sending;
            send(FileMessage::Offer { transfer: id, size, name: wire_name(&upload.file.name) });
            self.transfer = Some(Transfer { id, source, size, sent: 0, took: 0, ended: false });
            self.pump(send);
        }
    }

    /// Sends as much of the file going as the window lets, and its end once all of it went.
    fn pump(&mut self, send: &mut dyn FnMut(FileMessage)) {
        let Some(transfer) = &mut self.transfer else { return };
        while transfer.sent < transfer.size && transfer.sent - transfer.took < file_window() {
            // Never past the size offered, even if the file grew since.
            let mut bytes = vec![0; u64::from(max_file_data()).min(transfer.size - transfer.sent) as usize];
            if transfer.source.read_exact(&mut bytes).is_err() {
                return self.cancel(send);
            }
            transfer.sent += bytes.len() as u64;
            send(FileMessage::Data { transfer: transfer.id, bytes });
        }
        if transfer.sent == transfer.size && !std::mem::replace(&mut transfer.ended, true) {
            send(FileMessage::End { transfer: transfer.id });
        }
    }

    /// Gives up the file going.
    fn cancel(&mut self, send: &mut dyn FnMut(FileMessage)) {
        if let Some(Transfer { id, .. }) = self.transfer {
            send(FileMessage::Cancel { transfer: id });
            self.finish(id, FileStage::Failed);
        }
    }

    /// Takes a step from the host, and goes on with the next file once this one is through.
    pub fn receive(&mut self, message: FileMessage, send: &mut dyn FnMut(FileMessage)) {
        let Some(transfer) = &mut self.transfer else { return };
        match message {
            FileMessage::Took { transfer: id, bytes } if id == transfer.id && bytes <= transfer.sent => {
                transfer.took = transfer.took.max(bytes);
                let percent = (transfer.took * 100 / transfer.size.max(1)) as u8;
                self.uploads.iter_mut().filter(|upload| upload.shown.id == id).for_each(|upload| upload.shown.percent = percent);
                self.pump(send);
            }
            FileMessage::Kept { transfer: id, name } if id == transfer.id => self.finish(id, FileStage::Kept { name }),
            FileMessage::Cancel { transfer: id } if id == transfer.id => self.finish(id, FileStage::Failed),
            _ => {}
        }
        self.next(send);
    }

    /// The connection ended: the file going is lost, and those waiting go on once there is another.
    pub fn disconnected(&mut self) {
        if let Some(Transfer { id, .. }) = self.transfer {
            self.finish(id, FileStage::Failed);
        }
    }

    /// Gives up the file going and every one waiting.
    pub fn stop(&mut self, send: &mut dyn FnMut(FileMessage)) {
        self.cancel(send);
        let waiting: Vec<_> = self.shown().into_iter().filter(|shown| shown.stage == FileStage::Waiting).collect();
        waiting.into_iter().for_each(|shown| self.finish(shown.id, FileStage::Failed));
    }

    fn finish(&mut self, id: u32, stage: FileStage) {
        self.transfer.take_if(|transfer| transfer.id == id);
        for upload in self.uploads.iter_mut().filter(|upload| upload.shown.id == id) {
            if upload.file.is_copy {
                let _ = std::fs::remove_file(&upload.file.path);
            }
            upload.shown.stage = stage.clone();
        }
    }
}

/// `name` as a file's name may go to the host: no slash or NUL, neither `.` nor `..`, and at most 255 bytes, cut from the
/// stem so the extension stays. The host ends a connection whose offer breaks this.
fn wire_name(name: &str) -> String {
    const MOST: usize = 255;
    let cleaned = name.replace(['/', '\0'], "-");
    if matches!(cleaned.as_str(), "" | "." | "..") {
        return "File".into();
    }
    // An extension longer than this isn't one worth keeping.
    let extension = Path::new(&cleaned).extension().and_then(|extension| extension.to_str()).filter(|kept| kept.len() <= 16);
    let suffix = extension.map(|extension| format!(".{extension}")).unwrap_or_default();
    let stem = &cleaned[..cleaned.len() - suffix.len()];
    let end = stem.floor_char_boundary(MOST - suffix.len());
    format!("{}{suffix}", &stem[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, size: usize) -> OutgoingFile {
        let path = std::env::temp_dir().join(format!("pinnace-{}-{name}", std::process::id()));
        std::fs::write(&path, vec![7; size]).unwrap();
        OutgoingFile { path: path.to_str().unwrap().into(), name: name.into(), is_copy: true }
    }

    fn step(files: &mut Files, message: FileMessage) -> Vec<FileMessage> {
        let mut sent = Vec::new();
        files.receive(message, &mut |message| sent.push(message));
        sent
    }

    #[test]
    fn a_large_file_waits_for_the_host_to_take_it() {
        let mut files = Files::default();
        let size = file_window() as usize + 10;
        let (large, small) = (file("large.bin", size), file("small.txt", 3));
        let copies = [large.path.clone(), small.path.clone()];
        files.add(vec![large, small]);
        let mut sent = Vec::new();
        files.next(&mut |message| sent.push(message));
        assert_eq!(sent[0], FileMessage::Offer { transfer: 1, size: size as u64, name: "large.bin".into() });
        assert!(!matches!(sent.last(), Some(FileMessage::End { .. })), "the window is full");

        let rest = step(&mut files, FileMessage::Took { transfer: 1, bytes: 10 });
        assert_eq!(rest, [FileMessage::Data { transfer: 1, bytes: vec![7; 10] }, FileMessage::End { transfer: 1 }]);
        assert!(step(&mut files, FileMessage::Took { transfer: 1, bytes: size as u64 }).is_empty());
        assert_eq!(files.shown()[0].percent, 100);

        let next = step(&mut files, FileMessage::Kept { transfer: 1, name: "large 2.bin".into() });
        assert_eq!(files.shown()[0].stage, FileStage::Kept { name: "large 2.bin".into() });
        assert_eq!(next.len(), 3);
        step(&mut files, FileMessage::Cancel { transfer: 2 });
        assert_eq!(files.shown()[1].stage, FileStage::Failed);
        assert!(files.is_done() && copies.iter().all(|path| !Path::new(path).exists()));
        files.clear_finished();
        assert!(files.shown().is_empty());
    }

    #[test]
    fn a_lost_connection_fails_the_file_going_and_keeps_the_rest() {
        let mut files = Files::default();
        files.add(vec![file("a", 0), file("b", 1), OutgoingFile { path: "/nowhere".into(), name: "c".into(), is_copy: false }]);
        let mut sent = Vec::new();
        files.next(&mut |message| sent.push(message));
        assert_eq!(sent, [FileMessage::Offer { transfer: 1, size: 0, name: "a".into() }, FileMessage::End { transfer: 1 }]);
        files.disconnected();
        assert_eq!(files.shown()[1].stage, FileStage::Waiting);
        files.next(&mut |_| {});
        files.stop(&mut |message| assert_eq!(message, FileMessage::Cancel { transfer: 2 }));
        assert!(files.shown().iter().all(|shown| shown.stage == FileStage::Failed) && files.is_done());
    }

    #[test]
    fn a_name_is_made_fit_for_the_host() {
        for (name, wire) in [("", "File"), ("..", "File"), ("a/b.txt", "a-b.txt"), ("Café.pdf", "Café.pdf")] {
            assert_eq!(wire_name(name), wire);
        }
        let long = wire_name(&format!("{}.jpeg", "é".repeat(200)));
        assert!(long.len() <= 255 && long.ends_with("é.jpeg"));
        assert_eq!(wire_name(&"x".repeat(300)).len(), 255);
    }
}
