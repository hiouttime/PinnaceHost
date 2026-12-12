//! Which phones may connect, and pairing with the ones that may not yet: the Mac host's `DeviceTrust`,
//! `PairingLimiter` and `Pairing.CodeSchedule`, for a PC.
//!
//! A phone that gave this PC's login password once connects at once. Any other is turned away before anything is
//! asked, unless the person at the PC opened the pairing window, and even then it has to show it can see the PC's
//! screen, by typing the code the PC shows, before it is asked (section 6). There is no iCloud account on a PC, so no
//! phone is trusted without pairing.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use pinnace_ffi::codec::{AuthenticationFailure, ClientInfo, DeviceKind, UnlockFailure, pairing_code};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::system;

/// How long the pairing window stays open.
pub const PAIRING_WINDOW: Duration = Duration::from_secs(120);
/// How long the window stays open at least after a code passed, or a wrong password, for typing the password.
const PASSWORD_TIME: Duration = Duration::from_secs(60);
/// The longest a phone that gave a wrong password is kept waiting to try again; past it, it is turned away.
const LONGEST_PASSWORD_WAIT: Duration = Duration::from_secs(60);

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodeAttempt {
    /// Check the phone against `code`, a bit at a time.
    Check(String),
    /// Another attempt is running, or one began less than a second ago.
    TooSoon,
    Closed,
    /// The window's attempts ran out, and it closed.
    Exhausted,
}

/// Which code the PC shows when, and which attempts may check one, for one pairing window. A code shows for
/// `INTERVAL`, like an authenticator app's, and an attempt is checked against the code showing when it starts.
/// Attempts start at most once every `MINIMUM_GAP`, one at a time, and after `MAX_FAILURES` failed ones no code may be
/// tried in this window. Every attempt uses its code up, passed, wrong or abandoned, so no code is checked twice.
pub struct CodeSchedule {
    secret: Vec<u8>,
    index: u64,
    shown_at: Instant,
    last_start: Option<Instant>,
    running: Option<(u64, Instant)>,
    failures: u32,
}

#[derive(Debug, PartialEq, Eq)]
enum Start {
    Check(String),
    TooSoon,
    Exhausted,
}

impl CodeSchedule {
    pub const INTERVAL: Duration = Duration::from_secs(30);
    const MINIMUM_GAP: Duration = Duration::from_secs(1);
    pub const MAX_FAILURES: u32 = 5;
    /// How long an attempt may take; one still running by then counts as failed when the next one asks.
    const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(15);

    fn new(secret: Vec<u8>, now: Instant) -> Self {
        CodeSchedule { secret, index: 0, shown_at: now, last_start: None, running: None, failures: 0 }
    }

    /// The code showing at `now`, and until when.
    pub fn current(&self, now: Instant) -> (String, Instant) {
        let (index, shown_at) = self.advanced(now);
        (pairing_code(self.secret.clone(), index), shown_at + Self::INTERVAL)
    }

    fn begin(&mut self, owner: u64, now: Instant) -> Start {
        self.advance(now);
        if let Some((running, started)) = self.running {
            if now.duration_since(started) >= Self::ATTEMPT_TIMEOUT {
                self.fail(running, now);
            }
        }
        if self.failures >= Self::MAX_FAILURES {
            return Start::Exhausted;
        }
        if self.running.is_some() {
            return Start::TooSoon;
        }
        if self.last_start.is_some_and(|last| now.duration_since(last) < Self::MINIMUM_GAP) {
            return Start::TooSoon;
        }
        self.last_start = Some(now);
        self.running = Some((owner, now));
        Start::Check(pairing_code(self.secret.clone(), self.index))
    }

    /// Ends `owner`'s attempt as failed and moves to a new code. Returns whether no more attempts are allowed.
    fn fail(&mut self, owner: u64, now: Instant) -> bool {
        if self.running.map(|(running, _)| running) != Some(owner) {
            return self.failures >= Self::MAX_FAILURES;
        }
        self.running = None;
        self.failures += 1;
        self.use_up(now);
        self.failures >= Self::MAX_FAILURES
    }

    fn succeed(&mut self, owner: u64, now: Instant) {
        if self.is_running(owner) {
            self.running = None;
            self.use_up(now);
        }
    }

    fn is_running(&self, owner: u64) -> bool {
        self.running.map(|(running, _)| running) == Some(owner)
    }

    fn use_up(&mut self, now: Instant) {
        self.advance(now);
        self.index += 1;
        self.shown_at = now;
    }

