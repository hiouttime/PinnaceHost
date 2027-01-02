//! Files crossing a connection (`Protocol/v1.md`, section 8), the same from either end. Each moves on a thread of its own,
//! as disks block and the other end sets the pace, and that thread ends with the transfer. A folder crosses as a tar
//! archive. A name comes as the other end's system allows it, and is made fit for this one's here.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufWriter, Cursor, ErrorKind, Read, Write};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};

use pinnace_core::wire::MAX_FILE_DATA;

use crate::codec::FileMessage;

/// The most of a file sent past what the other end last said it took.
const WINDOW: u64 = 256 << 10;
/// How much is taken at most between two `took`s.
const TOOK_EVERY: u64 = 64 << 10;

/// The transfers going over a connection, each heard by its own thread.
#[derive(Default)]
pub struct Transfers(HashMap<u32, Sender<FileMessage>>);

impl Transfers {
    /// What the other end says of `transfer` from here on.
    pub fn open(&mut self, transfer: u32) -> Receiver<FileMessage> {
        let (steps, heard) = mpsc::channel();
        self.0.insert(transfer, steps);
        heard
    }

    pub fn is_open(&self, transfer: u32) -> bool {
        self.0.contains_key(&transfer)
    }

    /// Hands a step to its transfer. One of a transfer that isn't going is dropped, as this end may have given it up.
    pub fn receive(&mut self, message: FileMessage) {
        let transfer = message.transfer();
        let is_last = matches!(message, FileMessage::End { .. } | FileMessage::Cancel { .. } | FileMessage::Kept { .. });
        let is_heard = self.0.get(&transfer).is_some_and(|steps| steps.send(message).is_ok());
        if is_last || !is_heard {
            self.0.remove(&transfer);
        }
    }

    /// Gives up every one of them.
    pub fn clear(&mut self) {
        self.0.clear();
    }
}

/// One end of a transfer.
pub struct Transfer {
    pub id: u32,
    pub steps: Receiver<FileMessage>,
    /// Puts a step on its way to the other end.
    pub tell: Box<dyn Fn(FileMessage) + Send>,
    /// Hears how much has crossed, in whole percent.
    pub progress: Box<dyn Fn(u8) + Send>,
}

impl Transfer {
    /// Sends the file or folder at `path` as `name`, `to_downloads` or where the other end wants it, and answers the name
    /// that kept it under.
    pub fn send(self, path: &Path, name: &str, to_downloads: bool) -> io::Result<String> {
        self.or_cancel(self.offer(path, name, to_downloads))
    }

    /// Takes the file or folder the other end offers into `place`, where nothing is yet. `keep` hears the name offered,
    /// and answers the one it is kept under.
    pub fn receive(self, place: &Path, keep: impl FnOnce(String) -> Option<String>) -> io::Result<String> {
        self.or_cancel(self.take(place, keep))
    }

    fn or_cancel(&self, result: io::Result<String>) -> io::Result<String> {
        result.inspect_err(|_| (self.tell)(FileMessage::Cancel { transfer: self.id }))
    }

    fn offer(&self, path: &Path, name: &str, to_downloads: bool) -> io::Result<String> {
        let about = fs::metadata(path)?;
        let is_folder = about.is_dir();
        let size = if is_folder { length(path)? } else { about.len() };
        (self.tell)(FileMessage::Offer { transfer: self.id, size, is_folder, to_downloads, name: wire_name(name) });
        let mut data = BufWriter::with_capacity(MAX_FILE_DATA, Outgoing { transfer: self, size, sent: 0, took: 0 });
        if is_folder {
            let mut archive = tar::Builder::new(&mut data);
            archive.follow_symlinks(false);
            archive.append_dir_all("", path)?;
            archive.finish()?;
        } else if io::copy(&mut File::open(path)?.take(size), &mut data)? < size {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        let mut data = data.into_inner()?;
        (self.tell)(FileMessage::End { transfer: self.id });
        loop {
            if let Some(name) = data.hear()? {
                return Ok(name);
            }
        }
    }

    fn take(&self, place: &Path, keep: impl FnOnce(String) -> Option<String>) -> io::Result<String> {
        let Ok(FileMessage::Offer { size, is_folder, name, .. }) = self.steps.recv() else {
            return Err(ErrorKind::ConnectionAborted.into());
        };
        let mut data = Incoming { transfer: self, size, ready: Cursor::default(), taken: 0, told: 0, ended: false };
        let taken = if is_folder {
            fs::create_dir(place)?;
            // The archive's own end comes before the transfer's.
            unpack(tar::Archive::new(&mut data), place).and_then(|()| io::copy(&mut data, &mut io::sink())).map(drop)
        } else {
            let mut file = File::create_new(place)?;
            // One byte more than there may be, to see that the end comes instead of it.
            io::copy(&mut data.take(size.saturating_add(1)), &mut file)
                .and_then(|taken| if taken == size { Ok(()) } else { Err(ErrorKind::InvalidData.into()) })
        };
        let kept = taken.and_then(|()| keep(local_name(&name)).ok_or(ErrorKind::PermissionDenied.into())).inspect_err(|_| {
            let _ = if is_folder { fs::remove_dir_all(place) } else { fs::remove_file(place) };
        })?;
        (self.tell)(FileMessage::Kept { transfer: self.id, name: kept.clone() });
        Ok(kept)
    }

    fn crossed(&self, bytes: u64, size: u64) {
        // What a folder's archive adds to its files isn't in its size.
        (self.progress)((bytes.saturating_mul(100) / size.max(1)).min(100) as u8);
    }
}

/// Where a transfer's data is written, to go no faster than the other end takes it.
struct Outgoing<'a> {
    transfer: &'a Transfer,
    size: u64,
    sent: u64,
    took: u64,
}

