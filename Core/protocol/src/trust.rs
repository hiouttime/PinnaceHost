//! The rules a host keeps while devices pair and give its user's login password (`Host/Protocol/v1.md`, section 6), the
//! same on every host: which code the pairing window shows when, which attempts at it may run, and how often a password
//! is checked. Each host keeps which devices it let in itself, and asks its own system whether a password is right.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use ring::rand::SystemRandom;

use crate::codec::{AuthenticationFailure, ClientInfo, UnlockFailure, pairing_code};

/// How long the pairing window stays open.
const WINDOW_LENGTH: Duration = Duration::from_secs(120);
/// How long the window stays open at least after a code passed, or a wrong password, for typing the password.
const PASSWORD_TIME: Duration = Duration::from_secs(60);
/// Wrong passwords in a row, from all devices together, after which none is checked until the host is relaunched.
const MAX_WRONG_PASSWORDS: u32 = 3;
/// Wrong unlock passwords in a row a device may give before it has to wait.
const FREE_UNLOCK_SLIPS: u32 = 3;
/// How long a password waits for the one being checked.
const TURN_WAIT: Duration = Duration::from_secs(10);

/// Whether a password is the host's user's login password, checked as the login window checks it, so every wrong one
/// counts toward locking the account. A user without one has the empty password, which no client sends unless the host
/// said so (`UnlockMethod::Nothing`).
#[async_trait::async_trait]
pub trait LoginPassword: Send + Sync {
    async fn is_right(&self, password: String) -> bool;

    /// Whether `password` unlocks the host's screen. A host that finds out only by typing it into the lock screen has
    /// unlocked it by then.
    async fn unlocks(&self, password: String) -> bool {
        self.is_right(password).await
    }
}

/// The pairing window as the host shows it.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct PairingWindow {
    /// The code to type, which shows until `code_until` unless an attempt uses it up first.
    pub code: String,
    pub code_until: SystemTime,
    pub end: SystemTime,
    /// The client that last asked for a code.
    pub typing_client: Option<ClientInfo>,
    /// A code passed, and its client is being asked for the password.
    pub code_passed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodeAttempt {
    /// Check the client against `code`, once.
    Check { code: String },
    /// Another attempt is running, or one began less than a second ago. Nothing was used up.
    TooSoon,
    Closed,
    /// The window's attempts ran out, and it closed.
    Exhausted,
}

/// How long each code shows, unless an attempt uses it up first.
pub fn pairing_code_interval() -> Duration {
    CodeSchedule::INTERVAL
}

/// One host's pairing window and password checks. Only a password from a client whose code passed in the window, or
/// one the host trusts otherwise, is checked, one at a time, and after three wrong ones in a row none is until the host
/// is relaunched, which is how the person at it lifts the lock.
pub struct PairingGate {
    state: Mutex<Gate>,
    /// Held while a password is checked.
    checking: tokio::sync::Mutex<()>,
    login: Arc<dyn LoginPassword>,
}

#[derive(Default)]
struct Gate {
    window: Option<Window>,
    /// Wrong `authenticate` passwords since the last right one, from all devices together.
    wrong_in_a_row: u32,
    /// Wrong unlock passwords since the last right one, by device key, with when the last one was.
    unlock_strikes: HashMap<String, (u32, Instant)>,
}

struct Window {
    end: Instant,
    codes: CodeSchedule,
    typing_client: Option<ClientInfo>,
    code_passed: bool,
}

impl PairingGate {
    pub fn new(login: Arc<dyn LoginPassword>) -> Self {
        PairingGate { state: Mutex::default(), checking: tokio::sync::Mutex::default(), login }
    }

    /// Lets devices the host doesn't know pair for the next two minutes, with new codes, in place of any window open.
    /// It closes by itself at its end, once a device pairs, or once its codes run out.
    pub fn open(&self) {
        let secret = ring::rand::generate::<[u8; 32]>(&SystemRandom::new()).expect("random bytes").expose();
        let now = Instant::now();
        self.gate().window = Some(Window {
            end: now + WINDOW_LENGTH,
            codes: CodeSchedule::new(secret.to_vec(), now),
            typing_client: None,
            code_passed: false,
        });
    }

