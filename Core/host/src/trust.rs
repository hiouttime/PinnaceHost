//! Which devices may connect, and pairing with the ones that may not yet. The pairing window and the password checks
//! keep the core's rules, `PairingGate`.
//!
//! A device that gave the host's login password once connects at once. Any other is turned away before anything is
//! asked, unless the person at the host opened the pairing window, and even then it has to show it can see the host's
//! screen, by typing the code the host shows, before it is asked (section 6). One on the owner's account, as one that
//! came over the owner's own Tailnet, is asked for the password without either.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use pinnace_protocol::codec::{AuthenticationFailure, ClientInfo, DeviceKind, UnlockFailure};
use pinnace_protocol::trust::{CodeAttempt, LoginPassword, PairingGate, PairingWindow};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

const APPROVED_FILE: &str = "approved.json";

/// Where a host keeps its few small files, sealed to it as its platform allows.
pub trait Vault: Send + Sync {
    fn read(&self, name: &str) -> Option<Vec<u8>>;
    fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()>;
}

/// What the owner signs both the host and a device in to, which then reaches the host from anywhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Service {
    Tailscale,
    Cloudflare,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Approved {
    pub key: String,
    pub name: String,
    pub kind: DeviceKind,
    /// Seconds since 1970.
    pub added_at: u64,
    /// The name the person at the host gave it, shown in place of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_name: Option<String>,
    /// What it was seen signed in to, as it came over it or asked to connect through it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub services: Vec<Service>,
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
    /// The pairing window as it was last looked at: sessions end pairings still going when it closes, and the host
    /// advertises itself on the network only while it is open.
    window: watch::Sender<Option<PairingWindow>>,
    /// The device whose password is being checked: one at a time.
    checking: Mutex<Option<ClientInfo>>,
    /// Tells that the approved devices, or whose password is being checked, changed.
    changes: watch::Sender<()>,
}

impl Trust {
    /// The devices approved before, kept in `vault`, and the password `login` takes.
    pub fn load(vault: Arc<dyn Vault>, login: Arc<dyn LoginPassword>) -> Arc<Self> {
        let approved = vault.read(APPROVED_FILE).and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
        Arc::new(Trust {
            approved: Mutex::new(approved),
            gate: PairingGate::new(login),
            vault,
            window: watch::Sender::new(None),
            checking: Mutex::default(),
            changes: watch::Sender::new(()),
        })
    }

    fn approved_list(&self) -> MutexGuard<'_, Vec<Approved>> {
        self.approved.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn is_approved(&self, key: &str) -> bool {
        self.approved_list().iter().any(|approved| approved.key == key)
    }

