//! A host written in Swift or Kotlin, over `pinnace_host_common`: the app brings its platform as a `HostPlatform` and
//! the `HostSession`s it begins, and every connection, pairing and session runs as on the hosts written in Rust.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};

use pinnace_core::wire::UpdateStage;
use pinnace_host_common as common;
use pinnace_host_common::Service;
use pinnace_host_common::agents::AgentReplySink;
use pinnace_protocol::codec::{
    AudioCodec, Blob, CameraWant, ClientInfo, ControlRequest, ControlResponse, Controller, DeviceKind, DisplaySize,
    Failure, FileMessage, HostInfo, HostUser, InputEvent, PairingAdvert, ReceiverReport, SessionOptions, SessionRole,
    TunnelMessage, UnlockFailure, VideoCodec,
};
use tokio::sync::{Mutex, mpsc, oneshot, watch};

use crate::agents::{AgentPlatform, ForeignPlatform};
use crate::trust::{ForeignLoginPassword, LoginPassword, PairingWindow};
use crate::{Identity, RUNTIME, on_runtime};

/// Where the host keeps its few small files, sealed to it.
#[uniffi::export(with_foreign)]
pub trait HostVault: Send + Sync {
    fn read(&self, name: String) -> Option<Vec<u8>>;
    fn write(&self, name: String, bytes: Vec<u8>) -> bool;
}

struct ForeignVault(Arc<dyn HostVault>);

impl common::Vault for ForeignVault {
    fn read(&self, name: &str) -> Option<Vec<u8>> {
        self.0.read(name.to_owned())
    }

    fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
        if self.0.write(name.to_owned(), bytes.to_vec()) { Ok(()) } else { Err(std::io::Error::other("the vault is shut")) }
    }
}

#[uniffi::remote(Enum)]
pub enum Service {
    Tailscale,
    Cloudflare,
}

/// A device that gave the host's password once.
#[derive(Debug, Clone, uniffi::Record)]
pub struct ApprovedDevice {
    pub key: String,
    /// As the host shows it, and as it calls itself.
    pub name: String,
    pub own_name: String,
    pub kind: DeviceKind,
    /// What it was seen signed in to.
    pub services: Vec<Service>,
}

/// Which devices may connect, and the pairing window.
#[derive(uniffi::Object)]
pub struct HostTrust {
    trust: Arc<common::Trust>,
    window: Mutex<watch::Receiver<Option<PairingWindow>>>,
    devices: Mutex<watch::Receiver<()>>,
}

#[uniffi::export]
impl HostTrust {
    #[uniffi::constructor]
    pub fn load(vault: Arc<dyn HostVault>, login: Arc<dyn LoginPassword>) -> Arc<Self> {
        let trust = common::Trust::load(Arc::new(ForeignVault(vault)), Arc::new(ForeignLoginPassword(login)));
        let (window, devices) = (Mutex::new(trust.subscribe_window()), Mutex::new(trust.subscribe_devices()));
        Arc::new(HostTrust { trust, window, devices })
    }

    /// Returns when what this shows changed since it last returned.
    pub async fn changed(&self) {
        on_runtime(async {
            let (mut window, mut devices) = (self.window.lock().await, self.devices.lock().await);
            tokio::select! {
                _ = window.changed() => {}
                _ = devices.changed() => {}
            }
        })
        .await;
    }

    pub fn approved(&self) -> Vec<ApprovedDevice> {
        let device = |device: common::Approved| ApprovedDevice {
            name: device.shown_name().to_owned(),
            kind: device.kind,
            own_name: device.name,
            key: device.key,
            services: device.services,
        };
        self.trust.approved().into_iter().map(device).collect()
    }

    pub fn rename(&self, key: String, name: String) {
        self.trust.rename(&key, &name);
    }

    pub fn remove(&self, key: String) {
        self.trust.remove(&key);
    }

    /// The device with `key` came by `service`.
    pub fn seen_on(&self, key: String, service: Service) {
        self.trust.seen_on(&key, service);
    }

    /// The device whose password is being checked now.
    pub fn checking(&self) -> Option<ClientInfo> {
        self.trust.checking()
    }