impl Outgoing<'_> {
    /// Waits for the other end's next step: the name it kept the file under, or `None` when it only took more of it.
    fn hear(&mut self) -> io::Result<Option<String>> {
        match self.transfer.steps.recv() {
            Ok(FileMessage::Took { bytes, .. }) if bytes <= self.sent => {
                self.took = self.took.max(bytes);
                self.transfer.crossed(self.took, self.size);
                Ok(None)
            }
            Ok(FileMessage::Kept { name, .. }) => Ok(Some(name)),
            _ => Err(ErrorKind::ConnectionAborted.into()),
        }
    }
}

impl Write for Outgoing<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        while self.sent - self.took >= WINDOW {
            self.hear()?;
        }
        let room = (WINDOW - (self.sent - self.took)) as usize;
        let bytes = &bytes[..bytes.len().min(MAX_FILE_DATA).min(room)];
        (self.transfer.tell)(FileMessage::Data { transfer: self.transfer.id, bytes: bytes.to_vec() });
        self.sent += bytes.len() as u64;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Where a transfer's data is read from, up to its end.
struct Incoming<'a> {
    transfer: &'a Transfer,
    size: u64,
    ready: Cursor<Vec<u8>>,
    taken: u64,
    /// What the last `took` said.
    told: u64,
    ended: bool,
}

impl Read for Incoming<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.ready.position() == self.ready.get_ref().len() as u64 && !self.ended {
            match self.transfer.steps.recv() {
                Ok(FileMessage::Data { bytes, .. }) => {
                    self.taken += bytes.len() as u64;
                    self.ready = Cursor::new(bytes);
                }
                Ok(FileMessage::End { .. }) => self.ended = true,
                _ => return Err(ErrorKind::ConnectionAborted.into()),
            }
            if self.taken - self.told >= TOOK_EVERY {
                self.told = self.taken;
                (self.transfer.tell)(FileMessage::Took { transfer: self.transfer.id, bytes: self.taken });
                self.transfer.crossed(self.taken, self.size);
            }
        }
        self.ready.read(buffer)
    }
}

/// Puts what is in `archive` into `place`.
#[cfg(not(windows))]
fn unpack(mut archive: tar::Archive<impl Read>, place: &Path) -> io::Result<()> {
    archive.unpack(place)
}

/// Puts what is in `archive` into `place`, each name made fit for Windows. Links stay out: only an administrator may make
/// them there.
#[cfg(windows)]
fn unpack(mut archive: tar::Archive<impl Read>, place: &Path) -> io::Result<()> {
    for entry in archive.entries()? {
        let mut entry = entry?;
        let names: Option<Vec<String>> = (entry.path_bytes().split(|byte| *byte == b'/'))
            .filter(|name| !matches!(*name, b"" | b"."))
            .map(|name| (name != b"..").then(|| local_name(&String::from_utf8_lossy(name))))
            .collect();
        let path = place.join(names.ok_or(ErrorKind::InvalidData)?.iter().collect::<std::path::PathBuf>());
        match entry.header().entry_type() {
            tar::EntryType::Directory => fs::create_dir_all(path)?,
            tar::EntryType::Regular => entry.unpack(path).map(drop)?,
            _ => {}
        }
    }
    Ok(())
}

