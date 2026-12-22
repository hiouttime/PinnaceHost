//! The files the host keeps in its data folder, which only the shell user may enter. They are written for the shell
//! that runs the host, and no one else.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

use pinnace_host_common::Vault;

pub struct Folder(pub PathBuf);

impl Vault for Folder {
    fn read(&self, name: &str) -> Option<Vec<u8>> {
        std::fs::read(self.0.join(name)).ok()
    }

    fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
        std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(self.0.join(name))?.write_all(bytes)
    }
}
