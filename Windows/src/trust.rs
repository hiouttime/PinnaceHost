//! Which phones may connect, and pairing with the ones that may not yet: the Mac host's `DeviceTrust`, for a PC. The
//! pairing window and the password checks keep the core's rules, `PairingGate`.
//!
//! A phone that gave this PC's login password once connects at once. Any other is turned away before anything is
//! asked, unless the person at the PC opened the pairing window, and even then it has to show it can see the PC's
//! screen, by typing the code the PC shows, before it is asked (section 6). There is no iCloud account on a PC, so no
//! phone is trusted without pairing.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use pinnace_ffi::codec::{AuthenticationFailure, ClientInfo, DeviceKind, UnlockFailure};
use pinnace_ffi::trust::{CodeAttempt, LoginPassword, PairingGate, PairingWindow};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::system;

const APPROVED_FILE: &str = "approved.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Approved {
    pub key: String,
    pub name: String,
    /// `DeviceKind`'s number.
    pub kind: u8,
    /// Seconds since 1970.
    pub added_at: u64,
    /// The name the person at the PC gave it, shown in place of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_name: Option<String>,
}

impl Approved {
    /// Its name as the PC shows it: the one given it here, else its own.
    pub fn shown_name(&self) -> &str {
        self.custom_name.as_deref().unwrap_or(&self.name)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    /// Gave the password before: it connects at once.
    Approved,
    /// Has to pair first.
    Unknown,
}

pub struct Trust {
    approved: Mutex<Vec<Approved>>,
    gate: Arc<PairingGate>,
    /// Whether approvals are saved; tests keep theirs in memory.
    persists: bool,
    /// Whether the pairing window is open: sessions end pairings still going when it closes, and the PC advertises
    /// itself on the network only while it is open.
    open: watch::Sender<bool>,
}

/// The Windows account's password check, or a stand-in in tests, run off the async threads as it blocks.
struct AccountPassword(fn(&str) -> bool);

#[async_trait::async_trait]
impl LoginPassword for AccountPassword {
    async fn is_right(&self, password: String) -> bool {
        let check = self.0;
        tokio::task::spawn_blocking(move || check(&password)).await.unwrap_or(false)
    }
}

impl Trust {
    /// The devices approved before, taking the password `password_check` takes: the Windows account's, or a test run's.
    pub fn load(password_check: fn(&str) -> bool) -> Arc<Self> {
        let approved = system::read_sealed(APPROVED_FILE)
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self::new(approved, password_check, true)
    }

    /// Trust that keeps nothing on disk and takes the password `password_check` takes.
    #[cfg(test)]
    pub fn in_memory(password_check: fn(&str) -> bool) -> Arc<Self> {
        Self::new(vec![], password_check, false)
    }

    fn new(approved: Vec<Approved>, password_check: fn(&str) -> bool, persists: bool) -> Arc<Self> {
        Arc::new(Trust {
            approved: Mutex::new(approved),
            gate: PairingGate::new(Arc::new(AccountPassword(password_check))),
            persists,
            open: watch::Sender::new(false),
        })
    }

    fn approved_list(&self) -> MutexGuard<'_, Vec<Approved>> {
        self.approved.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn standing(&self, key: &str) -> Standing {
        if self.approved_list().iter().any(|approved| approved.key == key) {
            return Standing::Approved;
        }
        Standing::Unknown
    }

    pub fn approved(&self) -> Vec<Approved> {
        self.approved_list().clone()
    }

    /// Takes back a phone's approval; it has to pair again the next time it connects.
    pub fn remove(&self, key: &str) -> bool {
        let mut approved = self.approved_list();
        let before = approved.len();
        approved.retain(|approved| approved.key != key && !approved.key.starts_with(key));
        let removed = approved.len() != before;
        if removed && self.persists {
            persist(&approved);
        }
        removed
    }

    /// Names the device `key` as the PC shows it; an empty name or its own puts back its own.
    pub fn rename(&self, key: &str, name: &str) {
        let mut approved = self.approved_list();
        let Some(device) = approved.iter_mut().find(|approved| approved.key == key) else { return };
        let name = name.trim();
        device.custom_name = (!name.is_empty() && name != device.name).then(|| name.to_owned());
        if self.persists {
            persist(&approved);
        }
    }