    fn advance(&mut self, now: Instant) {
        (self.index, self.shown_at) = self.advanced(now);
    }

    fn advanced(&self, now: Instant) -> (u64, Instant) {
        let elapsed = now.saturating_duration_since(self.shown_at);
        if elapsed < Self::INTERVAL {
            return (self.index, self.shown_at);
        }
        let steps = (elapsed.as_secs_f64() / Self::INTERVAL.as_secs_f64()).floor() as u64;
        (self.index + steps, self.shown_at + Self::INTERVAL * steps as u32)
    }
}

/// One opening of the pairing window.
pub struct PairingWindow {
    pub end: Instant,
    pub codes: CodeSchedule,
    /// The client that last asked for a code.
    pub typing_client: Option<String>,
    /// A code passed, and its client is being asked for the password.
    pub code_passed: bool,
}

/// Keeps phones that aren't let in from wearing down this PC's login password. Only a password from a phone that
/// typed the code reaches the system's check, and after `MAX_WRONG_PASSWORDS` wrong ones in a row, from all phones
/// together, none until the host is relaunched (section 6). Each wrong one also makes its phone and its address wait
/// before they may give another.
#[derive(Default)]
struct Limiter {
    checking: bool,
    strikes: HashMap<String, (u32, Instant)>,
    wrong_in_a_row: usize,
}

impl Limiter {
    const MAX_WRONG_PASSWORDS: usize = 3;

    fn ids(key: &str, source: &str) -> [String; 2] {
        [format!("key:{key}"), format!("source:{source}")]
    }

    fn may_ask(&self, key: &str, source: &str, now: Instant) -> bool {
        self.may_check_password() && self.wait_left(key, source, now).is_zero()
    }

    fn wait_left(&self, key: &str, source: &str, now: Instant) -> Duration {
        Self::ids(key, source)
            .iter()
            .filter_map(|id| self.strikes.get(id))
            .map(|(count, last)| Self::wait(*count).saturating_sub(now.saturating_duration_since(*last)))
            .max()
            .unwrap_or(Duration::ZERO)
    }

    fn may_check_password(&self) -> bool {
        self.wrong_in_a_row < Self::MAX_WRONG_PASSWORDS
    }

    fn failed(&mut self, key: &str, source: &str, now: Instant) {
        for id in Self::ids(key, source) {
            let count = self.strikes.get(&id).map_or(0, |(count, _)| *count);
            self.strikes.insert(id, (count + 1, now));
        }
        self.wrong_in_a_row += 1;
    }

    fn succeeded(&mut self, key: &str, source: &str) {
        self.wrong_in_a_row = 0;
        for id in Self::ids(key, source) {
            self.strikes.remove(&id);
        }
    }

    /// For one phone or address: 10 seconds after the first strike, doubling each time up to an hour.
    fn wait(count: u32) -> Duration {
        Duration::from_secs((10u64 << count.saturating_sub(1).min(9)).min(3600))
    }
}

struct State {
    approved: Vec<Approved>,
    window: Option<PairingWindow>,
    limiter: Limiter,
}

/// What the console shows of the pairing window.
pub struct WindowView {
    pub code: String,
    pub code_until: Instant,
    pub window_end: Instant,
    pub typing_client: Option<String>,
    pub code_passed: bool,
}

pub struct Trust {
    state: Mutex<State>,
    /// Checks a login password: the system's check, or a stand-in in tests.
    password_check: fn(&str) -> bool,
    /// Whether approvals are saved; tests keep theirs in memory.
    persists: bool,
    /// Whether the pairing window is open: sessions end pairings still going when it closes, and the PC advertises
    /// itself on the network only while it is open.
    open: watch::Sender<bool>,
}

impl Trust {
    pub fn load() -> Arc<Self> {
        Self::load_checking(system::is_login_password)
    }

    /// As `load`, taking the password `password_check` takes instead of the Windows account's.
    pub fn load_checking(password_check: fn(&str) -> bool) -> Arc<Self> {
        let approved = system::read_sealed(APPROVED_FILE)
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Arc::new(Trust {
            state: Mutex::new(State { approved, window: None, limiter: Limiter::default() }),
            password_check,
            persists: true,
            open: watch::Sender::new(false),
        })
    }