    pub fn close(&self) {
        self.gate().window = None;
    }

    /// The window while it is open.
    pub fn window(&self) -> Option<PairingWindow> {
        let now = Instant::now();
        let mut gate = self.gate();
        let window = gate.open_window(now)?;
        let wall = |at: Instant| SystemTime::now() + at.saturating_duration_since(now);
        let (code, code_until) = window.codes.current(now);
        Some(PairingWindow {
            code,
            code_until: wall(code_until),
            end: wall(window.end),
            typing_client: window.typing_client.clone(),
            code_passed: window.code_passed,
        })
    }

    /// `client` asks to type a code; the host names it. Returns why not, or none.
    pub fn request_code(&self, client: ClientInfo) -> Option<AuthenticationFailure> {
        let mut gate = self.gate();
        let locked = gate.wrong_in_a_row >= MAX_WRONG_PASSWORDS;
        let Some(window) = gate.open_window(Instant::now()) else { return Some(AuthenticationFailure::PairingClosed) };
        // The password after the code wouldn't be checked.
        if locked {
            return Some(AuthenticationFailure::PasswordLocked);
        }
        if window.codes.failures >= CodeSchedule::MAX_FAILURES {
            return Some(AuthenticationFailure::CodesUsedUp);
        }
        window.typing_client = Some(client);
        None
    }

    /// Starts `owner`'s attempt, one connection's, at the code showing now. Every attempt that starts ends with
    /// `code_attempt_failed` or `code_attempt_passed`, and uses its code up either way.
    pub fn begin_code_attempt(&self, owner: u64) -> CodeAttempt {
        let now = Instant::now();
        let mut gate = self.gate();
        let Some(window) = gate.open_window(now) else { return CodeAttempt::Closed };
        let attempt = window.codes.begin(owner, now);
        if attempt == CodeAttempt::Exhausted {
            gate.window = None;
        }
        attempt
    }

    /// Ends `owner`'s attempt that didn't pass, or was given up on. Returns whether no attempts are left; the window
    /// closed then.
    pub fn code_attempt_failed(&self, owner: u64) -> bool {
        let mut gate = self.gate();
        let Some(window) = gate.window.as_mut() else { return false };
        let exhausted = window.codes.fail(owner, Instant::now());
        if exhausted {
            gate.window = None;
        }
        exhausted
    }

    /// Ends `owner`'s attempt that passed, and keeps the window open long enough to type the password.
    /// Returns false if it is no longer the attempt running, as after it ran out of time, or the window closed; it
    /// doesn't count as passed then.
    pub fn code_attempt_passed(&self, owner: u64) -> bool {
        let now = Instant::now();
        let mut gate = self.gate();
        let Some(window) = gate.open_window(now) else { return false };
        if !window.codes.succeed(owner, now) {
            return false;
        }
        window.end = window.end.max(now + PASSWORD_TIME);
        window.code_passed = true;
        true
    }

    /// The client whose code passed went away without giving the password: the host shows the codes again.
    pub fn password_abandoned(&self) {
        if let Some(window) = self.gate().window.as_mut() {
            window.code_passed = false;
        }
    }

    /// Checks the login password a client gives to be let in: when `paired`, one whose code passed in this window,
    /// else one the host trusts otherwise, as a phone on the Mac's iCloud account. Returns why not, or none once it is
    /// right; a paired client's window closes then, as the next one needs the person at the host to open it again.
    pub async fn check_password(&self, password: String, paired: bool) -> Option<AuthenticationFailure> {
        if paired && self.gate().open_window(Instant::now()).is_none() {
            return Some(AuthenticationFailure::PairingClosed);
        }
        let Some(_turn) = self.turn().await else { return Some(AuthenticationFailure::PasswordBusy) };
        // Looked at after the wait, as the password checked meanwhile may have been the last wrong one.
        if self.gate().wrong_in_a_row >= MAX_WRONG_PASSWORDS {
            return Some(AuthenticationFailure::PasswordLocked);
        }
        let right = self.login.is_right(password).await;
        let mut gate = self.gate();
        if right {
            gate.wrong_in_a_row = 0;
            if paired {
                gate.window = None;
            }
            return None;
        }
        gate.wrong_in_a_row += 1;
        // Said now rather than after the person typed it again.
        if gate.wrong_in_a_row >= MAX_WRONG_PASSWORDS {
            return Some(AuthenticationFailure::PasswordLocked);
        }
        // Time to type it again.
        if let Some(window) = gate.window.as_mut().filter(|_| paired) {
            window.end = window.end.max(Instant::now() + PASSWORD_TIME);
        }
        Some(AuthenticationFailure::WrongPassword)
    }

