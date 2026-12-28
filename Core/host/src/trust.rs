//! Which devices may connect, and pairing with the ones that may not yet. The pairing window and the password checks
//! keep the core's rules, `PairingGate`.
//!
//! A device that gave the host's login password once connects at once. Any other is turned away before anything is
//! asked, unless the person at the host opened the pairing window, and even then it has to show it can see the host's
//! screen, by typing the code the host shows, before it is asked (section 6). Windows and Android have no iCloud
//! account to trust a phone by, so no device is trusted without pairing.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use pinnace_protocol::codec::{AuthenticationFailure, ClientInfo, UnlockFailure};
use pinnace_protocol::trust::{CodeAttempt, LoginPassword, PairingGate, PairingWindow};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

const APPROVED_FILE: &str = "approved.json";

/// Where a host keeps its few small files, sealed to it as its platform allows.
pub trait Vault: Send + Sync {
    fn read(&self, name: &str) -> Option<Vec<u8>>;
    fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()>;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Approved {
    pub key: String,
    pub name: String,
    /// `DeviceKind`'s number.
    pub kind: u8,
    /// Seconds since 1970.
    pub added_at: u64,
    /// The name the person at the host gave it, shown in place of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_name: Option<String>,
}

impl Approved {
    /// Its name as the host shows it: the one given it here, else its own.
    pub fn shown_name(&self) -> &str {
        self.custom_name.as_deref().unwrap_or(&self.name)
    }
}

pub struct Trust {
    approved: Mutex<Vec<Approved>>,
    gate: Arc<PairingGate>,
    vault: Arc<dyn Vault>,
    /// Whether the pairing window is open: sessions end pairings still going when it closes, and the host advertises
    /// itself on the network only while it is open.
    open: watch::Sender<bool>,
}

impl Trust {
    /// The devices approved before, kept in `vault`, and the password `login` takes.
    pub fn load(vault: Arc<dyn Vault>, login: Arc<dyn LoginPassword>) -> Arc<Self> {
        let approved = vault.read(APPROVED_FILE).and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
        Arc::new(Trust {
            approved: Mutex::new(approved),
            gate: PairingGate::new(login),
            vault,
            open: watch::Sender::new(false),
        })
    }

    fn approved_list(&self) -> MutexGuard<'_, Vec<Approved>> {
        self.approved.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn is_approved(&self, key: &str) -> bool {
        self.approved_list().iter().any(|approved| approved.key == key)
    }

    pub fn approved(&self) -> Vec<Approved> {
        self.approved_list().clone()
    }

    /// Takes back a device's approval; it has to pair again the next time it connects.
    pub fn remove(&self, key: &str) -> bool {
        let mut approved = self.approved_list();
        let before = approved.len();
        approved.retain(|approved| approved.key != key);
        let removed = approved.len() != before;
        if removed {
            self.persist(&approved);
        }
        removed
    }

    /// Names the device `key` as the host shows it; an empty name or its own puts back its own.
    pub fn rename(&self, key: &str, name: &str) {
        let mut approved = self.approved_list();
        let Some(device) = approved.iter_mut().find(|approved| approved.key == key) else { return };
        let name = name.trim();
        device.custom_name = (!name.is_empty() && name != device.name).then(|| name.to_owned());
        self.persist(&approved);
    }

    pub fn subscribe_open(&self) -> watch::Receiver<bool> {
        self.open.subscribe()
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

    /// Checks `unlock`'s password for a device already let in; see `PairingGate::check_unlock`. Hands the password
    /// back once it is right, to be typed.
    pub async fn check_unlock(&self, key: &str, password: String) -> Result<String, UnlockFailure> {
        log::info!("Asked to unlock; checking the password");
        if let Some(failure) = self.gate.check_unlock(key.to_owned(), password.clone()).await {
            log::info!("Not unlocking: {failure:?}");
            return Err(failure);
        }
        log::info!("The password is right; unlocking");
        Ok(password)
    }

    /// A client asks to type a code; the host names it. Returns why not, or `None`.
    pub(crate) fn request_code(&self, client: &ClientInfo) -> Option<AuthenticationFailure> {
        self.gate.request_code(client.clone())
    }

    /// Starts connection `connection`'s attempt at the code showing now; see `PairingGate::begin_code_attempt`.
    pub(crate) fn begin_code_attempt(&self, connection: u64) -> CodeAttempt {
        let attempt = self.gate.begin_code_attempt(connection.to_string());
        self.tick();
        attempt
    }

    /// Ends an attempt that didn't pass, or was given up on. Returns whether no attempts are left; the window closed
    /// then.
    pub(crate) fn code_attempt_failed(&self, connection: u64) -> bool {
        let exhausted = self.gate.code_attempt_failed(connection.to_string());
        self.tick();
        exhausted
    }

    /// Ends an attempt that passed every round. Returns false if it is no longer the attempt running.
    pub(crate) fn code_attempt_passed(&self, connection: u64) -> bool {
        self.gate.code_attempt_passed(connection.to_string())
    }

    /// The device whose code passed went away without giving the password: the host shows the codes again.
    pub(crate) fn password_abandoned(&self) {
        self.gate.password_abandoned();
    }

    /// A device whose code passed in this window gives the login password. Returns why not, or `None` once it is let
    /// in for good; the window closed then, as the next device needs the person at the host to open it again.
    pub(crate) async fn admit(&self, key: &str, client: &ClientInfo, password: String) -> Option<AuthenticationFailure> {
        let failure = self.gate.check_password(password, true).await;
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
        self.persist(&approved);
        None
    }

    fn persist(&self, approved: &[Approved]) {
        let written = serde_json::to_vec(approved).map_err(std::io::Error::from).and_then(|bytes| {
            self.vault.write(APPROVED_FILE, &bytes)
        });
        if let Err(error) = written {
            log::error!("Couldn't save the approved devices: {error}");
        }
    }
}
