//! When to ask each saved host what it would do, while a list of them shows: near first and from afar only now and then, at
//! most six at once, and no more often than the answer is worth. The app runs the loop, sleeping for as long as a turn says
//! or until something changes, and keeps what the checks find.

use std::cmp::max;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::NetworkLink;
use super::check::{CheckListener, CheckResult, HostStatus, check_host};
use super::paths::HostPaths;

const INTERVAL: Duration = Duration::from_secs(5);
const PREVIEW_INTERVAL: Duration = Duration::from_secs(30);
/// Each check costs a TLS handshake, which adds up on a metered link.
const METERED_INTERVAL: Duration = Duration::from_secs(30);
/// Each look from afar writes to the mailboxes and punches anew: a host only found so, or not found even so, is looked for
/// from afar again at most this often.
const AFAR_INTERVAL: Duration = Duration::from_secs(30);
const NEAR_TIMEOUT_MS: u32 = 2_500;
/// Long enough to punch a hole or ask for a relay, as a session would.
const AFAR_TIMEOUT_MS: u32 = 15_000;
const MAX_CHECKING: usize = 6;

/// A saved host, and what already tells how it is.
#[derive(Debug, Clone, uniffi::Record)]
pub struct CheckCandidate {
    pub id: String,
    /// A session runs to it, which tells instead of a check.
    pub has_session: bool,
    /// An agent connection to it is up, which tells as much as a check but the screen.
    pub has_agent: bool,
}

/// A host to check now, with `HostChecks::check`, or with `skip` if it can't be.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct DueCheck {
    pub id: String,
    pub wants_preview: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CheckTurn {
    pub due: Vec<DueCheck>,
    /// How long until the next turn, unless a check ends or something changes before.
    pub wake_after_ms: u64,
}

/// The schedule of the checks on the saved hosts.
#[derive(Default, uniffi::Object)]
pub struct HostChecks {
    state: Mutex<State>,
}

#[uniffi::export]
impl HostChecks {
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    /// The hosts to check now, which count as being checked from here on.
    pub fn turn(&self, hosts: Vec<CheckCandidate>) -> CheckTurn {
        self.state().turn(&hosts, Instant::now())
    }

    /// Checks a host a turn named: nearby, then from afar if it isn't there and wasn't looked for so lately.
    pub async fn check(
        &self,
        id: String,
        paths: Arc<HostPaths>,
        known_keys: Vec<String>,
        wants_preview: bool,
        listener: Option<Arc<dyn CheckListener>>,
    ) -> CheckResult {
        let run = self.state().run;
        let near =
            check_host(paths.clone(), known_keys.clone(), wants_preview, false, NEAR_TIMEOUT_MS, listener.clone()).await;
        let looks_afar =
            matches!(near.status, HostStatus::Unreachable) && self.state().looks_afar(&id, run, Instant::now());
        let result = if looks_afar {
            check_host(paths, known_keys, wants_preview, true, AFAR_TIMEOUT_MS, listener).await
        } else {
            near
        };
        self.state().finish(&id, run, &result, looks_afar, Instant::now());
        result
    }

    /// A host a turn named wasn't checked after all, as when this device has no key yet.
    pub fn skip(&self, id: String) {
        if let Some(host) = self.state().hosts.get_mut(&id) {
            host.checking = false;
            host.due = Some(Instant::now() + INTERVAL);
        }
    }

    /// Checks the host at once, as right after a session to it ends.
    pub fn mark_due(&self, id: String) {
        if let Some(host) = self.state().hosts.get_mut(&id) {
            host.due = None;
        }
    }

    /// Something else says a host not found is there: it is checked at once, from afar too.
    pub fn expect(&self, id: String) {
        if let Some(host) = self.state().hosts.get_mut(&id) {
            host.unreachable = false;
            host.due = None;
        }
    }

    /// A session couldn't reach the host, from afar either. The next check, due at once, says whether it is back nearby.
    pub fn note_unreachable(&self, id: String) {
        let mut state = self.state();
        let host = state.hosts.entry(id).or_default();
        host.unreachable = true;
        host.afar_at = Some(Instant::now());
        host.due = None;
    }

    /// Forgets a deleted host. A check still running on it changes nothing.
    pub fn forget(&self, id: String) {
        self.state().hosts.remove(&id);
    }

    /// No list shows any more. The checks still running look no further, and their hosts are due at the next turn.
    pub fn stop(&self) {
        let mut state = self.state();
        state.run += 1;
        state.hosts.values_mut().for_each(|host| host.checking = false);
    }
}

impl HostChecks {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Default)]
struct State {
    hosts: HashMap<String, Host>,
    /// Counts the stops, so a check from before one can tell.
    run: u64,
}

#[derive(Default)]
struct Host {
    checking: bool,
    /// The last look didn't find it, from afar either.
    unreachable: bool,
    /// When to check it next: at once if `None`.
    due: Option<Instant>,
    preview_at: Option<Instant>,
    afar_at: Option<Instant>,
}

