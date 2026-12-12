//! Reaching this PC from afar over Tailscale (section 11): the core's own userspace node, which takes no VPN slot,
//! signed in once in the browser and resumed at every start. What a phone on the same tailnet sends to its port 5988
//! reaches the listener like any other datagram, and is let in as on the network: a phone this PC knows connects, any
//! other pairs first.
//!
//! The node's keys and state are sealed to this user (`system::write_sealed`), as the paired devices are.

use std::sync::{Arc, Mutex};

use pinnace_core::tailnet::TailnetStatus;
use pinnace_ffi::{Listener, PinnaceError, Tailnet, TailnetLogin, tailnet_generate_machine_key};

use crate::system;

const STATE_FILE: &str = "tailnet.bin";
const MACHINE_FILE: &str = "tailnet-machine.bin";

/// Where Tailscale stands, for the panel.
#[derive(Clone, Debug)]
pub enum Phase {
    Off,
    /// The browser is open on the sign-in page.
    SigningIn,
    On(TailnetStatus),
    /// Signing in or connecting failed, as the core words it.
    Failed(String),
}

pub struct Access {
    phase: Mutex<Phase>,
    listener: Option<Arc<Listener>>,
    node: Mutex<Option<Arc<Tailnet>>>,
    login: Mutex<Option<Arc<TailnetLogin>>>,
    computer_name: String,
}

impl Access {
    /// Attaches to `listener`, when the host listens, and resumes the node signed in before, if any.
    pub fn start(listener: Option<Arc<Listener>>, computer_name: String) -> Arc<Self> {
        let access = Arc::new(Access {
            phase: Mutex::new(Phase::Off),
            listener,
            node: Mutex::default(),
            login: Mutex::default(),
            computer_name,
        });
        if let Some(state) = system::read_sealed(STATE_FILE).and_then(|bytes| String::from_utf8(bytes).ok()) {
            let resuming = Arc::clone(&access);
            tokio::spawn(async move {
                if let Err(error) = resuming.run(state).await {
                    log::warn!("Tailscale didn't resume: {error}");
                    // The node is gone from the tailnet, or its state doesn't read: it is signed out.
                    if matches!(error, PinnaceError::Tailnet { .. }) {
                        let _ = std::fs::remove_file(system::data_dir().join(STATE_FILE));
                    }
                    resuming.set(Phase::Failed(error.to_string()));
                }
            });
        }
        access
    }

    pub fn phase(&self) -> Phase {
        self.phase.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }

    fn set(&self, phase: Phase) {
        *self.phase.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = phase;
    }

    /// Signs in to Tailscale in the browser, then starts the node. Does nothing while a sign-in is under way.
    pub fn sign_in(self: &Arc<Self>) {
        if matches!(self.phase(), Phase::SigningIn) {
            return;
        }
        self.set(Phase::SigningIn);
        let access = Arc::clone(self);
        tokio::spawn(async move {
            let signed_in = async {
                let login = TailnetLogin::start(None, access.computer_name.clone(), machine_key()).await?;
                *access.login.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::clone(&login));
                open_in_browser(&login.auth_url());
                let state = login.wait_authorized().await;
                access.login.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take();
                let state = state?;
                if let Err(error) = system::write_sealed(STATE_FILE, state.as_bytes()) {
                    log::error!("Couldn't save the Tailscale sign-in: {error}");
                }
                access.run(state).await
            }
            .await;
            match signed_in {
                Ok(()) => {}
                Err(PinnaceError::Closed) => access.set(Phase::Off),
                Err(error) => {
                    log::warn!("Tailscale sign-in failed: {error}");
                    access.set(Phase::Failed(error.to_string()));
                }
            }
        });
    }

    /// Stops a sign-in under way, or signs the node out of the tailnet and forgets it.
    pub fn sign_out(self: &Arc<Self>) {
        if let Some(login) = self.login.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take() {
            login.cancel();
        }
        let _ = std::fs::remove_file(system::data_dir().join(STATE_FILE));
        let node = self.node.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take();
        self.set(Phase::Off);
        if let Some(node) = node {
            tokio::spawn(async move {
                node.logout().await;
                node.close();
            });
            log::info!("Signed out of Tailscale");
        }
    }

    /// Starts the node from `state`, attaches it to the listener and follows its status until it closes, saving the
    /// state again whenever it changes.
    async fn run(self: &Arc<Self>, state: String) -> Result<(), PinnaceError> {
        let node = Tailnet::resume(state.clone()).await?;
        if let Some(previous) =
            self.node.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).replace(Arc::clone(&node))
        {
            previous.close();
        }
        if let Some(listener) = &self.listener {
            node.attach_listener(Arc::clone(listener));
        }
        self.set(Phase::On(node.status()));
        log::info!("On Tailscale as {}", node.status().ipv4);
        let mut saved = state;
        while let Some(status) = node.next_status().await {
            let current = self.node.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
            if !current.is_some_and(|current| Arc::ptr_eq(&current, &node)) {
                break;
            }
            self.set(Phase::On(status));
            let snapshot = node.state_json();
            if !snapshot.is_empty() && snapshot != saved {
                if let Err(error) = system::write_sealed(STATE_FILE, snapshot.as_bytes()) {
                    log::error!("Couldn't save the Tailscale node: {error}");
                }
                saved = snapshot;
            }
        }
        Ok(())
    }
}

/// This PC's machine key on the tailnet, made the first time.
fn machine_key() -> String {
    let saved = system::read_sealed(MACHINE_FILE).and_then(|bytes| String::from_utf8(bytes).ok());
    if let Some(key) = saved.filter(|key| !key.is_empty()) {
        return key;
    }
    let key = tailnet_generate_machine_key();
    if let Err(error) = system::write_sealed(MACHINE_FILE, key.as_bytes()) {
        log::error!("Couldn't save the Tailscale machine key: {error}");
    }
    key
}

/// Opens the sign-in page in the person's browser. Only an https address is opened, whatever the control server sent.
fn open_in_browser(url: &str) {
    if !url.starts_with("https://") {
        log::warn!("Tailscale gave no sign-in page to open");
        return;
    }
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{HSTRING, w};
    let url = HSTRING::from(url);
    // SAFETY: the strings outlive the call.
    unsafe {
        ShellExecuteW(None, w!("open"), &url, None, None, SW_SHOWNORMAL);
    }
}
