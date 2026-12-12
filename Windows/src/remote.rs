//! Reaching this PC from afar through the person's own Cloudflare account (section 11), as the Mac host's remote
//! access: signed in once in the browser, which makes the mailbox (a D1 database) and a TURN key there, then a loop
//! that lists this PC in the mailbox and answers the phones asking to connect through it. All of it is the core's
//! (`pinnace_core::cloudflare`); this is the panel's side of it.
//!
//! The sign-in's tokens and what it made in the account are sealed to this user (`system::write_sealed`), as the paired
//! devices are. A build without a Cloudflare OAuth client of its own, as an open-source one, has no remote access.

use std::sync::{Arc, Mutex};

use pinnace_core::cloudflare::{
    AccountHost, Error, Listing, OAuth, Remote, RemoteAccount, RemoteEvent, Responder, Session, Tokens,
};
use pinnace_ffi::Listener;
use tokio::task::JoinHandle;

use crate::hub::Hub;
use crate::i18n::{T, t, tf};
use crate::system;

const TOKENS_FILE: &str = "cloudflare-tokens.bin";
const ACCOUNT_FILE: &str = "cloudflare-account.bin";
/// How this PC's TURN key is named in the account, beside the Mac's "Pinnace Mac …".
const KIND: &str = "PC";

/// Where remote access stands, for the panel.
#[derive(Clone, Debug)]
pub enum Phase {
    Off,
    /// Showing what turning it on makes in the account, for the person to agree to.
    Confirming,
    /// The browser is open on Cloudflare's sign-in page.
    SigningIn,
    SettingUp,
    /// On, in the account of this name.
    On(String),
    TurningOff,
}

struct State {
    phase: Phase,
    /// What went wrong last, in the panel's words.
    failure: Option<String>,
    session: Option<Arc<Session>>,
    account: Option<RemoteAccount>,
    work: Option<JoinHandle<()>>,
    polling: Option<JoinHandle<()>>,
}

pub struct Access {
    oauth: OAuth,
    device_key: String,
    computer_name: String,
    hub: Arc<Hub>,
    responder: Arc<Responder>,
    state: Mutex<State>,
}

impl Access {
    /// Nil when this build has no Cloudflare OAuth client, or the host doesn't listen; otherwise resumes the sign-in
    /// made before, if any.
    pub fn start(
        listener: Option<&Arc<Listener>>,
        device_key: String,
        computer_name: String,
        hub: Arc<Hub>,
    ) -> Option<Arc<Self>> {
        let client_id = client_id()?;
        let listener = listener?;
        let access = Arc::new(Access {
            oauth: OAuth::new(client_id),
            device_key,
            computer_name,
            hub,
            responder: Responder::new(listener.answerer()),
            state: Mutex::new(State {
                phase: Phase::Off,
                failure: None,
                session: None,
                account: None,
                work: None,
                polling: None,
            }),
        });
        let tokens = system::read_sealed(TOKENS_FILE).and_then(|bytes| serde_json::from_slice::<Tokens>(&bytes).ok());
        let account =
            system::read_sealed(ACCOUNT_FILE).and_then(|bytes| serde_json::from_slice::<RemoteAccount>(&bytes).ok());
        if let (Some(tokens), Some(account)) = (tokens, account) {
            let session = access.make_session(tokens);
            access.run(account, session);
        }
        Some(access)
    }

    pub fn phase(&self) -> Phase {
        self.lock().phase.clone()
    }