    /// The name of the device with `key` as the host shows it, empty when it knows none.
    pub fn shown_name(&self, key: &str) -> String {
        let approved = self.approved_list();
        approved.iter().find(|approved| approved.key == key).map_or_else(String::new, |device| device.shown_name().to_owned())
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

    /// The device `key` came by `service`. Only an approved device's are kept.
    pub fn seen_on(&self, key: &str, service: Service) {
        let mut approved = self.approved_list();
        let Some(device) = approved.iter_mut().find(|approved| approved.key == key) else { return };
        if device.services.contains(&service) {
            return;
        }
        device.services.push(service);
        self.persist(&approved);
    }

    /// Follows the pairing window, `None` while it is closed, as `serve` keeps it looked at.
    pub fn subscribe_window(&self) -> watch::Receiver<Option<PairingWindow>> {
        self.window.subscribe()
    }

    /// Hears when the approved devices, or whose password is being checked, changed.
    pub fn subscribe_devices(&self) -> watch::Receiver<()> {
        self.changes.subscribe()
    }

    /// The device whose password is being checked now.
    pub fn checking(&self) -> Option<ClientInfo> {
        self.checking.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn set_checking(&self, client: Option<ClientInfo>) {
        *self.checking.lock().unwrap_or_else(PoisonError::into_inner) = client;
        self.changes.send_replace(());
    }

    /// The pairing window while it is open.
    pub fn window(&self) -> Option<PairingWindow> {
        self.gate.window()
    }

    /// Looks at the window again, telling whoever follows it what changed. Called after everything that may change it,
    /// and every second, which is when a code or the window runs out.
    pub(crate) fn look(&self) {
        let window = self.gate.window();
        self.window.send_if_modified(|was| {
            let changed = *was != window;
            *was = window;
            changed
        });
    }

    pub fn open_pairing_window(&self) {
        self.gate.open();
        self.look();
    }

    pub fn close_pairing_window(&self) {
        self.gate.close();
        self.look();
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
        let failure = self.gate.request_code(client.clone());
        self.look();
        failure
    }

    /// Starts connection `connection`'s attempt at the code showing now; see `PairingGate::begin_code_attempt`.
    pub(crate) fn begin_code_attempt(&self, connection: u64) -> CodeAttempt {
        let attempt = self.gate.begin_code_attempt(connection.to_string());
        self.look();
        attempt
    }

    /// Ends an attempt that didn't pass, or was given up on. Returns whether no attempts are left; the window closed
    /// then.
    pub(crate) fn code_attempt_failed(&self, connection: u64) -> bool {
        let exhausted = self.gate.code_attempt_failed(connection.to_string());
        self.look();
        exhausted
    }

    /// Ends an attempt that passed every round. Returns false if it is no longer the attempt running.
    pub(crate) fn code_attempt_passed(&self, connection: u64) -> bool {
        let passed = self.gate.code_attempt_passed(connection.to_string());
        self.look();
        passed
    }

    /// The device whose code passed went away without giving the password: the host shows the codes again.
    pub(crate) fn password_abandoned(&self) {
        self.gate.password_abandoned();
        self.look();
    }

    /// A device gives the login password: when `paired`, one whose code passed in this window, else one on the owner's
    /// account. Returns why not, or `None` once it is let in for good; the window closed then, as the next device needs
    /// the person at the host to open it again.
    pub(crate) async fn admit(
        &self,
        key: &str,
        client: &ClientInfo,
        password: String,
        paired: bool,
    ) -> Option<AuthenticationFailure> {
        self.set_checking(Some(client.clone()));
        let failure = self.gate.check_password(password, paired).await;
        self.set_checking(None);
        self.look();
        if failure.is_some() {
            return failure;
        }
        let mut approved = self.approved_list();
        approved.retain(|approved| approved.key != key);
        approved.push(Approved {
            key: key.to_owned(),
            name: client.name.clone(),
            kind: client.kind,
            added_at: SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs()),
            custom_name: None,
            services: Vec::new(),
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
        self.changes.send_replace(());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Memory(Mutex<Option<Vec<u8>>>);

    impl Vault for Memory {
        fn read(&self, _: &str) -> Option<Vec<u8>> {
            self.0.lock().unwrap().clone()
        }

        fn write(&self, _: &str, bytes: &[u8]) -> std::io::Result<()> {
            *self.0.lock().unwrap() = Some(bytes.to_vec());
            Ok(())
        }
    }

    struct AnyPassword;

    #[async_trait::async_trait]
    impl LoginPassword for AnyPassword {
        async fn is_right(&self, _: String) -> bool {
            true
        }
    }

    #[tokio::test]
    async fn an_approved_device_keeps_what_it_was_seen_on() {
        let vault = Arc::new(Memory::default());
        let trust = Trust::load(vault.clone(), Arc::new(AnyPassword));
        trust.seen_on("phone", Service::Cloudflare);
        let phone = ClientInfo { name: "Phone".into(), kind: DeviceKind::Iphone };
        assert_eq!(trust.admit("phone", &phone, "password".into(), false).await, None);
        assert!(trust.approved()[0].services.is_empty(), "nothing is kept of a device not approved yet");
        for service in [Service::Cloudflare, Service::Tailscale, Service::Cloudflare] {
            trust.seen_on("phone", service);
        }
        let again = Trust::load(vault, Arc::new(AnyPassword));
        assert_eq!(again.approved()[0].services, [Service::Cloudflare, Service::Tailscale]);
    }
}
