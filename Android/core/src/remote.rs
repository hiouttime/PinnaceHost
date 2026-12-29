//! The ways other devices reach this one, for the app's connection section to show and change: its own addresses,
//! Tailscale and the person's Cloudflare account (section 11, both the shared host's), and what its network lets
//! through.

use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use nix::net::if_::InterfaceFlags;
use pinnace_core::cloudflare::RedirectPage;
use pinnace_core::tailnet::Problem;
use pinnace_core::transport::Answerer;
use pinnace_protocol::cloudflare::{CloudflareError, CloudflareUsage, RemoteFailure, RemotePhase};
use pinnace_protocol::nat::{NatKind, probe_nat};
use pinnace_host_common::{CloudflareAccess, Connections, Servers, Surroundings, TailnetAccess, TailnetPhase, Vault};
use serde::{Deserialize, Serialize};

const HIDDEN_FILE: &str = "hidden-addresses.txt";

#[derive(Serialize)]
pub struct State {
    addresses: Vec<Address>,
    tailscale: Tailscale,
    /// None in a build that has no sign-in to Cloudflare.
    cloudflare: Option<Cloudflare>,
    /// What the network lets through, none while it is probed.
    nat: Option<&'static str>,
    /// The STUN and TURN servers of the person's own, one to a line.
    servers: String,
    /// The line that isn't a server, of those the app gave last.
    servers_invalid: Option<String>,
}

#[derive(Serialize)]
struct Address {
    ip: String,
    /// Whether devices are given it, as through Cloudflare.
    shown: bool,
}

#[derive(Serialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
enum Tailscale {
    Off { failure: Option<Failure> },
    /// `page` is where the person signs in: none before the server gave it, and none again once they did.
    SigningIn { page: Option<String> },
    On { connected: bool, account: String, ip: String, peers: u32, failure: Option<Failure> },
}

#[derive(Serialize)]
struct Cloudflare {
    phase: &'static str,
    /// Where the person signs in, for as long as that is waited for.
    page: Option<String>,
    /// The account's name, while on.
    account: Option<String>,
    /// What the account used of its plan, once the app asked and it was read.
    usage: Option<CloudflareUsage>,
    usage_failure: Option<Failure>,
    failure: Option<StepFailure>,
}

/// What went wrong, for the app to word, and its detail in the service's own words or the log's English.
#[derive(Debug, PartialEq, Serialize)]
struct Failure {
    error: &'static str,
    detail: String,
}

/// What went wrong last with Cloudflare, and at which step.
#[derive(Serialize)]
struct StepFailure {
    step: &'static str,
    #[serde(flatten)]
    failure: Failure,
}

#[derive(Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum Command {
    ShowAddress { ip: String, shown: bool },
    /// At Tailscale, or at a control server of the person's own; with an auth key, or else at the page the state has.
    TailscaleSignIn { server: Option<String>, auth_key: Option<String> },
    /// Also stops a sign-in under way.
    TailscaleSignOut,
    /// Shows what turning Cloudflare on makes in the account; `CloudflareTurnOn` agrees to it.
    CloudflareConfirm,
    CloudflareTurnOn,
    CloudflareCancel,
    CloudflareTurnOff { delete_database: bool },
    /// Reads what the account used of its plan, for the state to have.
    CloudflareUsage,
    ProbeNetwork,
    /// Takes the servers in `text`, one to a line, in place of those before.
    SetServers { text: String },
}

pub struct Reach {
    device: Arc<Device>,
    tailnet: Arc<TailnetAccess>,
    /// None in a build without a Cloudflare OAuth client of its own.
    cloudflare: Option<Arc<CloudflareAccess>>,
    /// None while the network is probed.
    nat: Mutex<Option<NatKind>>,
    servers: Arc<Servers>,
    servers_invalid: Mutex<Option<String>>,
}

impl Reach {
    /// Resumes Tailscale and Cloudflare where they were signed in before, and probes the network.
    pub fn start(
        name: String,
        key: String,
        page: RedirectPage,
        answerer: Answerer,
        servers: Arc<Servers>,
        connections: Arc<Connections>,
        vault: Arc<dyn Vault>,
    ) -> Arc<Self> {
        let device = Arc::new(Device { name, vault: Arc::clone(&vault) });
        let tailnet = TailnetAccess::start(Some(answerer.clone()), device.clone(), Arc::clone(&vault));
        let client_id = option_env!("PINNACE_CLOUDFLARE_CLIENT_ID").map(str::to_owned);
        let cloudflare =
            CloudflareAccess::start(client_id, key, page, Some(answerer), servers.clone(), connections, device.clone(), vault);
        let reach = Arc::new(Reach {
            device,
            tailnet,
            cloudflare,
            nat: Mutex::new(Some(NatKind::Unknown)),
            servers,
            servers_invalid: Mutex::default(),
        });
        reach.probe();
        reach
    }