    pub fn subscribe_open(&self) -> watch::Receiver<bool> {
        self.open.subscribe()
    }

    pub fn is_pairing_open(&self) -> bool {
        self.gate.window().is_some()
    }

    /// The pairing window while it is open.
    pub fn window(&self) -> Option<PairingWindow> {
        self.gate.window()
    }

    /// Tells sessions and the advertisement whether the window is open, when that changed. Called after everything
    /// that may close it, and every second, which is when one closes at its end.
    pub fn tick(&self) {
        let open = self.gate.window().is_some();
        self.open.send_if_modified(|was| std::mem::replace(was, open) != open);
    }

    pub fn open_pairing_window(&self) {
        self.gate.open();
        self.tick();
    }

    pub fn close_pairing_window(&self) {
        self.gate.close();
        self.tick();
    }

    /// A client asks to type a code; the console names it. Returns why not, or `None`.
    pub fn request_code(&self, client: &ClientInfo) -> Option<AuthenticationFailure> {
        self.gate.request_code(client.clone())
    }

    /// Starts connection `connection`'s attempt at the code showing now; see `PairingGate::begin_code_attempt`.
    pub fn begin_code_attempt(&self, connection: u64) -> CodeAttempt {
        let attempt = self.gate.begin_code_attempt(connection.to_string());
        self.tick();
        attempt
    }

    /// Ends an attempt that didn't pass, or was given up on. Returns whether no attempts are left; the window closed
    /// then.
    pub fn code_attempt_failed(&self, connection: u64) -> bool {
        let exhausted = self.gate.code_attempt_failed(connection.to_string());
        self.tick();
        exhausted
    }

    /// Ends an attempt that passed every round. Returns false if it is no longer the attempt running.
    pub fn code_attempt_passed(&self, connection: u64) -> bool {
        self.gate.code_attempt_passed(connection.to_string())
    }

    /// The phone whose code passed went away without giving the password: the console shows the codes again.
    pub fn password_abandoned(&self) {
        self.gate.password_abandoned();
    }

    /// A phone whose code passed in this window gives the login password. Returns why not, or `None` once it is let in
    /// for good; the window closed then, as the next phone needs the person at the PC to open it again.
    pub async fn admit(&self, key: &str, client: &ClientInfo, password: String, paired: bool) -> Option<AuthenticationFailure> {
        // Only a phone on the owner's account is asked without pairing, and a PC has no such account.
        if !paired {
            return Some(AuthenticationFailure::Denied);
        }
        let failure = self.gate.check_password(password, paired).await;
        self.tick();
        if failure.is_some() {
            return failure;
        }
        let mut approved = self.approved_list();
        approved.retain(|approved| approved.key != key);
        approved.push(Approved {
            key: key.to_owned(),
            name: client.name.clone(),
            kind: client.kind as u8,
            added_at: SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs()),
            custom_name: None,
        });
        if self.persists {
            persist(&approved);
        }
        None
    }

    /// Checks `unlock`'s password for a phone already let in; see `PairingGate::check_unlock`. Hands the password back
    /// once it is right, to be typed.
    pub async fn check_unlock(&self, key: &str, password: String) -> Result<String, UnlockFailure> {
        match self.gate.check_unlock(key.to_owned(), password.clone()).await {
            Some(failure) => Err(failure),
            None => Ok(password),
        }
    }
}

fn persist(approved: &[Approved]) {
    let written = serde_json::to_vec(approved).map_err(anyhow::Error::from).and_then(|bytes| {
        system::write_sealed(APPROVED_FILE, &bytes)
    });
    if let Err(error) = written {
        log::error!("Couldn't save the approved phones: {error}");
    }
}

/// How a device kind reads in the console.
pub fn kind_name(kind: u8) -> &'static str {
    match kind {
        k if k == DeviceKind::Iphone as u8 => "iPhone",
        k if k == DeviceKind::Ipad as u8 => "iPad",
        k if k == DeviceKind::Duo as u8 => "Duo",
        k if k == DeviceKind::Android as u8 => "Android",
        k if k == DeviceKind::Harmony as u8 => "HarmonyOS",
        k if k == DeviceKind::Mac as u8 => "Mac",
        k if k == DeviceKind::Pc as u8 => "PC",
        _ => "device",
    }
}