    pub fn failure(&self) -> Option<String> {
        self.lock().failure.clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn set(&self, phase: Phase) {
        self.lock().phase = phase;
    }

    fn fail(&self, failure: String) {
        self.lock().failure = Some(failure);
    }

    /// Shows what turning it on makes in the account.
    pub fn confirm(&self) {
        let mut state = self.lock();
        if matches!(state.phase, Phase::Off) {
            state.failure = None;
            state.phase = Phase::Confirming;
        }
    }

    /// Goes back from the confirmation, or stops a sign-in under way.
    pub fn cancel(&self) {
        let mut state = self.lock();
        if matches!(state.phase, Phase::Confirming | Phase::SigningIn) {
            if let Some(work) = state.work.take() {
                work.abort();
            }
            state.phase = Phase::Off;
        }
    }

    /// Signs in in the browser, then finds or makes the mailbox and this PC's TURN key, and starts answering.
    pub fn turn_on(self: &Arc<Self>) {
        let mut state = self.lock();
        if !matches!(state.phase, Phase::Off | Phase::Confirming) {
            return;
        }
        state.phase = Phase::SigningIn;
        state.failure = None;
        let access = Arc::clone(self);
        state.work = Some(pinnace_ffi::spawn(async move {
            let turned_on = async {
                let tokens = access.oauth.sign_in(open_in_browser).await?;
                access.set(Phase::SettingUp);
                save(TOKENS_FILE, &tokens);
                let session = access.make_session(tokens);
                let name = RemoteAccount::turn_key_name(KIND, &access.device_key);
                let account = RemoteAccount::set_up(&session.api().await?, &name).await?;
                save(ACCOUNT_FILE, &account);
                log::info!("Remote access on in account {}, database {}", account.account.id, account.database.uuid);
                Ok::<_, Error>((account, session))
            }
            .await;
            access.lock().work = None;
            match turned_on {
                Ok((account, session)) => access.run(account, session),
                Err(error) => {
                    log::warn!("Turning remote access on failed: {error}");
                    access.forget();
                    access.fail(tf(T::RemoteTurnOnFailed, describe(&error)));
                    access.set(Phase::Off);
                }
            }
        }));
    }

    /// Takes this PC's TURN key and its listing out of the account, and the mailbox too when `deleting_database`,
    /// then signs out.
    pub fn turn_off(self: &Arc<Self>, deleting_database: bool) {
        let mut state = self.lock();
        let (Phase::On(_), Some(session), Some(account)) = (&state.phase, state.session.clone(), state.account.clone())
        else {
            return;
        };
        if let Some(polling) = state.polling.take() {
            polling.abort();
        }
        state.phase = Phase::TurningOff;
        state.failure = None;
        let access = Arc::clone(self);
        state.work = Some(pinnace_ffi::spawn(async move {
            let torn_down =
                async { account.tear_down(&session.api().await?, &access.device_key, deleting_database).await }.await;
            if let Err(error) = torn_down {
                log::warn!("Taking remote access out of the account failed: {error}");
                access.fail(tf(T::RemoteTeardownFailed, describe(&error)));
            }
            session.revoke().await;
            access.forget();
            access.lock().work = None;
            access.set(Phase::Off);
            log::info!("Remote access off");
        }));
    }

    fn make_session(&self, tokens: Tokens) -> Arc<Session> {
        let session = Arc::new(Session::new(self.oauth.clone(), tokens, |tokens| save(TOKENS_FILE, tokens)));
        self.lock().session = Some(Arc::clone(&session));
        session
    }

    /// Answers the phones asking through the mailbox until the sign-in expires.
    fn run(self: &Arc<Self>, account: RemoteAccount, session: Arc<Session>) {
        let name = account.account.name.clone();
        self.lock().account = Some(account.clone());
        let access = Arc::clone(self);
        let listing: Listing = {
            let (key, computer_name) = (self.device_key.clone(), self.computer_name.clone());
            Arc::new(move || AccountHost { key: key.clone(), name: computer_name.clone(), addresses: addresses() })
        };
        let polling = pinnace_ffi::spawn(async move {
            let hub = Arc::clone(&access.hub);
            let reporting = Arc::clone(&access);
            let expired = Remote::run(
                account,
                session,
                Arc::clone(&access.responder),
                listing,
                move || hub.in_session(),
                move |event| match event {
                    RemoteEvent::Listed | RemoteEvent::Polled => reporting.lock().failure = None,
                    RemoteEvent::Failed(error) => {
                        log::warn!("Checking the mailbox failed: {error}");
                        reporting.fail(tf(T::RemoteCheckFailed, describe(&error)));
                    }
                },
            )
            .await;
            log::warn!("Remote access stopped: {expired}");
            access.lock().polling = None;
            access.forget();
            access.fail(describe(&expired));
            access.set(Phase::Off);
        });
        let mut state = self.lock();
        state.phase = Phase::On(name);
        if let Some(previous) = state.polling.replace(polling) {
            previous.abort();
        }
    }

    /// Forgets the sign-in, here and on disk.
    fn forget(&self) {
        let mut state = self.lock();
        state.session = None;
        state.account = None;
        if let Some(polling) = state.polling.take() {
            polling.abort();
        }
        drop(state);
        self.responder.set_relay_servers(Vec::new());
        for file in [TOKENS_FILE, ACCOUNT_FILE] {
            let _ = std::fs::remove_file(system::data_dir().join(file));
        }
    }
}

/// The build's Cloudflare OAuth client: `PINNACE_CLOUDFLARE_CLIENT_ID` when it was built, or else when it runs.
fn client_id() -> Option<String> {
    option_env!("PINNACE_CLOUDFLARE_CLIENT_ID")
        .map(str::to_owned)
        .or_else(|| std::env::var("PINNACE_CLOUDFLARE_CLIENT_ID").ok())
        .map(|id| id.trim().to_owned())
        .filter(|id| !id.is_empty())
}

/// Where phones on this PC's own network reach it: three of its IPv4 addresses at most, as a phone keeps.
fn addresses() -> Vec<String> {
    let mut found = crate::ui::addresses();
    found.truncate(3);
    found
}

fn save(file: &str, value: &impl serde::Serialize) {
    let saved =
        serde_json::to_vec(value).map_err(anyhow::Error::from).and_then(|bytes| system::write_sealed(file, &bytes));
    if let Err(error) = saved {
        log::error!("Couldn't save {file}: {error}");
    }
}

/// `error` in the panel's words.
fn describe(error: &Error) -> String {
    match error {
        Error::Denied(reason) => tf(T::CloudflareDenied, reason),
        Error::Malformed(detail) => tf(T::CloudflareMalformed, detail),
        Error::NoRefreshToken => t(T::CloudflareNoRefreshToken).to_owned(),
        Error::SignInExpired(reason) => tf(T::CloudflareSignInExpired, reason),
        Error::NoAccount => t(T::CloudflareNoAccount).to_owned(),
        Error::Network(detail) => tf(T::CloudflareUnreachable, detail),
    }
}

/// Opens the sign-in page in the person's browser. Only an https address is opened.
fn open_in_browser(url: &str) {
    if !url.starts_with("https://") {
        log::warn!("No Cloudflare sign-in page to open");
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
