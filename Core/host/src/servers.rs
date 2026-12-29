//! The STUN and TURN servers of the person's own, such as a relay in their own country (section 11). The host maps and
//! relays with them, and tells them to the devices it lets in, which then do the same.

use std::sync::{Arc, Mutex, PoisonError};

use pinnace_core::cloudflare::IceServerEntry;

use crate::Vault;

const FILE: &str = "servers.txt";

pub struct Servers {
    vault: Arc<dyn Vault>,
    lines: Mutex<Vec<String>>,
}

impl Servers {
    pub fn load(vault: Arc<dyn Vault>) -> Arc<Self> {
        let saved = vault.read(FILE).unwrap_or_default();
        Arc::new(Servers { lines: Mutex::new(lines(&String::from_utf8_lossy(&saved))), vault })
    }

    /// Each server as the person wrote it.
    pub fn lines(&self) -> Vec<String> {
        self.lines.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub fn entries(&self) -> Vec<IceServerEntry> {
        self.lines().iter().filter_map(|line| IceServerEntry::parse(line)).collect()
    }

    /// Takes the servers in `text`, one to a line, in place of those before. When a line isn't one, nothing changes and
    /// that line comes back.
    pub fn set(&self, text: &str) -> Result<(), String> {
        let lines = lines(text);
        if let Some(wrong) = lines.iter().find(|line| IceServerEntry::parse(line).is_none()) {
            return Err(wrong.clone());
        }
        if let Err(error) = self.vault.write(FILE, lines.join("\n").as_bytes()) {
            log::error!("Couldn't save the servers: {error}");
        }
        *self.lines.lock().unwrap_or_else(PoisonError::into_inner) = lines;
        Ok(())
    }
}

fn lines(text: &str) -> Vec<String> {
    text.lines().map(str::trim).filter(|line| !line.is_empty()).map(str::to_owned).collect()
}
