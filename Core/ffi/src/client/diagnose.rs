//! Diagnosing why a host cannot be reached, by trying each way to it on its own: the local network (`10 s`), Tailscale
//! (`15 s`), and from afar through STUN hole-punching and the Cloudflare TURN relay (`25 s`). Both iOS and Android render
//! the four rows and summary verdict from `DiagnosisSnapshot` as each attempt settles.

use pinnace_core::cloudflare::IceServerEntry;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::task::AbortHandle;

use super::mailbox::Mailbox;
use super::paths::{HostPaths, PathSources, TailscaleSource};
use super::{AfarStage, PathChoice};
use crate::{Identity, PathKind, RUNTIME, SavedAddress};

/// A signaling mailbox `LinkDoctor` tries from afar, and whether it also provides a TURN relay.
#[derive(Clone, uniffi::Record)]
pub struct DiagnosedMailbox {
    pub name: String,
    pub mailbox: Arc<Mailbox>,
    pub relays: bool,
}

/// The client's local network state as the OS reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum DiagnosisNetwork {
    /// Wi-Fi or wired Ethernet, where a host on the same LAN can be reached.
    Local,
    /// Cellular or another non-LAN link.
    Other,
    /// Network data is turned off for this app in system settings.
    DataOff,
    /// No network connectivity.
    Offline,
}

/// Live OS network and permission state fed into `LinkDoctor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct DiagnosisEnvironment {
    pub network: DiagnosisNetwork,
    pub local_network_denied: bool,
}

/// The four ways to a host, in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum DiagnosisWay {
    SameNetwork,
    Tailscale,
    Punched,
    Relayed,
}

/// Why a way cannot be tried at all right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum DiagnosisObstacle {
    NoAddress,
    Unpaired,
    TailscaleUnavailable,
    NoChannel,
    NeedsCloudflare,
}

/// Why a way that was tried stayed silent.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum DiagnosisSilence {
    LocalNetworkOff,
    NotOnWifi,
    NotOnThisNetwork,
    NoAnswer,
    NotFound { channels: Vec<String> },
    StunUnreachable,
    TurnUnreachable,
    HoleFailed,
    RelayNoPath,
}

/// What one row of the diagnosis shows.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum DiagnosisRowState {
    Trying,
    Answered { kind: PathKind },
    Unneeded,
    Skipped { obstacle: DiagnosisObstacle },
    Silent { reason: DiagnosisSilence },
}

/// One row of a `DiagnosisSnapshot`.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct DiagnosisRow {
    pub way: DiagnosisWay,
    pub state: DiagnosisRowState,
}

/// What all four ways add up to once finished (or immediately when offline).
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum DiagnosisVerdict {
    Offline,
    DataOff,
    RelayOnly,
    Reachable,
    NoRelay,
    RelayFailed,
    ServersBlocked,
    LocalNetworkDenied,
    Silent,
    NotListed,
    NeedsSignIn,
}

impl DiagnosisVerdict {
    pub fn opens_settings(self) -> bool {
        matches!(self, Self::DataOff | Self::LocalNetworkDenied)
    }
}

/// Full diagnosis state pushed to the UI whenever an attempt finishes or the network environment changes.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct DiagnosisSnapshot {
    pub finished: bool,
    pub verdict: Option<DiagnosisVerdict>,
    pub opens_settings: bool,
    pub rows: Vec<DiagnosisRow>,
}