/// How much the files in `folder` come to.
fn length(folder: &Path) -> io::Result<u64> {
    fs::read_dir(folder)?.try_fold(0, |total, entry| {
        let entry = entry?;
        let about = entry.metadata()?;
        Ok(total + if about.is_dir() { length(&entry.path())? } else { about.len() })
    })
}

/// `name` as a file's name may cross: no slash or NUL, neither `.` nor `..`, and at most 255 bytes, cut from the stem so
/// the extension stays. The other end ends a connection whose offer breaks this.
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

/// `name`, which came over the wire, as a file may be called here: all but Windows take it as it is.
pub fn local_name(name: &str) -> String {
    if cfg!(windows) { windows_name(name) } else { name.into() }
}

/// `name` without what Windows keeps for itself: the characters of paths and patterns, a dot or a space at the end, and
/// the names of its devices.
fn windows_name(name: &str) -> String {
    let fit = name.replace(|letter: char| letter < ' ' || r#"<>:"/\|?*"#.contains(letter), "-");
    let fit = fit.trim_end_matches(['.', ' ']);
    let stem = fit.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    let numbered = |device| stem.strip_prefix(device).is_some_and(|number| matches!(number.as_bytes(), [b'1'..=b'9']));
    let is_device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || numbered("COM") || numbered("LPT");
    match fit {
        "" => "File".into(),
        _ if is_device => format!("_{fit}"),
        _ => fit.into(),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::thread;

    use super::*;

    /// A folder of the test's own, empty.
    fn folder(test: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("pinnace-files-{}-{test}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir(&folder).unwrap();
        folder
    }

    /// One transfer between two ends, with what went over the wire.
    fn cross(from: &Path, name: &str, to: &Path) -> (io::Result<String>, io::Result<String>, Vec<FileMessage>) {
        let ends: [Arc<Mutex<Transfers>>; 2] = Default::default();
        let wire = Arc::new(Mutex::new(Vec::new()));
        let [sender, receiver] = [0, 1].map(|end| {
            let (other, wire) = (ends[1 - end].clone(), wire.clone());
            let tell = move |message: FileMessage| {
                wire.lock().unwrap().push(message.clone());
                other.lock().unwrap().receive(message);
            };
            Transfer { id: 7, steps: ends[end].lock().unwrap().open(7), tell: Box::new(tell), progress: Box::new(|_| {}) }
        });
        let to = to.to_owned();
        let received = thread::spawn(move || receiver.receive(&to, |name| Some(format!("kept {name}"))));
        let sent = sender.send(from, name, true);
        let received = received.join().unwrap();
        let wire = std::mem::take(&mut *wire.lock().unwrap());
        (sent, received, wire)
    }

    #[test]
    fn a_large_file_crosses_no_faster_than_it_is_taken() {
        let folder = folder("large");
        let bytes: Vec<u8> = (0..WINDOW as u32 * 3 + 10).map(|at| (at % 251) as u8).collect();
        fs::write(folder.join("a"), &bytes).unwrap();
        let (sent, received, wire) = cross(&folder.join("a"), "a/b", &folder.join("b"));
        assert_eq!((sent.unwrap(), received.unwrap()), ("kept a-b".into(), "kept a-b".into()));
        assert!(fs::read(folder.join("b")).unwrap() == bytes);
        let size = bytes.len() as u64;
        let offer = FileMessage::Offer { transfer: 7, size, is_folder: false, to_downloads: true, name: "a-b".into() };
        assert_eq!(wire[0], offer);
        let (mut sent, mut took) = (0, 0);
        for message in wire {
            match message {
                FileMessage::Data { bytes, .. } => sent += bytes.len() as u64,
                FileMessage::Took { bytes, .. } => took = bytes,
                _ => {}
            }
            assert!(sent - took <= WINDOW);
        }
        fs::remove_dir_all(folder).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_crosses_with_all_that_is_in_it() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let folder = folder("folder");
        let deep = folder.join("a/深/空");
        fs::create_dir_all(&deep).unwrap();
        fs::write(folder.join("a/深/run.sh"), vec![7; WINDOW as usize * 2]).unwrap();
        fs::set_permissions(folder.join("a/深/run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        symlink("深/run.sh", folder.join("a/link")).unwrap();
        let (sent, received, _) = cross(&folder.join("a"), "a", &folder.join("b"));
        assert_eq!((sent.unwrap(), received.unwrap()), ("kept a".into(), "kept a".into()));
        assert_eq!(fs::read(folder.join("b/深/run.sh")).unwrap().len(), WINDOW as usize * 2);
        assert_eq!(fs::metadata(folder.join("b/深/run.sh")).unwrap().permissions().mode() & 0o777, 0o755);
        assert_eq!(fs::read_link(folder.join("b/link")).unwrap(), Path::new("深/run.sh"));
        assert!(folder.join("b/深/空").is_dir());
        fs::remove_dir_all(folder).unwrap();
    }

    /// A folder as it comes from a system that allows what Windows doesn't.
    #[cfg(windows)]
    #[test]
    fn a_folder_is_made_fit_for_windows() {
        let folder = folder("fit");
        let mut archive = tar::Builder::new(Vec::new());
        let mut add = |kind: tar::EntryType, path: &[u8], bytes: &[u8]| {
            let mut header = tar::Header::new_gnu();
            header.as_old_mut().name[..path.len()].copy_from_slice(path);
            header.set_entry_type(kind);
            header.set_size(bytes.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            archive.append(&header, bytes).unwrap();
        };
        add(tar::EntryType::Directory, b"12:30/", b"");
        add(tar::EntryType::Regular, b"12:30/a?.txt", b"text");
        add(tar::EntryType::Symlink, b"link", b"");
        let good = archive.into_inner().unwrap();
        unpack(tar::Archive::new(&good[..]), &folder).unwrap();
        assert_eq!(fs::read(folder.join("12-30").join("a-.txt")).unwrap(), b"text");
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1, "the link stays out");

        let mut header = tar::Header::new_gnu();
        header.as_old_mut().name[..9].copy_from_slice(b"../escape");
        header.set_size(0);
        header.set_cksum();
        let mut archive = tar::Builder::new(Vec::new());
        archive.append(&header, &b""[..]).unwrap();
        let bad = archive.into_inner().unwrap();
        assert!(unpack(tar::Archive::new(&bad[..]), &folder.join("12-30")).is_err() && !folder.join("escape").exists());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_failure_at_either_end_ends_both() {
        let folder = folder("failure");
        fs::write(folder.join("a"), vec![7; WINDOW as usize * 2]).unwrap();
        // Something is there already, which stays.
        fs::write(folder.join("b"), "mine").unwrap();
        let (sent, received, _) = cross(&folder.join("a"), "a", &folder.join("b"));
        assert!(sent.is_err() && received.is_err());
        assert_eq!(fs::read(folder.join("b")).unwrap(), b"mine");
        let (sent, received, wire) = cross(&folder.join("nowhere"), "a", &folder.join("c"));
        assert!(sent.is_err() && received.is_err() && !folder.join("c").exists());
        assert!(wire.iter().all(|message| *message == FileMessage::Cancel { transfer: 7 }));
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_file_of_another_size_than_offered_is_refused() {
        let folder = folder("size");
        for (size, data) in [(3, 4), (3, 2)] {
            let mut transfers = Transfers::default();
            let transfer = Transfer { id: 1, steps: transfers.open(1), tell: Box::new(|_| {}), progress: Box::new(|_| {}) };
            let (is_folder, to_downloads) = (false, true);
            transfers.receive(FileMessage::Offer { transfer: 1, size, is_folder, to_downloads, name: "a".into() });
            transfers.receive(FileMessage::Data { transfer: 1, bytes: vec![7; data] });
            transfers.receive(FileMessage::End { transfer: 1 });
            assert!(transfer.receive(&folder.join("a"), Some).is_err() && !folder.join("a").exists());
        }
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_name_is_made_fit_to_cross() {
        for (name, wire) in [("", "File"), ("..", "File"), ("a/b.txt", "a-b.txt"), ("Café.pdf", "Café.pdf")] {
            assert_eq!(wire_name(name), wire);
        }
        let long = wire_name(&format!("{}.jpeg", "é".repeat(200)));
        assert!(long.len() <= 255 && long.ends_with("é.jpeg"));
        assert_eq!(wire_name(&"x".repeat(300)).len(), 255);
    }

    #[test]
    fn a_name_is_made_fit_for_windows() {
        for (name, fit) in [
            ("报告 2.pdf", "报告 2.pdf"),
            (r"..\..\evil.exe", "..-..-evil.exe"),
            ("C:a", "C-a"),
            ("12:30?.txt", "12-30-.txt"),
            ("ends. .", "ends"),
            ("...", "File"),
            ("nul.txt", "_nul.txt"),
            ("Com1", "_Com1"),
            ("COM10.txt", "COM10.txt"),
            ("console", "console"),
        ] {
            assert_eq!(windows_name(name), fit);
        }
    }
}