    /// The pairing window, `None` while it is closed.
    pub fn window(&self) -> Option<PairingWindow> {
        self.trust.window()
    }

    pub fn open_pairing_window(&self) {
        self.trust.open_pairing_window();
    }

    pub fn close_pairing_window(&self) {
        self.trust.close_pairing_window();
    }

    /// Checks the password the device with `key` gives to unlock the screen: why it isn't to be typed, or `None`.
    pub async fn check_unlock(&self, key: String, password: String) -> Option<UnlockFailure> {
        on_runtime(self.trust.check_unlock(&key, password)).await.err()
    }
}

/// Sends one device answers to what it asked.
#[derive(uniffi::Object)]
pub struct HostReply(common::Reply);

#[uniffi::export]
impl HostReply {
    pub fn control(&self, response: ControlResponse) {
        self.0.control(response);
    }

    pub fn blob(&self, blob: Blob) {
        self.0.blob(blob);
    }
}

/// A session's connection. What it sends before the device heard the session's start waits for that.
#[derive(uniffi::Object)]
pub struct SessionLink(common::Link<()>);

#[uniffi::export]
impl SessionLink {
    pub fn id(&self) -> u64 {
        self.0.id
    }

    pub fn key(&self) -> String {
        self.0.key.clone()
    }

    /// The device's name as the host shows it, empty when it knows none.
    pub fn name(&self) -> String {
        self.0.name.clone()
    }

    pub fn control(&self, response: ControlResponse) {
        self.0.tell.response(response);
    }

    pub fn blob(&self, blob: Blob) {
        self.0.tell.blob(blob);
    }

    /// Ends the session, telling the device why.
    pub fn fail(&self, failure: Failure) {
        self.0.tell.failed(failure);
    }

    /// Asks for the device's camera, or no more of it.
    pub fn want_camera(&self, camera: Option<CameraWant>) {
        self.0.tell.want_camera(camera);
    }

    pub fn want_microphone(&self, wanted: bool) {
        self.0.tell.want_microphone(wanted);
    }

    /// Whether the stage shows a window for the device, as `controller` tells.
    pub fn set_shows_window(&self, shows: bool) {
        self.0.shows_window.store(shows, Ordering::Relaxed);
    }

    /// Sends a packet of the host's sound, dropped when the network is behind.
    pub fn send_audio(&self, packet: Vec<u8>) {
        self.0.media.send_audio(packet);
    }

    /// Sends an encoded picture's units, each after its length. False when it was dropped, as the network is behind: the
    /// next picture has to be a keyframe.
    pub fn send_video(&self, keyframe: bool, units: Vec<u8>) -> bool {
        self.0.media.try_send_video(keyframe, &units).is_ok()
    }

    /// Bytes of video on the way, and how large that may grow before an encoder at `bitrate` waits.
    pub fn video_in_flight(&self) -> u64 {
        self.0.media.path.video_in_flight() as u64
    }

    pub fn video_room(&self, bitrate: i64) -> u64 {
        self.0.media.path.video_room(bitrate.unsigned_abs()) as u64
    }

    pub fn path_queue_ms(&self) -> Option<u32> {
        self.0.media.path.path_queue_ms()
    }
}

/// Where a host keeps the files its device sends that have no other place. Called from threads of the files' own.
#[uniffi::export(with_foreign)]
pub trait HostDownloads: Send + Sync {
    /// Whether the host may keep files there, asked before one comes: the first look may wait for the person at the host
    /// to allow it.
    fn is_open(&self) -> bool;
    /// Moves the file or folder at `path` there as `name`, or with a number added, and answers the name it got.
    fn keep(&self, path: String, name: String) -> Option<String>;
}

struct ForeignDownloads(Arc<dyn HostDownloads>);

impl common::Downloads for ForeignDownloads {
    fn is_open(&self) -> bool {
        self.0.is_open()
    }

    fn keep(&self, path: &Path, name: String) -> Option<String> {
        self.0.keep(path.to_string_lossy().into_owned(), name)
    }
}

/// The files crossing a session's connection, either way (`pinnace_host_common::Files`).
#[derive(uniffi::Object)]
pub struct HostFiles(common::Files);