/// Receives updated `DiagnosisSnapshot`s on core threads as probes settle.
#[uniffi::export(with_foreign)]
pub trait DiagnosisListener: Send + Sync {
    fn changed(&self, snapshot: DiagnosisSnapshot);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RawOutcome {
    Trying,
    Answered(PathKind),
    Silent,
    Unneeded,
}

struct State {
    environment: DiagnosisEnvironment,
    obstacles: HashMap<DiagnosisWay, DiagnosisObstacle>,
    outcomes: HashMap<DiagnosisWay, RawOutcome>,
    reached: HashMap<PathChoice, AfarStage>,
    punched_channels: Vec<String>,
    relay_channels: Vec<String>,
    finished: bool,
    tasks: Vec<AbortHandle>,
}

/// Runs a concurrent 4-way link diagnosis against one host.
#[derive(uniffi::Object)]
pub struct LinkDoctor {
    state: Mutex<State>,
    listener: Arc<dyn DiagnosisListener>,
}

impl Drop for LinkDoctor {
    fn drop(&mut self) {
        self.abort_tasks();
    }
}

#[uniffi::export]
impl LinkDoctor {
    #[uniffi::constructor]
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        identity: Arc<Identity>,
        host_key: Option<String>,
        addresses: Vec<SavedAddress>,
        tailscale: Option<TailscaleSource>,
        tailscale_signed_in: bool,
        mailboxes: Vec<DiagnosedMailbox>,
        servers: Vec<String>,
        environment: DiagnosisEnvironment,
        listener: Arc<dyn DiagnosisListener>,
    ) -> Arc<Self> {
        let _entered = RUNTIME.enter();
        let own_relay = servers.iter().filter_map(|line| IceServerEntry::parse(line)).any(|server| server.is_relay());
        let punched_channels: Vec<String> = mailboxes.iter().map(|item| item.name.clone()).collect();
        let relay_channels: Vec<String> =
            mailboxes.iter().filter(|item| item.relays || own_relay).map(|item| item.name.clone()).collect();

        let mut obstacles = HashMap::new();
        if addresses.is_empty() {
            obstacles.insert(DiagnosisWay::SameNetwork, DiagnosisObstacle::NoAddress);
        }
        if tailscale.is_none() {
            obstacles.insert(
                DiagnosisWay::Tailscale,
                if tailscale_signed_in && host_key.is_none() {
                    DiagnosisObstacle::Unpaired
                } else {
                    DiagnosisObstacle::TailscaleUnavailable
                },
            );
        }
        if host_key.is_none() {
            obstacles.insert(DiagnosisWay::Punched, DiagnosisObstacle::Unpaired);
            obstacles.insert(DiagnosisWay::Relayed, DiagnosisObstacle::Unpaired);
        } else {
            if mailboxes.is_empty() {
                obstacles.insert(DiagnosisWay::Punched, DiagnosisObstacle::NoChannel);
            }
            if relay_channels.is_empty() {
                obstacles.insert(DiagnosisWay::Relayed, DiagnosisObstacle::NeedsCloudflare);
            }
        }

        let all_ways = [
            DiagnosisWay::SameNetwork,
            DiagnosisWay::Tailscale,
            DiagnosisWay::Punched,
            DiagnosisWay::Relayed,
        ];
        let mut outcomes = HashMap::new();
        for way in all_ways {
            if !obstacles.contains_key(&way) {
                outcomes.insert(way, RawOutcome::Trying);
            }
        }

        let doctor = Arc::new(Self {
            state: Mutex::new(State {
                environment,
                obstacles,
                outcomes,
                reached: HashMap::new(),
                punched_channels,
                relay_channels,
                finished: false,
                tasks: Vec::new(),
            }),
            listener,
        });

        let initial = doctor.snapshot();
        doctor.listener.changed(initial);

        let mut probes: Vec<(DiagnosisWay, PathSources, u32)> = Vec::new();
        if !addresses.is_empty() {
            probes.push((
                DiagnosisWay::SameNetwork,
                PathSources { addresses, tailscale: None, mailboxes: Vec::new(), servers: vec![], choice: PathChoice::Automatic },
                10_000,
            ));
        }
        if let Some(tailscale) = tailscale {
            probes.push((
                DiagnosisWay::Tailscale,
                PathSources {
                    addresses: Vec::new(),
                    tailscale: Some(tailscale),
                    mailboxes: Vec::new(),
                    servers: vec![],
                    choice: PathChoice::Automatic,
                },
                15_000,
            ));
        }
        if host_key.is_some() && !mailboxes.is_empty() {
            probes.push((
                DiagnosisWay::Punched,
                PathSources {
                    addresses: Vec::new(),
                    tailscale: None,
                    mailboxes: mailboxes.into_iter().map(|item| item.mailbox).collect(),
                    servers,
                    choice: PathChoice::Automatic,
                },
                25_000,
            ));
        }

        if probes.is_empty() {
            let next = {
                let mut state = doctor.locked();
                state.finished = true;
                build_snapshot(&state)
            };
            doctor.listener.changed(next);
            return doctor;
        }

        let remaining = Arc::new(std::sync::atomic::AtomicUsize::new(probes.len()));
        let mut handles = Vec::with_capacity(probes.len());
        for (way, sources, within_ms) in probes {
            let doctor = Arc::clone(&doctor);
            let identity = Arc::clone(&identity);
            let host_key = host_key.clone();
            let remaining = Arc::clone(&remaining);
            let task = tokio::spawn(async move {
                let (kind, stages) = match HostPaths::new(identity, host_key, sources) {
                    Ok(paths) => (paths.reach(within_ms).await, paths.afar_reached()),
                    Err(_) => (None, HashMap::new()),
                };
                let done = remaining.fetch_sub(1, std::sync::atomic::Ordering::AcqRel) == 1;
                let snapshot = {
                    let mut state = doctor.locked();
                    settle(&mut state, way, kind, stages);
                    if done {
                        state.finished = true;
                    }
                    build_snapshot(&state)
                };
                doctor.listener.changed(snapshot);
            });
            handles.push(task.abort_handle());
        }
        doctor.locked().tasks = handles;
        doctor
    }