    /// Checks the password a device the host let in gives to unlock the screen, as `check_password` checks a new
    /// one's: one at a time, and not at all while the device has to wait after wrong ones. Returns why not, or none
    /// once it is right.
    pub async fn check_unlock(&self, key: String, password: String) -> Option<UnlockFailure> {
        let Some(_turn) = self.turn().await else { return Some(UnlockFailure::TooManyAttempts) };
        if !self.gate().unlock_wait_left(&key, Instant::now()).is_zero() {
            return Some(UnlockFailure::TooManyAttempts);
        }
        let right = self.login.unlocks(password).await;
        let mut gate = self.gate();
        if right {
            gate.unlock_strikes.remove(&key);
            return None;
        }
        let strikes = gate.unlock_strikes.entry(key).or_insert((0, Instant::now()));
        *strikes = (strikes.0 + 1, Instant::now());
        Some(UnlockFailure::WrongPassword)
    }
}

impl PairingGate {
    fn gate(&self) -> MutexGuard<'_, Gate> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The turn to check a password, held while it is; none if the one being checked takes longer than `TURN_WAIT`.
    async fn turn(&self) -> Option<tokio::sync::MutexGuard<'_, ()>> {
        tokio::time::timeout(TURN_WAIT, self.checking.lock()).await.ok()
    }
}

impl Gate {
    fn open_window(&mut self, now: Instant) -> Option<&mut Window> {
        self.window.as_mut().filter(|window| window.end > now)
    }

    /// How long the device with `key` still has to wait before its next unlock password is checked. A device the host
    /// let in gave the password once, so a slip or two costs it nothing: the wait starts with the third wrong one in a
    /// row, 10 seconds, doubling with each further one up to an hour. Without it, whoever holds such a device could try
    /// passwords as fast as the host checks them.
    fn unlock_wait_left(&self, key: &str, now: Instant) -> Duration {
        let Some((count, last)) = self.unlock_strikes.get(key).filter(|(count, _)| *count >= FREE_UNLOCK_SLIPS) else {
            return Duration::ZERO;
        };
        let wait = Duration::from_secs((10u64 << (count - FREE_UNLOCK_SLIPS).min(9)).min(3600));
        wait.saturating_sub(now.saturating_duration_since(*last))
    }
}

/// Which code a window shows when, and which attempts may check one. A code shows for `INTERVAL`, like an
/// authenticator app's, and an attempt is checked against the code showing when it starts. Attempts start at most once
/// every `MINIMUM_GAP`, one at a time, and after `MAX_FAILURES` failed ones no code may be tried in the window. Every
/// attempt uses its code up, passed, wrong or abandoned, so no code is checked twice.
struct CodeSchedule {
    secret: Vec<u8>,
    /// Which code shows now, and since when.
    index: u64,
    shown_at: Instant,
    last_start: Option<Instant>,
    running: Option<(u64, Instant)>,
    failures: u32,
}

impl CodeSchedule {
    const INTERVAL: Duration = Duration::from_secs(30);
    const MINIMUM_GAP: Duration = Duration::from_secs(1);
    const MAX_FAILURES: u32 = 5;
    /// How long an attempt may take; one still running by then counts as failed when the next one asks.
    const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(15);