    pub fn state(&self) -> State {
        let hidden = self.device.hidden();
        let address = |ip: String| Address { shown: !hidden.contains(&ip), ip };
        State {
            addresses: self.device.local_addresses().into_iter().map(address).collect(),
            tailscale: tailscale(self.tailnet.phase()),
            cloudflare: self.cloudflare.as_ref().map(|access| {
                cloudflare(access.remote.phase(), access.page(), access.usage(), access.remote.failure())
            }),
            nat: self.nat().map(|kind| match kind {
                NatKind::Open => "open",
                NatKind::Cone => "cone",
                NatKind::Symmetric => "symmetric",
                NatKind::Unknown => "unknown",
                NatKind::Blocked => "blocked",
            }),
            servers: self.servers.lines().join("\n"),
            servers_invalid: self.servers_invalid.lock().unwrap_or_else(PoisonError::into_inner).clone(),
        }
    }

    pub fn run(self: &Arc<Self>, command: Command) {
        match command {
            Command::ShowAddress { ip, shown } => {
                self.device.show(ip, shown);
                self.on_cloudflare(|access| access.remote.relist());
            }
            Command::TailscaleSignIn { server, auth_key } => {
                self.tailnet.sign_in(server, auth_key);
                let tailnet = Arc::clone(&self.tailnet);
                tokio::spawn(async move {
                    let shown = page_done(|| match tailnet.phase() {
                        TailnetPhase::SigningIn { page } => Some(page),
                        _ => None,
                    })
                    .await;
                    // Whoever left the page alone until it timed out is likely in another app by now.
                    let timed_out =
                        matches!(tailnet.phase(), TailnetPhase::Off { problem: Some(Problem::LoginTimedOut) });
                    if shown && !timed_out {
                        show_app().await;
                    }
                });
            }
            Command::TailscaleSignOut => self.tailnet.sign_out(),
            Command::CloudflareConfirm => self.on_cloudflare(|access| access.remote.confirm()),
            Command::CloudflareTurnOn => self.on_cloudflare(|access| {
                access.turn_on();
                let access = Arc::clone(access);
                tokio::spawn(async move {
                    let signing_in = || (access.remote.phase() == RemotePhase::SigningIn).then(|| access.page());
                    if page_done(signing_in).await {
                        show_app().await;
                    }
                });
            }),
            Command::CloudflareCancel => self.on_cloudflare(|access| access.remote.cancel()),
            Command::CloudflareTurnOff { delete_database } => {
                self.on_cloudflare(|access| Arc::clone(&access.remote).turn_off(delete_database));
            }
            Command::CloudflareUsage => self.on_cloudflare(CloudflareAccess::read_usage),
            Command::ProbeNetwork => self.probe(),
            Command::SetServers { text } => {
                *self.servers_invalid.lock().unwrap_or_else(PoisonError::into_inner) = self.servers.set(&text).err();
            }
        }
    }

    /// Does what the app asks of Cloudflare; it asks nothing in a build without it.
    fn on_cloudflare(&self, action: impl FnOnce(&Arc<CloudflareAccess>)) {
        if let Some(access) = &self.cloudflare {
            action(access);
        }
    }

    /// Finds out what the network lets through, unless that is under way.
    fn probe(self: &Arc<Self>) {
        if self.nat().take().is_none() {
            return;
        }
        let reach = Arc::clone(self);
        tokio::spawn(async move {
            let kind = match probe_nat().await {
                Ok(report) => report.kind,
                Err(error) => {
                    log::warn!("Couldn't probe the network: {error}");
                    NatKind::Unknown
                }
            };
            *reach.nat() = Some(kind);
        });
    }