    /// Updates the OS network and Local Network permission state, re-evaluating silence reasons and verdict immediately.
    pub fn set_environment(&self, environment: DiagnosisEnvironment) {
        let next = {
            let mut state = self.locked();
            if state.environment == environment {
                return;
            }
            state.environment = environment;
            build_snapshot(&state)
        };
        self.listener.changed(next);
    }

    pub fn snapshot(&self) -> DiagnosisSnapshot {
        build_snapshot(&self.locked())
    }

    pub fn stop(&self) {
        self.abort_tasks();
    }
}

impl LinkDoctor {
    fn locked(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn abort_tasks(&self) {
        let tasks = std::mem::take(&mut self.locked().tasks);
        for task in tasks {
            task.abort();
        }
    }
}

fn settle(state: &mut State, way: DiagnosisWay, kind: Option<PathKind>, stages: HashMap<PathChoice, AfarStage>) {
    if way != DiagnosisWay::Punched {
        state.outcomes.insert(way, kind.map_or(RawOutcome::Silent, RawOutcome::Answered));
        return;
    }
    state.reached = stages;
    let punched = kind.filter(|&k| k != PathKind::Relayed);
    state.outcomes.insert(DiagnosisWay::Punched, punched.map_or(RawOutcome::Silent, RawOutcome::Answered));
    if state.outcomes.contains_key(&DiagnosisWay::Relayed) {
        let relayed = match kind {
            Some(PathKind::Relayed) => RawOutcome::Answered(PathKind::Relayed),
            None => RawOutcome::Silent,
            Some(_) => RawOutcome::Unneeded,
        };
        state.outcomes.insert(DiagnosisWay::Relayed, relayed);
    }
}

fn build_snapshot(state: &State) -> DiagnosisSnapshot {
    let ways = [
        DiagnosisWay::SameNetwork,
        DiagnosisWay::Tailscale,
        DiagnosisWay::Punched,
        DiagnosisWay::Relayed,
    ];
    let rows = ways
        .into_iter()
        .map(|way| {
            let row_state = match state.outcomes.get(&way).copied() {
                Some(RawOutcome::Trying) => DiagnosisRowState::Trying,
                Some(RawOutcome::Answered(kind)) => DiagnosisRowState::Answered { kind },
                Some(RawOutcome::Unneeded) => DiagnosisRowState::Unneeded,
                Some(RawOutcome::Silent) => DiagnosisRowState::Silent { reason: silence(state, way) },
                None => DiagnosisRowState::Skipped {
                    obstacle: state.obstacles.get(&way).copied().unwrap_or(DiagnosisObstacle::NoChannel),
                },
            };
            DiagnosisRow { way, state: row_state }
        })
        .collect();
    let verdict = verdict(state);
    DiagnosisSnapshot {
        finished: state.finished,
        verdict,
        opens_settings: verdict.is_some_and(DiagnosisVerdict::opens_settings),
        rows,
    }
}

fn silence(state: &State, way: DiagnosisWay) -> DiagnosisSilence {
    let choice = if way == DiagnosisWay::Relayed { PathChoice::Relayed } else { PathChoice::Automatic };
    let stage = state.reached.get(&choice).copied();
    match (way, stage) {
        (DiagnosisWay::SameNetwork, _) if state.environment.local_network_denied => DiagnosisSilence::LocalNetworkOff,
        (DiagnosisWay::SameNetwork, _) if state.environment.network == DiagnosisNetwork::Other => {
            DiagnosisSilence::NotOnWifi
        }
        (DiagnosisWay::SameNetwork, _) => DiagnosisSilence::NotOnThisNetwork,
        (DiagnosisWay::Tailscale, _) | (_, Some(AfarStage::AwaitingAnswer)) => DiagnosisSilence::NoAnswer,
        (DiagnosisWay::Punched, None) => DiagnosisSilence::NotFound { channels: state.punched_channels.clone() },
        (_, None) => DiagnosisSilence::NotFound { channels: state.relay_channels.clone() },
        (DiagnosisWay::Punched, Some(AfarStage::Gathering)) => DiagnosisSilence::StunUnreachable,
        (_, Some(AfarStage::Gathering)) => DiagnosisSilence::TurnUnreachable,
        (DiagnosisWay::Punched, Some(AfarStage::CheckingPaths)) => DiagnosisSilence::HoleFailed,
        (_, Some(AfarStage::CheckingPaths)) => DiagnosisSilence::RelayNoPath,
    }
}

fn verdict(state: &State) -> Option<DiagnosisVerdict> {
    match state.environment.network {
        DiagnosisNetwork::Offline => return Some(DiagnosisVerdict::Offline),
        DiagnosisNetwork::DataOff => return Some(DiagnosisVerdict::DataOff),
        DiagnosisNetwork::Local | DiagnosisNetwork::Other => {}
    }
    if !state.finished {
        return None;
    }
    let answered: Vec<PathKind> = state
        .outcomes
        .values()
        .filter_map(|outcome| match *outcome {
            RawOutcome::Answered(kind) => Some(kind),
            _ => None,
        })
        .collect();
    if !answered.is_empty() {
        return Some(if answered.iter().all(|&kind| kind == PathKind::Relayed) {
            DiagnosisVerdict::RelayOnly
        } else {
            DiagnosisVerdict::Reachable
        });
    }
    if state.reached.values().any(|&stage| stage == AfarStage::CheckingPaths) {
        return Some(if !state.reached.contains_key(&PathChoice::Relayed) {
            DiagnosisVerdict::NoRelay
        } else {
            DiagnosisVerdict::RelayFailed
        });
    }
    if !state.reached.is_empty() && state.reached.values().all(|&stage| stage == AfarStage::Gathering) {
        return Some(DiagnosisVerdict::ServersBlocked);
    }
    if state.environment.local_network_denied
        && state.environment.network == DiagnosisNetwork::Local
        && state.outcomes.contains_key(&DiagnosisWay::SameNetwork)
    {
        return Some(DiagnosisVerdict::LocalNetworkDenied);
    }
    if state.outcomes.contains_key(&DiagnosisWay::Tailscale)
        || state.reached.values().any(|&stage| stage == AfarStage::AwaitingAnswer)
    {
        return Some(DiagnosisVerdict::Silent);
    }
    if state.outcomes.contains_key(&DiagnosisWay::Punched) {
        return Some(DiagnosisVerdict::NotListed);
    }
    Some(DiagnosisVerdict::NeedsSignIn)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_state() -> State {
        State {
            environment: DiagnosisEnvironment { network: DiagnosisNetwork::Local, local_network_denied: false },
            obstacles: HashMap::new(),
            outcomes: HashMap::new(),
            reached: HashMap::new(),
            punched_channels: vec!["iCloud".into(), "Cloudflare".into()],
            relay_channels: vec!["Cloudflare".into()],
            finished: true,
            tasks: Vec::new(),
        }
    }

    #[test]
    fn offline_overrides_unfinished_probes() {
        let mut state = base_state();
        state.finished = false;
        state.environment.network = DiagnosisNetwork::Offline;
        assert_eq!(verdict(&state), Some(DiagnosisVerdict::Offline));
    }

    #[test]
    fn afar_punched_marks_relay_unneeded_and_verdict_reachable() {
        let mut state = base_state();
        state.outcomes.insert(DiagnosisWay::Punched, RawOutcome::Trying);
        state.outcomes.insert(DiagnosisWay::Relayed, RawOutcome::Trying);
        let mut stages = HashMap::new();
        stages.insert(PathChoice::Automatic, AfarStage::CheckingPaths);
        settle(&mut state, DiagnosisWay::Punched, Some(PathKind::Punched), stages);
        assert_eq!(state.outcomes[&DiagnosisWay::Punched], RawOutcome::Answered(PathKind::Punched));
        assert_eq!(state.outcomes[&DiagnosisWay::Relayed], RawOutcome::Unneeded);
        assert_eq!(verdict(&state), Some(DiagnosisVerdict::Reachable));
    }

    #[test]
    fn afar_relayed_marks_punched_silent_and_verdict_relay_only() {
        let mut state = base_state();
        state.outcomes.insert(DiagnosisWay::Punched, RawOutcome::Trying);
        state.outcomes.insert(DiagnosisWay::Relayed, RawOutcome::Trying);
        let mut stages = HashMap::new();
        stages.insert(PathChoice::Automatic, AfarStage::CheckingPaths);
        stages.insert(PathChoice::Relayed, AfarStage::CheckingPaths);
        settle(&mut state, DiagnosisWay::Punched, Some(PathKind::Relayed), stages);
        assert_eq!(state.outcomes[&DiagnosisWay::Punched], RawOutcome::Silent);
        assert_eq!(silence(&state, DiagnosisWay::Punched), DiagnosisSilence::HoleFailed);
        assert_eq!(state.outcomes[&DiagnosisWay::Relayed], RawOutcome::Answered(PathKind::Relayed));
        assert_eq!(verdict(&state), Some(DiagnosisVerdict::RelayOnly));
    }
}