#[uniffi::export]
impl HostFiles {
    #[uniffi::constructor]
    pub fn new(link: Arc<SessionLink>, downloads: Arc<dyn HostDownloads>) -> Arc<Self> {
        Arc::new(HostFiles(common::Files::new(link.0.id, link.0.reply.clone(), Arc::new(ForeignDownloads(downloads)))))
    }

    /// Takes a step the device sent.
    pub fn receive(&self, message: FileMessage) {
        self.0.receive(message);
    }

    /// Tells the device that its pointer drags the files and folders at `paths` here. It is sent each it asks for.
    pub fn drag(&self, paths: Vec<String>) {
        self.0.drag(paths.into_iter().map(PathBuf::from).collect());
    }

    /// Tells the device that the files and folders at `paths` were copied here, with `text` for a pasteboard that takes no
    /// files. It is sent each it asks for.
    pub fn copy(&self, text: String, paths: Vec<String>) {
        self.0.copy(text, paths.into_iter().map(PathBuf::from).collect());
    }

    /// Where the file is that the device was told of as `transfer`; none for one of the device's own.
    pub fn offered(&self, transfer: u32) -> Option<String> {
        Some(self.0.offered(transfer)?.to_string_lossy().into_owned())
    }

    /// Where the files are that the device sent to be pasted as `transfers`; none unless all of them came.
    pub fn pasted(&self, transfers: Vec<u32>) -> Option<Vec<String>> {
        Some(self.0.pasted(&transfers)?.iter().map(|path| path.to_string_lossy().into_owned()).collect())
    }

    /// Takes a file the device let go of here, by its number in the drag, to `path`, where nothing is yet, or without one
    /// to Downloads. Answers the name it has there, none if not all of it came.
    pub async fn fetch(&self, transfer: u32, path: Option<String>) -> Option<String> {
        let (answer, fetched) = oneshot::channel();
        self.0.fetch(transfer, path.map(PathBuf::from), move |name| drop(answer.send(name)));
        fetched.await.ok().flatten()
    }

    /// Gives up every file still going, as the connection ended.
    pub fn stop(&self) {
        self.0.stop();
    }
}

/// A connection that may carry the host's developer tools to its device (section 8).
#[derive(uniffi::Object)]
pub struct HostBridge(common::Bridge);

#[uniffi::export]
impl HostBridge {
    pub fn id(&self) -> u64 {
        self.0.id
    }

    pub fn key(&self) -> String {
        self.0.key.clone()
    }

    pub fn address(&self) -> String {
        self.0.address.clone()
    }

    /// Sends `message` after everything else, returning once it is on its way: false once the device has gone.
    pub async fn send(&self, message: TunnelMessage) -> bool {
        on_runtime(self.0.send(message)).await
    }
}

/// Hears how an update goes.
#[derive(uniffi::Object)]
pub struct UpdateReport(mpsc::UnboundedSender<UpdateStage>);

#[uniffi::export]
impl UpdateReport {
    pub fn send(&self, stage: UpdateStage) {
        let _ = self.0.send(stage);
    }
}

/// What a session begins with.
#[derive(uniffi::Record)]
pub struct BegunSession {
    pub session: Arc<dyn HostSession>,
    pub display: DisplaySize,
    pub video_codec: VideoCodec,
    pub audio_codec: AudioCodec,
    pub controller: Controller,
}

/// Why a session couldn't begin.
#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum SessionError {
    #[error("{failure:?}")]
    Failed { failure: Failure },
}

impl From<uniffi::UnexpectedUniFFICallbackError> for SessionError {
    fn from(error: uniffi::UnexpectedUniFFICallbackError) -> Self {
        SessionError::Failed { failure: Failure::Other { detail: error.reason } }
    }
}