    fn nat(&self) -> MutexGuard<'_, Option<NatKind>> {
        self.nat.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Waits until the person is through with a sign-in's page, or the sign-in is over, and says whether there was a page.
/// `sign_in` gives none once it is over, and until then its page, if it has one.
async fn page_done(sign_in: impl Fn() -> Option<Option<String>>) -> bool {
    let mut ticks = tokio::time::interval(Duration::from_secs(1));
    while sign_in() == Some(None) {
        ticks.tick().await;
    }
    let shown = sign_in().is_some();
    while sign_in().flatten().is_some() {
        ticks.tick().await;
    }
    shown
}

/// Brings the app's own screen back to the front, which closes the page it opened over it. Android freezes an app that
/// is behind another's screen, and doesn't let it come forward by itself, so the app can't see to that.
async fn show_app() {
    let start = ["start", "-n", "app.pinnace.host/.Home", "--activity-clear-top", "--activity-single-top"];
    let output = tokio::process::Command::new("/system/bin/am").args(start).output().await;
    log::info!("Showed the app after a sign-in: {output:?}");
}

struct Device {
    name: String,
    vault: Arc<dyn Vault>,
}

impl Device {
    /// The IPv4 addresses on links that broadcast, Wi-Fi's first. A cellular link and a VPN's don't, and no phone on
    /// the device's network reaches it at theirs.
    fn local_addresses(&self) -> Vec<String> {
        let interfaces = match nix::ifaddrs::getifaddrs() {
            Ok(interfaces) => interfaces,
            Err(error) => {
                log::warn!("Couldn't read the device's addresses: {error}");
                return Vec::new();
            }
        };
        let network = InterfaceFlags::IFF_UP | InterfaceFlags::IFF_RUNNING | InterfaceFlags::IFF_BROADCAST;
        let mut found: Vec<_> = interfaces
            .filter(|interface| interface.flags.contains(network))
            .filter_map(|interface| {
                let ip = Ipv4Addr::from(interface.address?.as_sockaddr_in()?.ip());
                (!ip.is_link_local()).then_some((interface.interface_name, ip))
            })
            .collect();
        found.sort_by_key(|(name, _)| !name.starts_with("wlan"));
        found.into_iter().map(|(_, ip)| ip.to_string()).collect()
    }

    /// The addresses the person keeps from devices.
    fn hidden(&self) -> Vec<String> {
        let saved = self.vault.read(HIDDEN_FILE).unwrap_or_default();
        String::from_utf8_lossy(&saved).lines().map(str::to_owned).collect()
    }

    fn show(&self, ip: String, shown: bool) {
        let mut hidden = self.hidden();
        hidden.retain(|kept| *kept != ip);
        if !shown {
            hidden.push(ip);
        }
        if let Err(error) = self.vault.write(HIDDEN_FILE, hidden.join("\n").as_bytes()) {
            log::error!("Couldn't save which addresses devices are given: {error}");
        }
    }
}

impl Surroundings for Device {
    fn name(&self) -> String {
        self.name.clone()
    }

    fn kind(&self) -> &'static str {
        "Android"
    }

    fn addresses(&self) -> Vec<String> {
        let hidden = self.hidden();
        self.local_addresses().into_iter().filter(|ip| !hidden.contains(ip)).collect()
    }
}

fn tailscale(phase: TailnetPhase) -> Tailscale {
    match phase {
        TailnetPhase::Off { problem } => Tailscale::Off { failure: problem.map(tailscale_failure) },
        TailnetPhase::SigningIn { page } => Tailscale::SigningIn { page },
        TailnetPhase::On(status) => Tailscale::On {
            connected: status.connected,
            account: status.account,
            ip: status.ipv4,
            peers: status.peer_count,
            failure: status.problem.filter(|_| !status.connected).map(tailscale_failure),
        },
    }
}

fn tailscale_failure(problem: Problem) -> Failure {
    let (error, detail) = match problem {
        Problem::NodeRemoved => ("node_removed", String::new()),
        Problem::KeyExpired => ("key_expired", String::new()),
        Problem::NoLoginLink => ("no_login_link", String::new()),
        Problem::LoginTimedOut => ("login_timed_out", String::new()),
        Problem::LoginEnded => ("login_ended", String::new()),
        Problem::BadState { detail } => ("bad_state", detail),
        Problem::Refused { message } => ("refused", message),
        Problem::Other { detail } => ("other", detail),
    };
    Failure { error, detail }
}

fn cloudflare(
    phase: RemotePhase,
    page: Option<String>,
    usage: Option<Result<CloudflareUsage, CloudflareError>>,
    failure: Option<RemoteFailure>,
) -> Cloudflare {
    let (phase, account) = match phase {
        RemotePhase::Off => ("off", None),
        RemotePhase::Confirming => ("confirming", None),
        RemotePhase::SigningIn => ("signing_in", None),
        RemotePhase::SettingUp => ("setting_up", None),
        RemotePhase::On { account_name } => ("on", Some(account_name)),
        RemotePhase::TurningOff => ("turning_off", None),
    };
    let (usage, usage_failure) = match usage {
        Some(Ok(usage)) => (Some(usage), None),
        Some(Err(error)) => (None, Some(cloudflare_failure(error))),
        None => (None, None),
    };
    let failure = failure.map(|failure| {
        let (step, error) = match failure {
            RemoteFailure::TurnOn { error } => ("turn_on", error),
            RemoteFailure::TearDown { error } => ("tear_down", error),
            RemoteFailure::Check { error } => ("check", error),
            RemoteFailure::Stopped { error } => ("stopped", error),
        };
        StepFailure { step, failure: cloudflare_failure(error) }
    });
    Cloudflare { phase, page, account, usage, usage_failure, failure }
}