impl Host {
    /// When there is a reason to check it. An agent connection leaves only the screen to ask for.
    fn next_check(&self, has_agent: bool) -> Option<Instant> {
        match self.preview_at {
            Some(preview_at) if has_agent => max(Some(preview_at + PREVIEW_INTERVAL), self.due),
            _ => self.due,
        }
    }
}

impl State {
    fn turn(&mut self, candidates: &[CheckCandidate], now: Instant) -> CheckTurn {
        let mut idle: Vec<(&CheckCandidate, Option<Instant>)> = candidates
            .iter()
            .filter(|candidate| !candidate.has_session)
            .filter_map(|candidate| {
                let host = self.hosts.entry(candidate.id.clone()).or_default();
                (!host.checking).then(|| (candidate, host.next_check(candidate.has_agent)))
            })
            .collect();
        // A host never checked, which has no time, comes first.
        idle.sort_by_key(|(_, next)| *next);

        let running = self.hosts.values().filter(|host| host.checking).count();
        let ready = idle.iter().take_while(|(_, next)| next.is_none_or(|next| next <= now)).count();
        let (starting, waiting) = idle.split_at(ready.min(MAX_CHECKING.saturating_sub(running)));
        let due: Vec<DueCheck> = starting
            .iter()
            .filter_map(|(candidate, _)| {
                let host = self.hosts.get_mut(&candidate.id)?;
                host.checking = true;
                let wants_preview = host.preview_at.is_none_or(|preview_at| now >= preview_at + PREVIEW_INTERVAL);
                Some(DueCheck { id: candidate.id.clone(), wants_preview })
            })
            .collect();

        let wake_after = if running + due.len() >= MAX_CHECKING {
            Duration::from_millis(200)
        } else {
            // No longer than an interval, as nothing tells when an agent connection drops and leaves its host to the checks.
            waiting.first().and_then(|(_, next)| *next).map_or(Duration::from_secs(2), |next| {
                next.saturating_duration_since(now).clamp(Duration::from_millis(20), INTERVAL)
            })
        };
        CheckTurn { due, wake_after_ms: wake_after.as_millis() as u64 }
    }

    /// Whether to look for a host not found nearby from afar too, which it then counts as having been.
    fn looks_afar(&mut self, id: &str, run: u64, now: Instant) -> bool {
        if run != self.run {
            return false;
        }
        let Some(host) = self.hosts.get_mut(id) else { return false };
        if host.unreachable && host.afar_at.is_some_and(|afar_at| now < afar_at + AFAR_INTERVAL) {
            return false;
        }
        host.afar_at = Some(now);
        true
    }