/// The app's side of a host. Called from the core's threads.
#[uniffi::export(with_foreign)]
#[async_trait::async_trait]
pub trait HostPlatform: Send + Sync {
    /// What `hello` tells the device with `key`. The agent providers are the core's to fill in.
    async fn describe(&self, key: String) -> HostInfo;
    /// Whether the unknown device with `key` is the owner's own, which gives the password without a code.
    async fn is_on_account(&self, key: String) -> bool;
    /// Whose login password the host takes.
    async fn user(&self) -> HostUser;
    /// Whose password unlocks the screen, while it is locked.
    async fn locked(&self) -> Option<HostUser>;
    /// The host's screen as a JPEG, empty when there is none.
    async fn preview(&self) -> Vec<u8>;
    /// Sends the launcher, then what of its pictures the device lacks (`missing_icons`).
    async fn launcher(&self, cached_icons: Vec<String>, reply: Arc<HostReply>);
    /// Sends the icons of apps the coding agents name.
    async fn icons(&self, paths: Vec<String>, reply: Arc<HostReply>);
    /// Makes the display of a session and what it needs.
    async fn begin(
        &self,
        link: Arc<SessionLink>,
        options: SessionOptions,
        role: SessionRole,
    ) -> Result<BegunSession, SessionError>;
    /// Updates this host for the approved device with `key`.
    async fn update(&self, key: String, report: Arc<UpdateReport>);
    /// Offers the host's developer tools to the device of a connection, which sent `advert`, or a newer one.
    fn bridge(&self, bridge: Arc<HostBridge>, advert: PairingAdvert);
    /// What a bridged device sends: never `open`.
    fn tunnel(&self, id: u64, message: TunnelMessage);
    fn unbridge(&self, id: u64);
}

/// A session as it runs in the app. Called from the core's threads, one call at a time and in order.
#[uniffi::export(with_foreign)]
pub trait HostSession: Send + Sync {
    /// The device heard the session's start.
    fn started(&self);
    /// Whether this session operates the host from now on. A new session starts out watching.
    fn operate(&self, operating: bool);
    /// Requests only the operating session may send come only while it operates, and so does input.
    fn request(&self, request: ControlRequest);
    fn input(&self, event: InputEvent);
    fn report(&self, report: ReceiverReport);
    fn microphone(&self, packet: Vec<u8>, lost: u32);
    fn camera(&self, packet: Vec<u8>);
    fn file(&self, message: FileMessage);
    /// The session is over; `left` when the device left on purpose rather than dropping.
    fn end(&self, left: bool);
}

/// The apps whose icons a launcher still needs, each once and in the order it shows them.
#[uniffi::export]
pub fn missing_icons(contents: pinnace_protocol::codec::LauncherContents, cached: Vec<String>) -> Vec<String> {
    common::missing_icons(&contents, cached)
}

/// A host, which a `Listener` serves.
#[derive(uniffi::Object)]
pub struct RelayHost(Arc<Adapter>);

impl RelayHost {
    pub(crate) fn adapter(&self) -> Arc<Adapter> {
        Arc::clone(&self.0)
    }
}

#[uniffi::export]
impl RelayHost {
    #[uniffi::constructor]
    pub fn new(
        identity: Arc<Identity>,
        trust: Arc<HostTrust>,
        agents: Arc<dyn AgentPlatform>,
        platform: Arc<dyn HostPlatform>,
    ) -> Arc<Self> {
        let _entered = RUNTIME.enter();
        let trust = Arc::clone(&trust.trust);
        let common = common::Common::new(identity.key(), trust, Arc::new(ForeignPlatform(agents)));
        Arc::new(RelayHost(Arc::new(Adapter { common, platform })))
    }

    /// Whether a device other than the one with `except` watches a coding agent's thread.
    pub fn is_watched(&self, except: Option<String>) -> bool {
        self.0.common.is_watched(except.as_deref())
    }

    /// The keys of the devices connected now.
    pub fn connected(&self) -> Vec<String> {
        self.0.common.connections.keys().into_iter().collect()
    }
}

/// The sessions on the host's stage and the one operating it.
#[derive(uniffi::Object, Default)]
pub struct SessionViewers(std::sync::Mutex<common::Viewers<()>>);