fn cloudflare_failure(error: CloudflareError) -> Failure {
    let (error, detail) = match error {
        CloudflareError::Denied { reason } => ("denied", reason),
        CloudflareError::Malformed { detail } => ("malformed", detail),
        CloudflareError::NoRefreshToken => ("no_refresh_token", String::new()),
        CloudflareError::SignInExpired { reason } => ("sign_in_expired", reason),
        CloudflareError::NoAccount => ("no_account", String::new()),
        CloudflareError::Network { detail } => ("network", detail),
    };
    Failure { error, detail }
}

#[cfg(test)]
mod tests {
    use pinnace_core::tailnet::TailnetStatus;
    use serde_json::json;

    use pinnace_protocol::cloudflare::{UsageKind, UsageMeter};
    use super::*;

    /// The app reads these by name (Connection.kt).
    #[test]
    fn tailscale_goes_to_the_app_as_it_reads_it() {
        let read = |phase| serde_json::to_value(tailscale(phase)).unwrap();
        assert_eq!(read(TailnetPhase::Off { problem: None }), json!({ "phase": "off", "failure": null }));
        assert_eq!(
            read(TailnetPhase::Off { problem: Some(Problem::Refused { message: "not here".into() }) }),
            json!({ "phase": "off", "failure": { "error": "refused", "detail": "not here" } }),
        );
        assert_eq!(
            read(TailnetPhase::SigningIn { page: Some("https://example.com".into()) }),
            json!({ "phase": "signing_in", "page": "https://example.com" }),
        );
        let status = TailnetStatus {
            connected: true,
            account: "a@example.com".into(),
            ipv4: "100.64.0.1".into(),
            peer_count: 2,
            ..Default::default()
        };
        assert_eq!(
            read(TailnetPhase::On(status)),
            json!({
                "phase": "on",
                "connected": true,
                "account": "a@example.com",
                "ip": "100.64.0.1",
                "peers": 2,
                "failure": null,
            }),
        );
    }

    #[test]
    fn cloudflare_goes_to_the_app_as_it_reads_it() {
        let failure = RemoteFailure::TurnOn { error: CloudflareError::Denied { reason: "access_denied".into() } };
        assert_eq!(
            serde_json::to_value(cloudflare(RemotePhase::Off, None, None, Some(failure))).unwrap(),
            json!({
                "phase": "off",
                "page": null,
                "account": null,
                "usage": null,
                "usage_failure": null,
                "failure": { "step": "turn_on", "error": "denied", "detail": "access_denied" },
            }),
        );
        let meter = UsageMeter { kind: UsageKind::D1Reads, used: 1, limit: 2, resets: 3 };
        let usage = CloudflareUsage { free: vec![meter], workers_paid: Vec::new() };
        let on = RemotePhase::On { account_name: "Mine".into() };
        assert_eq!(
            serde_json::to_value(cloudflare(on, None, Some(Ok(usage)), None)).unwrap(),
            json!({
                "phase": "on",
                "page": null,
                "account": "Mine",
                "usage": {
                    "free": [{ "kind": "d1_reads", "used": 1, "limit": 2, "resets": 3 }],
                    "workers_paid": [],
                },
                "usage_failure": null,
                "failure": null,
            }),
        );
    }

    #[test]
    fn an_address_the_person_hides_is_not_given_to_devices() {
        let folder = std::env::temp_dir().join(format!("pinnace-hidden-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let device = Device { name: String::new(), vault: Arc::new(crate::vault::Folder(folder.clone())) };
        device.show("192.0.2.1".into(), false);
        device.show("192.0.2.2".into(), false);
        assert_eq!(device.hidden(), ["192.0.2.1", "192.0.2.2"]);
        for ip in device.local_addresses() {
            device.show(ip, false);
        }
        assert!(device.addresses().is_empty());
        device.show("192.0.2.1".into(), true);
        assert!(!device.hidden().contains(&"192.0.2.1".into()));
        std::fs::remove_dir_all(folder).unwrap();
    }
}