    /// Trust that keeps nothing on disk and takes the password `password_check` takes.
    #[cfg(test)]
    pub fn in_memory(password_check: fn(&str) -> bool) -> Arc<Self> {
        Arc::new(Trust {
            state: Mutex::new(State { approved: vec![], window: None, limiter: Limiter::default() }),
            password_check,
            persists: false,
            open: watch::Sender::new(false),
        })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn standing(&self, key: &str) -> Standing {
        if self.state().approved.iter().any(|approved| approved.key == key) {
            Standing::Approved
        } else {
            Standing::Unknown
        }
    }

    pub fn approved(&self) -> Vec<Approved> {
        self.state().approved.clone()
    }

    /// Takes back a phone's approval; it has to pair again the next time it connects.
    pub fn remove(&self, key: &str) -> bool {
        let mut state = self.state();
        let before = state.approved.len();
        state.approved.retain(|approved| approved.key != key && !approved.key.starts_with(key));
        let removed = state.approved.len() != before;
        if removed && self.persists {
            persist(&state.approved);
        }
        removed
    }

    /// Names the device `key` as the PC shows it; an empty name or its own puts back its own.
    pub fn rename(&self, key: &str, name: &str) {
        let mut state = self.state();
        let Some(device) = state.approved.iter_mut().find(|approved| approved.key == key) else { return };
        let name = name.trim();
        device.custom_name = (!name.is_empty() && name != device.name).then(|| name.to_owned());
        if self.persists {
            persist(&state.approved);
        }
    }

    pub fn subscribe_open(&self) -> watch::Receiver<bool> {
        self.open.subscribe()
    }

    pub fn is_pairing_open(&self) -> bool {
        Self::is_open(&self.state(), Instant::now())
    }

    fn is_open(state: &State, now: Instant) -> bool {
        state.window.as_ref().is_some_and(|window| window.end > now)
    }

    /// Lets phones this PC doesn't know pair for the next `PAIRING_WINDOW`, with new codes. It closes by itself, once a
    /// phone pairs, or once its codes run out.
    pub fn open_pairing_window(&self) {
        let now = Instant::now();
        let mut secret = vec![0u8; 32];
        rand::rng().fill_bytes(&mut secret);
        self.state().window = Some(PairingWindow {
            end: now + PAIRING_WINDOW,
            codes: CodeSchedule::new(secret, now),
            typing_client: None,
            code_passed: false,
        });
        self.open.send_replace(true);
    }

    pub fn close_pairing_window(&self) {
        let was_open = self.state().window.take().is_some();
        if was_open {
            self.open.send_replace(false);
        }
    }

    /// Closes the window once its time is up; called every second.
    pub fn tick(&self) {
        let expired = {
            let state = self.state();
            state.window.as_ref().is_some_and(|window| window.end <= Instant::now())
        };
        if expired {
            self.close_pairing_window();
        }
    }

    pub fn window_view(&self) -> Option<WindowView> {
        let now = Instant::now();
        let state = self.state();
        let window = state.window.as_ref().filter(|window| window.end > now)?;
        let (code, code_until) = window.codes.current(now);
        Some(WindowView {
            code,
            code_until,
            window_end: window.end,
            typing_client: window.typing_client.clone(),
            code_passed: window.code_passed,
        })
    }

    /// A client asks to type a code; the console names it. Returns why not, or `None`.
    pub fn request_code(&self, client: &ClientInfo) -> Option<AuthenticationFailure> {
        let mut state = self.state();
        if !Self::is_open(&state, Instant::now()) {
            return Some(AuthenticationFailure::PairingClosed);
        }
        // The password after the code wouldn't be checked.
        if !state.limiter.may_check_password() {
            return Some(AuthenticationFailure::PasswordLocked);
        }
        let window = state.window.as_mut()?;
        if window.codes.failures >= CodeSchedule::MAX_FAILURES {
            return Some(AuthenticationFailure::CodesUsedUp);
        }
        window.typing_client = Some(client.name.clone());
        None
    }

    /// Starts connection `connection`'s attempt at the code showing now. Every attempt that starts ends with
    /// `code_attempt_failed` or `code_attempt_passed`, and uses its code up either way.
    pub fn begin_code_attempt(&self, connection: u64) -> CodeAttempt {
        let now = Instant::now();
        let start = {
            let mut state = self.state();
            if !Self::is_open(&state, now) {
                return CodeAttempt::Closed;
            }
            let Some(window) = state.window.as_mut() else { return CodeAttempt::Closed };
            window.codes.begin(connection, now)
        };
        match start {
            Start::Check(code) => CodeAttempt::Check(code),
            Start::TooSoon => CodeAttempt::TooSoon,
            Start::Exhausted => {
                self.close_pairing_window();
                CodeAttempt::Exhausted
            }
        }
    }

    /// Ends an attempt that didn't pass, or was given up on. Returns whether no attempts are left; the window closed
    /// then.
    pub fn code_attempt_failed(&self, connection: u64) -> bool {
        let exhausted = {
            let mut state = self.state();
            let Some(window) = state.window.as_mut() else { return false };
            window.codes.fail(connection, Instant::now())
        };
        if exhausted {
            self.close_pairing_window();
        }
        exhausted
    }

    /// Ends an attempt that passed every round, and keeps the window open long enough to type the password. Returns
    /// false if it is no longer the attempt running, as after it ran out of time, or the window closed.
    pub fn code_attempt_passed(&self, connection: u64) -> bool {
        let now = Instant::now();
        let mut state = self.state();
        if !Self::is_open(&state, now) {
            return false;
        }
        let Some(window) = state.window.as_mut() else { return false };
        if !window.codes.is_running(connection) {
            return false;
        }
        window.codes.succeed(connection, now);
        window.end = window.end.max(now + PASSWORD_TIME);
        window.code_passed = true;
        true
    }

    /// The phone whose code passed went away without giving the password: the console shows the codes again.
    pub fn password_abandoned(&self) {
        if let Some(window) = self.state().window.as_mut() {
            window.code_passed = false;
        }
    }

    /// A phone whose code passed in this window gives the login password. Returns why not, or `None` once it is let in
    /// for good.
    ///
    /// The password is checked the way the sign-in screen checks it, so every wrong one counts toward locking the
    /// account. So it is checked only for a phone that showed it can see the PC's screen, one at a time, each wrong one
    /// makes its phone and its address wait twice as long as the last, and three in a row stop password checks for
    /// everyone until the host is relaunched. A phone that gave a wrong one may try again in the same connection: it
    /// waits out a short wait here.
    pub async fn admit(
        self: &Arc<Self>,
        key: &str,
        source: &str,
        client: &ClientInfo,
        password: String,
        paired: bool,
    ) -> Option<AuthenticationFailure> {
        let wait = self.state().limiter.wait_left(key, source, Instant::now());
        if wait > LONGEST_PASSWORD_WAIT {
            return Some(AuthenticationFailure::PasswordLocked);
        }
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
        if !paired {
            // Only a phone on the owner's account is asked without pairing, and a PC has no such account.
            return Some(AuthenticationFailure::Denied);
        }
        if !self.is_pairing_open() {
            return Some(AuthenticationFailure::PairingClosed);
        }
        if !self.state().limiter.may_ask(key, source, Instant::now()) {
            return Some(AuthenticationFailure::PasswordLocked);
        }
        // Another phone's password is being checked: wait for it, a few seconds at most.
        for _ in 0..50 {
            if !self.state().limiter.checking {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        {
            let mut state = self.state();
            if state.limiter.checking {
                return Some(AuthenticationFailure::PasswordBusy);
            }
            if !state.limiter.may_check_password() {
                return Some(AuthenticationFailure::PasswordLocked);
            }
            state.limiter.checking = true;
        }
        let check = self.password_check;
        let checked = tokio::task::spawn_blocking(move || check(&password)).await;
        let mut state = self.state();
        state.limiter.checking = false;
        let now = Instant::now();
        if !checked.unwrap_or(false) {
            state.limiter.failed(key, source, now);
            if !state.limiter.may_check_password() {
                return Some(AuthenticationFailure::PasswordLocked);
            }
            if let Some(window) = state.window.as_mut() {
                window.end = window.end.max(now + PASSWORD_TIME);
            }
            return Some(AuthenticationFailure::WrongPassword);
        }
        state.limiter.succeeded(key, source);
        state.approved.retain(|approved| approved.key != key);
        let added_at = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs());
        state.approved.push(Approved {
            key: key.to_owned(),
            name: client.name.clone(),
            kind: client.kind as u8,
            added_at,
            custom_name: None,
        });
        if self.persists {
            persist(&state.approved);
        }
        drop(state);
        // One phone per window: the next one needs the person at the PC to open it again.
        self.close_pairing_window();
        None
    }
}

impl Trust {
    /// Checks `unlock`'s password for a phone already let in (section 6): as at pairing, the way the sign-in screen
    /// checks it, one at a time, and limited the same way, each wrong one making the phone and its address wait twice as
    /// long as the last and three in a row stopping every check until the host is relaunched. Hands the password back
    /// once it is right, to be typed.
    pub async fn check_unlock(&self, key: &str, source: &str, password: String) -> Result<String, UnlockFailure> {
        if password.is_empty() {
            return Err(UnlockFailure::WrongPassword);
        }
        if !self.state().limiter.may_ask(key, source, Instant::now()) {
            return Err(UnlockFailure::TooManyAttempts);
        }
        for _ in 0..50 {
            if !self.state().limiter.checking {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        {
            let mut state = self.state();
            if state.limiter.checking || !state.limiter.may_check_password() {
                return Err(UnlockFailure::TooManyAttempts);
            }
            state.limiter.checking = true;
        }
        let check = self.password_check;
        let checked = tokio::task::spawn_blocking(move || (check(&password), password)).await;
        let mut state = self.state();
        state.limiter.checking = false;
        if let Ok((true, password)) = checked {
            state.limiter.succeeded(key, source);
            Ok(password)
        } else {
            state.limiter.failed(key, source, Instant::now());
            Err(if state.limiter.may_check_password() {
                UnlockFailure::WrongPassword
            } else {
                UnlockFailure::TooManyAttempts
            })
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

#[cfg(test)]
mod tests {
    use super::*;

    fn schedule() -> (CodeSchedule, Instant) {
        let now = Instant::now();
        (CodeSchedule::new(vec![7; 32], now), now)
    }

    #[test]
    fn codes_move_on_every_interval_and_after_every_attempt() {
        let (mut codes, start) = schedule();
        let first = codes.current(start).0;
        assert_eq!(codes.current(start + Duration::from_secs(29)).0, first);
        let second = codes.current(start + Duration::from_secs(30)).0;
        assert_ne!(second, first);
        let Start::Check(checked) = codes.begin(1, start) else { panic!("an attempt starts") };
        assert_eq!(checked, first);
        codes.succeed(1, start);
        assert_ne!(codes.current(start).0, first, "a passed code is used up");
    }

    #[test]
    fn attempts_go_one_at_a_time_a_second_apart_and_run_out() {
        let (mut codes, start) = schedule();
        assert!(matches!(codes.begin(1, start), Start::Check(_)));
        assert_eq!(codes.begin(2, start), Start::TooSoon, "one runs");
        assert!(!codes.fail(1, start));
        assert_eq!(codes.begin(2, start + Duration::from_millis(500)), Start::TooSoon, "too soon after the last");
        let mut at = start;
        for attempt in 2..=5 {
            at += Duration::from_secs(2);
            assert!(matches!(codes.begin(attempt, at), Start::Check(_)));
            assert_eq!(codes.fail(attempt, at), attempt == 5);
        }
        assert_eq!(codes.begin(9, at + Duration::from_secs(2)), Start::Exhausted);
    }

    #[test]
    fn a_stalled_attempt_counts_as_failed_when_the_next_asks() {
        let (mut codes, start) = schedule();
        assert!(matches!(codes.begin(1, start), Start::Check(_)));
        assert!(matches!(codes.begin(2, start + Duration::from_secs(16)), Start::Check(_)));
        assert_eq!(codes.failures, 1);
        assert!(!codes.is_running(1));
    }

    #[test]
    fn wrong_passwords_wait_longer_each_time_and_three_in_a_row_stop_everyone() {
        let mut limiter = Limiter::default();
        let now = Instant::now();
        assert!(limiter.may_ask("k", "s", now));
        limiter.failed("k", "s", now);
        assert_eq!(limiter.wait_left("k", "s", now), Duration::from_secs(10));
        assert_eq!(limiter.wait_left("other", "s", now), Duration::from_secs(10), "the address waits too");
        limiter.failed("k", "s", now);
        assert_eq!(limiter.wait_left("k", "s", now), Duration::from_secs(20));
        assert!(limiter.may_check_password());
        limiter.failed("x", "y", now);
        assert!(!limiter.may_check_password(), "three wrong ones stop every check");
        limiter.succeeded("k", "s");
        assert!(limiter.wait_left("k", "s", now).is_zero());
        assert_eq!(Limiter::wait(20), Duration::from_secs(3600));
    }

    #[test]
    fn three_wrong_passwords_lock_until_relaunch_unless_a_right_one_comes_between() {
        let mut limiter = Limiter::default();
        let now = Instant::now();
        limiter.failed("a", "1", now);
        limiter.failed("b", "2", now);
        limiter.succeeded("c", "3");
        limiter.failed("d", "4", now);
        limiter.failed("e", "5", now);
        assert!(limiter.may_check_password(), "a right one starts the count over");
        limiter.failed("f", "6", now);
        assert!(!limiter.may_check_password());
    }
}