    fn new(secret: Vec<u8>, now: Instant) -> Self {
        CodeSchedule { secret, index: 0, shown_at: now, last_start: None, running: None, failures: 0 }
    }

    /// The code showing at `now`, and until when.
    fn current(&self, now: Instant) -> (String, Instant) {
        let (index, shown_at) = self.advanced(now);
        (pairing_code(&self.secret, index), shown_at + Self::INTERVAL)
    }

    /// Starts `owner`'s attempt, and says which code to check it against; never `Closed`.
    fn begin(&mut self, owner: u64, now: Instant) -> CodeAttempt {
        self.advance(now);
        if let Some((running, started)) = self.running
            && now.duration_since(started) >= Self::ATTEMPT_TIMEOUT
        {
            self.fail(running, now);
        }
        if self.failures >= Self::MAX_FAILURES {
            return CodeAttempt::Exhausted;
        }
        if self.running.is_some() || self.last_start.is_some_and(|last| now.duration_since(last) < Self::MINIMUM_GAP) {
            return CodeAttempt::TooSoon;
        }
        self.last_start = Some(now);
        self.running = Some((owner, now));
        CodeAttempt::Check { code: pairing_code(&self.secret, self.index) }
    }

    /// Ends `owner`'s attempt as failed and moves to a new code. Returns whether no more attempts are allowed.
    fn fail(&mut self, owner: u64, now: Instant) -> bool {
        if self.is_running(owner) {
            self.running = None;
            self.failures += 1;
            self.use_up(now);
        }
        self.failures >= Self::MAX_FAILURES
    }

    /// Ends `owner`'s attempt as passed, its code used up too. Returns false if it isn't the attempt running.
    fn succeed(&mut self, owner: u64, now: Instant) -> bool {
        if !self.is_running(owner) {
            return false;
        }
        self.running = None;
        self.use_up(now);
        true
    }