    fn finish(&mut self, id: &str, run: u64, result: &CheckResult, looked_afar: bool, now: Instant) {
        if run != self.run {
            return;
        }
        let Some(host) = self.hosts.get_mut(id) else { return };
        host.checking = false;
        host.unreachable = matches!(result.status, HostStatus::Unreachable);
        if matches!(result.status, HostStatus::Online { preview: Some(_), .. }) {
            host.preview_at = Some(now);
        }
        let wait = match result.link {
            _ if looked_afar && !host.unreachable => AFAR_INTERVAL,
            Some(NetworkLink::Metered) => METERED_INTERVAL,
            _ => INTERVAL,
        };
        host.due = Some(now + wait);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::{HostInfo, HostPlatform};

    fn candidate(id: &str) -> CheckCandidate {
        CheckCandidate { id: id.into(), has_session: false, has_agent: false }
    }

    fn with_agent(id: &str) -> CheckCandidate {
        CheckCandidate { has_agent: true, ..candidate(id) }
    }

    fn ids(turn: &CheckTurn) -> Vec<&str> {
        turn.due.iter().map(|due| due.id.as_str()).collect()
    }

    fn found(status: HostStatus, link: NetworkLink) -> CheckResult {
        CheckResult { status, address: None, link: Some(link) }
    }

    fn lost() -> CheckResult {
        CheckResult { status: HostStatus::Unreachable, address: None, link: None }
    }

    fn online_with_preview() -> CheckResult {
        let host = HostInfo {
            computer_name: "Mac".into(),
            platform: HostPlatform::Macos,
            version: "1.0".into(),
            features: Vec::new(),
            agent_providers: Vec::new(),
            controller: None,
            locked: None,
            update: None,
            portholes: Vec::new(),
            servers: vec![],
        };
        let status = HostStatus::Online { host_key: "key".into(), host, preview: Some(vec![1]) };
        found(status, NetworkLink::Local)
    }

    fn after(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    #[test]
    fn a_new_host_is_checked_at_once_and_again_after_the_interval() {
        let (mut state, start) = (State::default(), Instant::now());
        let hosts = [candidate("a")];
        let first = state.turn(&hosts, start);
        assert_eq!(first.due, vec![DueCheck { id: "a".into(), wants_preview: true }]);
        assert!(state.turn(&hosts, start).due.is_empty(), "it is still being checked");

        state.finish("a", 0, &online_with_preview(), false, start);
        let waiting = state.turn(&hosts, start + after(1));
        assert_eq!(waiting, CheckTurn { due: Vec::new(), wake_after_ms: 4_000 });
        let second = state.turn(&hosts, start + after(5));
        assert_eq!(second.due, vec![DueCheck { id: "a".into(), wants_preview: false }]);
    }

    #[test]
    fn a_metered_link_is_checked_less_often() {
        let (mut state, start) = (State::default(), Instant::now());
        let hosts = [candidate("a")];
        state.turn(&hosts, start);
        state.finish("a", 0, &found(HostStatus::PairingOpen, NetworkLink::Metered), false, start);
        assert!(state.turn(&hosts, start + after(29)).due.is_empty());
        assert_eq!(ids(&state.turn(&hosts, start + after(30))), ["a"]);
    }

    #[test]
    fn a_session_tells_instead_of_a_check() {
        let mut state = State::default();
        let hosts = [CheckCandidate { has_session: true, ..candidate("a") }];
        assert_eq!(state.turn(&hosts, Instant::now()), CheckTurn { due: Vec::new(), wake_after_ms: 2_000 });
    }

    #[test]
    fn an_agent_connection_leaves_only_the_preview_to_check_for() {
        let (mut state, start) = (State::default(), Instant::now());
        let hosts = [with_agent("a")];
        assert!(state.turn(&hosts, start).due[0].wants_preview, "there is no preview yet");
        state.finish("a", 0, &online_with_preview(), false, start);
        let waiting = state.turn(&hosts, start + after(10));
        assert_eq!(waiting, CheckTurn { due: Vec::new(), wake_after_ms: 5_000 }, "the agent connection may drop");
        assert!(state.turn(&hosts, start + after(30)).due[0].wants_preview);

        // Once the agent connection is gone, the host is due as any other.
        state.finish("a", 0, &online_with_preview(), false, start + after(30));
        assert_eq!(ids(&state.turn(&[candidate("a")], start + after(36))), ["a"]);
    }

    #[test]
    fn six_run_at_once_never_checked_hosts_first() {
        let (mut state, start) = (State::default(), Instant::now());
        state.turn(&[candidate("old")], start);
        state.finish("old", 0, &found(HostStatus::PairingOpen, NetworkLink::Local), false, start);

        let hosts = ["old", "a", "b", "c", "d", "e", "f"].map(candidate);
        let full = state.turn(&hosts, start + after(9));
        assert_eq!(ids(&full), ["a", "b", "c", "d", "e", "f"]);
        assert_eq!(full.wake_after_ms, 200);
        assert!(state.turn(&hosts, start + after(9)).due.is_empty());

        state.finish("a", 0, &lost(), false, start + after(9));
        assert_eq!(ids(&state.turn(&hosts, start + after(9))), ["old"]);
    }

    #[test]
    fn a_host_not_found_is_looked_for_from_afar_only_now_and_then() {
        let (mut state, start) = (State::default(), Instant::now());
        let hosts = [candidate("a")];
        state.turn(&hosts, start);
        assert!(state.looks_afar("a", 0, start));
        state.finish("a", 0, &lost(), true, start);
        assert!(!state.looks_afar("a", 0, start + after(29)));
        assert!(state.looks_afar("a", 0, start + after(30)));

        // One that was there and went away is looked for at once.
        state.finish("a", 0, &found(HostStatus::PairingOpen, NetworkLink::Internet), true, start + after(31));
        assert!(state.turn(&hosts, start + after(60)).due.is_empty(), "it was found only from afar");
        assert!(state.looks_afar("a", 0, start + after(61)));
    }

    #[test]
    fn a_check_from_before_a_stop_changes_nothing() {
        let (mut state, start) = (State::default(), Instant::now());
        let checks = HostChecks::new();
        let hosts = [candidate("a")];
        checks.state().turn(&hosts, start);
        checks.stop();
        assert!(!checks.state().looks_afar("a", 0, start));
        checks.state().finish("a", 0, &lost(), false, start);
        assert_eq!(ids(&checks.turn(hosts.to_vec())), ["a"]);

        // Nor does one on a host deleted meanwhile bring it back.
        state.turn(&hosts, start);
        state.hosts.remove("a");
        state.finish("a", 0, &lost(), false, start);
        assert!(state.hosts.is_empty());
    }

    #[test]
    fn what_a_session_or_the_tailnet_says_makes_a_host_due() {
        let checks = HostChecks::new();
        let hosts = vec![candidate("a")];
        checks.note_unreachable("a".into());
        assert_eq!(ids(&checks.turn(hosts.clone())), ["a"]);
        assert!(!checks.state().looks_afar("a", 0, Instant::now()), "the session just looked from afar");

        checks.skip("a".into());
        assert!(checks.turn(hosts.clone()).due.is_empty());
        checks.expect("a".into());
        assert_eq!(ids(&checks.turn(hosts)), ["a"]);
        assert!(checks.state().looks_afar("a", 0, Instant::now()));
    }
}
