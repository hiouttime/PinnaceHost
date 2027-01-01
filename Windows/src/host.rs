//! The PC as devices see it: what `hello` says of it, its preview and launcher, and its updates. The connections
//! themselves run in the shared host (`pinnace_host_common`).

use std::sync::Arc;
use std::time::Instant;

use pinnace_core::wire::UpdateStage;
use pinnace_host_common::agents::{AgentReplySink, DefaultAgentPlatform};
use pinnace_host_common::{Common, Link, Reply, Start, Surroundings, Trust, missing_icons};
use pinnace_protocol::codec::{
    Blob, ControlResponse, Failure, HostFeature, HostInfo, HostPlatform, HostUser, SessionOptions, SessionRole,
    UnlockMethod,
};
use tokio::sync::mpsc;
use tokio::task::spawn_blocking;

use crate::hardware::Com;
use crate::hub::Hub;
use crate::session::{Event, Session};
use crate::system;
use crate::updater::Updater;

pub struct Pc {
    pub common: Common,
    pub computer_name: String,
    user_name: String,
    /// The stage every session shows, and who operates the PC.
    pub hub: Arc<Hub>,
    pub updater: Arc<Updater>,
}

impl Pc {
    pub fn new(key: String, trust: Arc<Trust>, computer_name: String, user_name: String) -> Arc<Self> {
        let hub = Hub::new();
        Arc::new(Pc {
            updater: Updater::new(Arc::clone(&hub), Arc::clone(&trust)),
            common: Common::new(key, trust, Arc::new(DefaultAgentPlatform)),
            computer_name,
            user_name,
            hub,
        })
    }

    /// Whose login password the PC takes. The system service's host serves whoever is signed in at the console, which
    /// changes as people sign in and out.
    pub fn signed_in_user(&self) -> HostUser {
        let name = if system::is_agent() { system::user_name() } else { self.user_name.clone() };
        HostUser {
            name,
            picture: None,
            computer_name: self.computer_name.clone(),
            method: UnlockMethod::Password,
            passwordless: system::has_no_password(),
        }
    }

    pub fn locked_user(&self) -> Option<HostUser> {
        system::screen_locked().then(|| self.signed_in_user())
    }
}

impl pinnace_host_common::Host for Pc {
    type Session = Session;

    fn common(&self) -> &Common {
        &self.common
    }

    async fn describe(&self, key: &str) -> HostInfo {
        HostInfo {
            computer_name: self.computer_name.clone(),
            platform: HostPlatform::Windows,
            version: env!("CARGO_PKG_VERSION").to_owned(),
            features: features(),
            agent_providers: self.common.agents.installed_providers(),
            controller: self.hub.operating_name(key),
            locked: self.locked_user(),
            update: self.updater.available(),
            portholes: vec![],
        }
    }

    async fn user(&self) -> HostUser {
        self.signed_in_user()
    }

    async fn locked(&self) -> Option<HostUser> {
        self.locked_user()
    }

    async fn preview(&self) -> Vec<u8> {
        spawn_blocking(crate::preview::jpeg).await.ok().flatten().unwrap_or_default()
    }

    async fn launcher(&self, cached_icons: Vec<String>, reply: Reply) {
        let scale = self.hub.scale();
        let sent = spawn_blocking(move || {
            let _com = Com::single_threaded();
            send_launcher(scale, cached_icons, &reply);
        });
        let _ = sent.await;
    }

    async fn begin(
        self: Arc<Self>,
        link: Link<Event>,
        options: SessionOptions,
        role: SessionRole,
    ) -> Result<(Session, Start), Failure> {
        Session::begin(self, link, options, role).await
    }

    async fn update(&self, key: String, stages: mpsc::UnboundedSender<UpdateStage>) {
        let updater = Arc::clone(&self.updater);
        let updating = spawn_blocking(move || {
            updater.install_for(&key, |stage| {
                let _ = stages.send(stage);
            });
        });
        let _ = updating.await;
    }
}

impl Surroundings for Pc {
    fn name(&self) -> String {
        self.computer_name.clone()
    }

    fn kind(&self) -> &'static str {
        "PC"
    }

    fn addresses(&self) -> Vec<String> {
        crate::advertise::published_addresses()
    }

    fn open_page(&self, url: &str) {
        if let Err(error) = system::open_for_user(url) {
            log::warn!("Couldn't open the sign-in page: {error}");
        }
    }
}

/// What this host offers in `hello`: unlocking the screen only from the system service's process, which alone reaches
/// the lock screen, the microphone only while there is a virtual USB controller to plug it into, and the camera only
/// where the installer registered what shows it.
fn features() -> Vec<HostFeature> {
    let mut features = vec![HostFeature::Launcher, HostFeature::MenuBar, HostFeature::TextInput, HostFeature::Audio];
    if system::is_agent() {
        features.push(HostFeature::Unlock);
    }
    if crate::microphone::is_installed() {
        features.push(HostFeature::Microphone);
    }
    if crate::camera::is_installed() {
        features.push(HostFeature::Camera);
    }
    features
}

/// The lists first, then the icons the device doesn't have, then the windows' previews, which take longest.
fn send_launcher(scale: f64, cached_icons: Vec<String>, reply: &Reply) {
    let start = Instant::now();
    let (apps, mut icons) = crate::apps::list();
    let contents = crate::launcher::contents(scale, apps);
    let missing = missing_icons(&contents, cached_icons);
    let windows: Vec<u32> = contents.windows.iter().map(|window| window.id).collect();
    log::info!(
        "Launcher: {} windows, {} on the taskbar, {} apps in {:?}, {} icons to send",
        windows.len(),
        contents.dock.len(),
        contents.apps.len(),
        start.elapsed(),
        missing.len()
    );
    reply.control(ControlResponse::Launcher(contents));
    for path in missing {
        if reply.is_gone() {
            return;
        }
        if let Some(png) = icons.icon(&path) {
            reply.blob(Blob::AppIcon { path, png });
        }
    }
    for id in windows {
        if reply.is_gone() {
            return;
        }
        if let Some(jpeg) = crate::launcher::thumbnail_jpeg(id) {
            reply.blob(Blob::WindowThumbnail { id, jpeg });
        }
    }
    log::info!("Launcher: pictures by {:?}", start.elapsed());
}
