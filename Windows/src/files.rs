//! The Downloads folder of the person signed in, where the files a device sends are kept (section 8). The host runs as
//! `SYSTEM`, so each thread that reads or writes a file for a device becomes that person first: a device reaches what
//! they do and no more, and what it sends is theirs.

use std::io;
use std::path::{Path, PathBuf};

use pinnace_host_common::Downloads;
use windows::Win32::UI::Shell::{FOLDERID_Downloads, FOLDERID_LocalAppData};
use windows::core::GUID;

use crate::system;

pub struct TheirDownloads;

impl Downloads for TheirDownloads {
    fn enter(&self) -> io::Result<()> {
        Ok(system::become_person()?)
    }

    fn is_open(&self) -> bool {
        folder().is_some()
    }

    fn temp(&self) -> PathBuf {
        their(&FOLDERID_LocalAppData).unwrap_or_default().join("Temp")
    }

    /// The folder itself: a file moved there from elsewhere would keep the access rights of where it came from.
    fn arrivals(&self) -> PathBuf {
        folder().unwrap_or_default()
    }

    fn keep(&self, path: &Path, name: String) -> Option<String> {
        keep(&folder()?, path, &name, |from, to| std::fs::rename(from, to).is_ok())
    }
}

fn folder() -> Option<PathBuf> {
    their(&FOLDERID_Downloads).filter(|folder| folder.is_dir())
}

fn their(folder: &GUID) -> Option<PathBuf> {
    system::known_folder(folder, Some(*system::person().ok()?))
}

/// Has `moved` put the file or folder at `path` into `folder` under the first of `name`, "name (2).ext", "name
/// (3).ext"… that is free, and answers the name it got.
pub fn keep(folder: &Path, path: &Path, name: &str, moved: impl FnOnce(&Path, &Path) -> bool) -> Option<String> {
    let (stem, suffix) = match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem, format!(".{extension}")),
        _ => (name, String::new()),
    };
    let names = std::iter::once(name.to_owned()).chain((2..).map(|number| format!("{stem} ({number}){suffix}")));
    let free = names.into_iter().find(|name| std::fs::symlink_metadata(folder.join(name)).is_err())?;
    moved(path, &folder.join(&free)).then_some(free)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_that_is_taken_gets_a_number() {
        let folder = std::env::temp_dir().join(format!("pinnace-keep-{}", std::process::id()));
        std::fs::create_dir(&folder).unwrap();
        let arrival = folder.join("arrival");
        let keep = |name: &str| {
            std::fs::write(&arrival, name).unwrap();
            keep(&folder, &arrival, name, |from, to| std::fs::rename(from, to).is_ok()).unwrap()
        };
        assert_eq!([keep("报告.tar.gz"), keep("报告.tar.gz"), keep("报告.tar.gz")], ["报告.tar.gz", "报告.tar (2).gz", "报告.tar (3).gz"]);
        assert_eq!([keep(".env"), keep(".env"), keep("a")], [".env", ".env (2)", "a"]);
        std::fs::remove_dir_all(folder).unwrap();
    }
}