impl SessionViewers {
    fn viewers(&self) -> std::sync::MutexGuard<'_, common::Viewers<()>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[uniffi::export]
impl SessionViewers {
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    /// Adds the session of `link`, operating the host when `operate`. The others hear at once, and it with what this
    /// returns.
    pub fn join(&self, link: Arc<SessionLink>, operate: bool) -> Controller {
        let link = &link.0;
        let viewer = common::Viewer { key: link.key.clone(), name: link.name.clone(), tell: link.tell.clone(), own: () };
        self.viewers().join(link.id, viewer, operate)
    }

    pub fn leave(&self, id: u64) {
        self.viewers().leave(id);
    }

    pub fn take_control(&self, id: u64) {
        self.viewers().take_control(id);
    }

    /// The device operating the host, for `hello` to the device of `key`.
    pub fn operating_name(&self, key: String) -> Option<String> {
        self.viewers().operating_name(&key)
    }

    /// Whether a device other than the one with `except` has a session.
    pub fn has_other(&self, except: Option<String>) -> bool {
        self.viewers().iter().any(|viewer| Some(&viewer.key) != except.as_ref())
    }
}

pub(crate) struct Adapter {
    common: common::Common,
    platform: Arc<dyn HostPlatform>,
}

impl common::Host for Adapter {
    type Session = ForeignSession;

    fn common(&self) -> &common::Common {
        &self.common
    }

    async fn describe(&self, key: &str) -> HostInfo {
        let info = self.platform.describe(key.to_owned()).await;
        HostInfo { agent_providers: self.common.agents.installed_providers(), ..info }
    }

    async fn is_on_account(&self, key: &str) -> bool {
        self.platform.is_on_account(key.to_owned()).await
    }

    async fn user(&self) -> HostUser {
        self.platform.user().await
    }

    async fn locked(&self) -> Option<HostUser> {
        self.platform.locked().await
    }

    async fn preview(&self) -> Vec<u8> {
        self.platform.preview().await
    }

    async fn launcher(&self, cached_icons: Vec<String>, reply: common::Reply) {
        self.platform.launcher(cached_icons, Arc::new(HostReply(reply))).await;
    }

    async fn icons(&self, paths: Vec<String>, reply: common::Reply) {
        self.platform.icons(paths, Arc::new(HostReply(reply))).await;
    }

    async fn begin(
        self: Arc<Self>,
        link: common::Link<()>,
        options: SessionOptions,
        role: SessionRole,
    ) -> Result<(ForeignSession, common::Start), Failure> {
        let begun = self.platform.begin(Arc::new(SessionLink(link)), options, role).await;
        let BegunSession { session, display, video_codec, audio_codec, controller } =
            begun.map_err(|SessionError::Failed { failure }| failure)?;
        let start = common::Start { display, video_codec, audio_codec, fixed_display: false, controller };
        Ok((ForeignSession(session), start))
    }

    async fn update(&self, key: String, stages: mpsc::UnboundedSender<UpdateStage>) {
        self.platform.update(key, Arc::new(UpdateReport(stages))).await;
    }

    fn bridge(&self, bridge: common::Bridge, advert: PairingAdvert) {
        self.platform.bridge(Arc::new(HostBridge(bridge)), advert);
    }

    fn tunnel(&self, id: u64, message: TunnelMessage) {
        self.platform.tunnel(id, message);
    }

    fn unbridge(&self, id: u64) {
        self.platform.unbridge(id);
    }
}

pub(crate) struct ForeignSession(Arc<dyn HostSession>);

impl common::Session for ForeignSession {
    type Event = ();

    fn started(&mut self) {
        self.0.started();
    }

    fn operate(&mut self, operating: bool) {
        self.0.operate(operating);
    }

    fn request(&mut self, request: ControlRequest) {
        self.0.request(request);
    }

    fn input(&mut self, event: InputEvent) {
        self.0.input(event);
    }

    fn report(&mut self, report: ReceiverReport) {
        self.0.report(report);
    }

    fn event(&mut self, (): ()) {}

    fn microphone(&mut self, packet: Vec<u8>, lost: u32) {
        self.0.microphone(packet, lost);
    }

    fn camera(&mut self, packet: Vec<u8>) {
        self.0.camera(packet);
    }

    fn file(&mut self, message: FileMessage) {
        self.0.file(message);
    }

    fn end(self, left: bool) {
        self.0.end(left);
    }
}