    fn is_running(&self, owner: u64) -> bool {
        self.running.is_some_and(|(running, _)| running == owner)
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
        let steps = (now.saturating_duration_since(self.shown_at).as_secs() / Self::INTERVAL.as_secs()) as u32;
        (self.index + u64::from(steps), self.shown_at + Self::INTERVAL * steps)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::codec::DeviceKind;

    fn schedule() -> (CodeSchedule, Instant) {
        let now = Instant::now();
        (CodeSchedule::new(vec![7; 32], now), now)
    }

    fn check(attempt: CodeAttempt) -> String {
        let CodeAttempt::Check { code } = attempt else { panic!("no attempt started: {attempt:?}") };
        code
    }

    #[test]
    fn codes_change_every_thirty_seconds() {
        let (codes, start) = schedule();
        let (first, until) = codes.current(start);
        assert_eq!(first, pairing_code(&[7; 32], 0));
        assert_eq!(until, start + Duration::from_secs(30));
        assert_eq!(codes.current(start + Duration::from_secs(29)).0, first);
        assert_eq!(codes.current(start + Duration::from_secs(30)), (pairing_code(&[7; 32], 1), start + Duration::from_secs(60)));
        assert_eq!(codes.current(start + Duration::from_secs(95)).1, start + Duration::from_secs(120));
    }

    /// The code the host shows is the one an attempt is checked against, including just after a change.
    #[test]
    fn an_attempt_checks_the_code_showing_as_it_starts() {
        let (mut codes, start) = schedule();
        let at = start + Duration::from_secs(31);
        let shown = codes.current(at).0;
        assert_ne!(shown, codes.current(start).0);
        assert_eq!(check(codes.begin(1, at)), shown);
    }

    #[test]
    fn every_attempt_uses_its_code_up_and_the_next_gets_its_whole_time() {
        let (mut codes, start) = schedule();
        let shown = codes.current(start).0;
        assert_eq!(check(codes.begin(1, start)), shown);
        let after = start + Duration::from_millis(100);
        assert!(!codes.fail(1, after));
        let (next, until) = codes.current(after);
        assert_ne!(next, shown);
        assert_eq!(until, after + Duration::from_secs(30));
        assert_eq!(check(codes.begin(1, start + Duration::from_millis(1500))), next);
        assert!(codes.succeed(1, start + Duration::from_secs(2)));
        assert_ne!(codes.current(start + Duration::from_secs(2)).0, next, "a passed code is used up too");
    }

    #[test]
    fn attempts_go_one_at_a_time_a_second_apart_and_run_out_after_five() {
        let (mut codes, start) = schedule();
        check(codes.begin(1, start));
        assert_eq!(codes.begin(2, start + Duration::from_secs(5)), CodeAttempt::TooSoon, "one runs");
        codes.fail(1, start + Duration::from_millis(200));
        assert_eq!(codes.begin(2, start + Duration::from_millis(500)), CodeAttempt::TooSoon, "too soon after the last");
        let mut at = start;
        for attempt in 1..=4 {
            at += Duration::from_secs(2);
            check(codes.begin(2, at));
            assert_eq!(codes.fail(2, at), attempt == 4);
        }
        assert_eq!(codes.begin(3, at + Duration::from_secs(60)), CodeAttempt::Exhausted);
    }

    #[test]
    fn an_attempt_that_never_ends_counts_as_failed_when_the_next_asks() {
        let (mut codes, start) = schedule();
        check(codes.begin(1, start));
        check(codes.begin(2, start + Duration::from_secs(16)));
        assert_eq!(codes.failures, 1);
        assert!(!codes.succeed(1, start + Duration::from_secs(17)));
    }

    #[test]
    fn unlock_waits_start_with_the_third_wrong_password_and_double() {
        let now = Instant::now();
        let gate = |count| Gate { unlock_strikes: HashMap::from([("k".to_owned(), (count, now))]), ..Gate::default() };
        assert!(gate(2).unlock_wait_left("k", now).is_zero());
        assert_eq!(gate(3).unlock_wait_left("k", now), Duration::from_secs(10));
        assert_eq!(gate(4).unlock_wait_left("k", now), Duration::from_secs(20));
        assert_eq!(gate(20).unlock_wait_left("k", now), Duration::from_secs(3600));
        let gate = gate(3);
        assert_eq!(gate.unlock_wait_left("k", now + Duration::from_secs(4)), Duration::from_secs(6));
        assert!(gate.unlock_wait_left("other", now).is_zero());
    }

    struct Login {
        checks: AtomicUsize,
    }

    #[async_trait::async_trait]
    impl LoginPassword for Login {
        async fn is_right(&self, password: String) -> bool {
            self.checks.fetch_add(1, Ordering::SeqCst);
            password == "right"
        }
    }

    fn gate() -> (PairingGate, Arc<Login>) {
        let login = Arc::new(Login { checks: AtomicUsize::new(0) });
        (PairingGate::new(login.clone()), login)
    }

    fn client() -> ClientInfo {
        ClientInfo { name: "Phone".into(), kind: DeviceKind::Iphone }
    }

    #[tokio::test]
    async fn three_wrong_passwords_in_a_row_lock_until_relaunch_unless_a_right_one_comes_between() {
        let (gate, login) = gate();
        assert_eq!(gate.check_password("a".into(), false).await, Some(AuthenticationFailure::WrongPassword));
        assert_eq!(gate.check_password("b".into(), false).await, Some(AuthenticationFailure::WrongPassword));
        assert_eq!(gate.check_password("right".into(), false).await, None);
        assert_eq!(gate.check_password("c".into(), false).await, Some(AuthenticationFailure::WrongPassword));
        assert_eq!(gate.check_password("d".into(), false).await, Some(AuthenticationFailure::WrongPassword));
        assert_eq!(gate.check_password("e".into(), false).await, Some(AuthenticationFailure::PasswordLocked));
        assert_eq!(gate.check_password("right".into(), false).await, Some(AuthenticationFailure::PasswordLocked));
        assert_eq!(login.checks.load(Ordering::SeqCst), 6, "the locked one isn't checked");
        gate.open();
        assert_eq!(gate.request_code(client()), Some(AuthenticationFailure::PasswordLocked));
    }

    /// A second password waits for the first one's check, and is checked only if that one wasn't the last wrong one.
    #[tokio::test]
    async fn passwords_are_checked_one_at_a_time() {
        struct Slow(AtomicUsize);
        #[async_trait::async_trait]
        impl LoginPassword for Slow {
            async fn is_right(&self, _: String) -> bool {
                assert_eq!(self.0.fetch_add(1, Ordering::SeqCst) % 2, 0, "another is being checked");
                tokio::time::sleep(Duration::from_millis(20)).await;
                self.0.fetch_add(1, Ordering::SeqCst);
                false
            }
        }
        let login = Arc::new(Slow(AtomicUsize::new(0)));
        let gate = PairingGate::new(login.clone());
        let check = || gate.check_password("wrong".into(), false);
        let (a, b, c, d) = tokio::join!(check(), check(), check(), check());
        let (wrong, locked) = (Some(AuthenticationFailure::WrongPassword), Some(AuthenticationFailure::PasswordLocked));
        assert_eq!([a, b, c, d], [wrong.clone(), wrong, locked.clone(), locked]);
        assert_eq!(login.0.load(Ordering::SeqCst), 6, "the fourth isn't checked");
    }

    #[tokio::test]
    async fn one_device_pairs_per_window() {
        let (gate, _) = gate();
        assert_eq!(gate.check_password("right".into(), true).await, Some(AuthenticationFailure::PairingClosed));
        gate.open();
        assert_eq!(gate.request_code(client()), None);
        assert_eq!(gate.window().unwrap().typing_client, Some(client()));
        check(gate.begin_code_attempt(1));
        assert!(gate.code_attempt_passed(1));
        assert!(gate.window().unwrap().code_passed);
        assert_eq!(gate.check_password("wrong".into(), true).await, Some(AuthenticationFailure::WrongPassword));
        assert_eq!(gate.check_password("right".into(), true).await, None);
        assert_eq!(gate.window(), None);
    }

    #[tokio::test]
    async fn a_device_that_keeps_giving_wrong_unlock_passwords_waits_unchecked() {
        let (gate, login) = gate();
        for _ in 0..3 {
            assert_eq!(gate.check_unlock("k".into(), "wrong".into()).await, Some(UnlockFailure::WrongPassword));
        }
        assert_eq!(gate.check_unlock("k".into(), "right".into()).await, Some(UnlockFailure::TooManyAttempts));
        assert_eq!(login.checks.load(Ordering::SeqCst), 3, "the one that waits isn't checked");
        assert_eq!(gate.check_unlock("other".into(), "right".into()).await, None);
        assert_eq!(gate.check_password("right".into(), false).await, None, "unlocking doesn't lock pairing");
    }

    #[tokio::test]
    async fn a_host_may_have_its_lock_screen_check_unlock_passwords() {
        struct LockScreen;
        #[async_trait::async_trait]
        impl LoginPassword for LockScreen {
            async fn is_right(&self, _: String) -> bool {
                false
            }
            async fn unlocks(&self, password: String) -> bool {
                password == "1234"
            }
        }
        let gate = PairingGate::new(Arc::new(LockScreen));
        assert_eq!(gate.check_unlock("k".into(), "1234".into()).await, None);
        assert_eq!(gate.check_unlock("k".into(), "4321".into()).await, Some(UnlockFailure::WrongPassword));
        assert_eq!(gate.check_password("1234".into(), false).await, Some(AuthenticationFailure::WrongPassword));
    }

    #[tokio::test]
    async fn a_user_without_a_password_has_the_empty_one() {
        struct Passwordless;
        #[async_trait::async_trait]
        impl LoginPassword for Passwordless {
            async fn is_right(&self, password: String) -> bool {
                password.is_empty()
            }
        }
        let gate = PairingGate::new(Arc::new(Passwordless));
        assert_eq!(gate.check_password(String::new(), false).await, None);
        assert_eq!(gate.check_unlock("k".into(), String::new()).await, None);
        assert_eq!(gate.check_unlock("k".into(), "typed".into()).await, Some(UnlockFailure::WrongPassword));
    }
}
