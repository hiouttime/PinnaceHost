use std::collections::HashMap;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use pinnace_protocol::codec::{CgRect, Failure, LauncherContents, TextInputState, VideoCodec, WireRect};
use pinnace_protocol::trust::LoginPassword;
use pinnace_host_common::{Cover, Packets};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{broadcast, mpsc, oneshot, watch};

use crate::video;

// Commands, which the child does in order.
const START: u8 = 0x01;
const STOP: u8 = 0x02;
const KEYFRAME: u8 = 0x03;
const BITRATE: u8 = 0x04;
const POINTER: u8 = 0x05;
const SCROLL: u8 = 0x06;
const MAGNIFY: u8 = 0x07;
const KEY: u8 = 0x08;
const TEXT: u8 = 0x09;
const LEAVE: u8 = 0x0A;
const UNLOCK: u8 = 0x0B;
const AUDIO: u8 = 0x0C;
const ORIENT: u8 = 0x0D;
const CLIPBOARD: u8 = 0x0E;
const KEEP: u8 = 0x0F;
const SLEEP: u8 = 0x10;
const HINT: u8 = 0x19;
const LOCK_NOW: u8 = 0x1A;
const PAUSE: u8 = 0x1B;
const TOUCH: u8 = 0x1C;
const LIFT: u8 = 0x1D;

// Events from the child.
const DISPLAY: u8 = 0x11;
const PICTURE: u8 = 0x12;
const LOCK: u8 = 0x13;
const REPLY: u8 = 0x14;
const FAILED: u8 = 0x15;
const TEXT_INPUT: u8 = 0x16;
const SOUND: u8 = 0x17;
const COPIED: u8 = 0x18;

// Asks, each with a u32 id that its `REPLY` comes back with; an empty reply says the ask failed.
const VERIFY: u8 = 0x20;
const PREVIEW: u8 = 0x21;
const LAUNCHER: u8 = 0x22;
const ICON: u8 = 0x23;
const THUMBNAIL: u8 = 0x24;
const OPEN: u8 = 0x25;
const SHOW: u8 = 0x26;
const CLOSE: u8 = 0x27;

// How an open went, the first byte of its reply; the rest says more.
const OPENED: u8 = 0;
const NOT_INSTALLED: u8 = 1;

const MAX_BODY: u32 = 16 << 20;
const PICTURES_BUFFERED: usize = 8;
/// Half a second of sound.
const SOUNDS_BUFFERED: usize = 50;
const COPIES_BUFFERED: usize = 4;

pub struct Picture {
    pub keyframe: bool,
    pub packed: Vec<u8>,
}

#[derive(Clone, Copy)]
pub struct Size {
    pub width: u32,
    pub height: u32,
}

/// The editor with focus, as Pinnace's input method tells it. `focuses` counts each new focus, so a session tells
/// a new editor from a move of the same one even when it missed the states between.
#[derive(Clone, Copy, Default, PartialEq)]
pub struct TextInput {
    pub focuses: u32,
    pub state: Option<TextInputState>,
}

/// The Java child that owns the screen, the encoder, input injection, the lock screen, the sound, the clipboard and the
/// apps. The child runs as the shell user; messages go over its stdin and stdout, each `[u32 BE length][u8 kind][body]`.
pub struct Platform {
    commands: mpsc::UnboundedSender<Vec<u8>>,
    display: watch::Sender<Option<Size>>,
    locked: watch::Sender<bool>,
    text_input: watch::Sender<TextInput>,
    pictures: broadcast::Sender<Arc<Picture>>,
    /// Opus packets of the device's sound, while a phone hears it.
    sounds: broadcast::Sender<Vec<u8>>,
    packets: Mutex<Packets>,
    /// Text copied on the device.
    copied: broadcast::Sender<String>,
    /// The asks waiting for their replies, by id; `None` once the child is gone.
    asking: Mutex<Option<HashMap<u32, oneshot::Sender<Vec<u8>>>>>,
    next_ask: AtomicU32,
    hevc: AtomicBool,
    /// Whether the child covers the device's own screen, and so may have turned its panel off.
    covered: AtomicBool,
}

impl Platform {
    pub fn launch() -> anyhow::Result<Arc<Self>> {
        // The host is the app's native library, extracted to `<app dir>/lib/<abi>/`, and the platform classes are in
        // the app's own dex, so the child runs from the APK beside it.
        let apk = std::env::current_exe()?
            .ancestors()
            .nth(3)
            .ok_or_else(|| anyhow::anyhow!("the host is not in an app's library folder"))?
            .join("base.apk");
        let mut child = Command::new("/system/bin/app_process")
            .args(["/system/bin", "app.pinnace.platform.Platform"])
            .env("CLASSPATH", apk)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let stdin = child.stdin.take().ok_or_else(|| anyhow::anyhow!("platform child has no stdin"))?;
        let stdout = child.stdout.take().ok_or_else(|| anyhow::anyhow!("platform child has no stdout"))?;
        let (commands, queue) = mpsc::unbounded_channel();
        let platform = Arc::new(Self {
            commands,
            display: watch::channel(None).0,
            locked: watch::channel(false).0,
            text_input: watch::channel(TextInput::default()).0,
            pictures: broadcast::channel(PICTURES_BUFFERED).0,
            sounds: broadcast::channel(SOUNDS_BUFFERED).0,
            packets: Mutex::default(),
            copied: broadcast::channel(COPIES_BUFFERED).0,
            asking: Mutex::new(Some(HashMap::new())),
            next_ask: AtomicU32::new(0),
            hevc: AtomicBool::new(false),
            covered: AtomicBool::new(false),
        });
        tokio::spawn(write_commands(stdin, queue));
        tokio::spawn(receive(Arc::clone(&platform), stdout));
        tokio::spawn(wait_for_exit(Arc::clone(&platform), child));
        Ok(platform)
    }

    pub fn display(&self) -> Option<Size> {
        *self.display.borrow()
    }

    pub fn locked(&self) -> bool {
        *self.locked.borrow()
    }

    pub fn subscribe_locked(&self) -> watch::Receiver<bool> {
        self.locked.subscribe()
    }

    pub fn text_input(&self) -> TextInput {
        *self.text_input.borrow()
    }

    pub fn subscribe_text_input(&self) -> watch::Receiver<TextInput> {
        self.text_input.subscribe()
    }

    pub fn subscribe_display(&self) -> watch::Receiver<Option<Size>> {
        self.display.subscribe()
    }

    pub fn subscribe_pictures(&self) -> broadcast::Receiver<Arc<Picture>> {
        self.pictures.subscribe()
    }

    pub fn subscribe_sounds(&self) -> broadcast::Receiver<Vec<u8>> {
        self.sounds.subscribe()
    }

    pub fn subscribe_copied(&self) -> broadcast::Receiver<String> {
        self.copied.subscribe()
    }

    /// Whether the child found an HEVC encoder worth using at the display's size; it says so with each size.
    pub fn encodes_hevc(&self) -> bool {
        self.hevc.load(Ordering::Relaxed)
    }

    pub fn start_stream(&self, codec: VideoCodec, bitrate: u32, fps: u32) {
        let mut body = Vec::with_capacity(9);
        body.push(u8::from(codec == VideoCodec::Hevc));
        body.extend(bitrate.to_be_bytes());
        body.extend(fps.to_be_bytes());
        self.send(START, &body);
    }

    pub fn stop_stream(&self) {
        self.send(STOP, &[]);
    }

    /// Changes the running encoder's bitrate, without a new keyframe.
    pub fn set_bitrate(&self, bitrate: u32) {
        self.send(BITRATE, &bitrate.to_be_bytes());
    }

    pub fn keyframe(&self) {
        self.send(KEYFRAME, &[]);
    }

    /// Has the encoder make no pictures, or make them again. The first one after builds on the last one before, so no
    /// keyframe is needed.
    pub fn pause(&self, paused: bool) {
        self.send(PAUSE, &[u8::from(paused)]);
    }

    pub fn pointer(&self, x: f32, y: f32, buttons: u8) {
        self.send(POINTER, &floats_then(&[x, y], buttons));
    }

    /// One of the phone's own fingers going down, moving or lifting; the phase is the input event's.
    pub fn touch(&self, x: f32, y: f32, finger: u8, phase: u8) {
        let mut body = floats_then(&[x, y], finger);
        body.push(phase);
        self.send(TOUCH, &body);
    }

    /// Cancels whatever the phone holds down.
    pub fn lift(&self) {
        self.send(LIFT, &[]);
    }

    /// A scroll gesture's step, its distance the whole since it began; the phase is the input event's.
    pub fn scroll(&self, x: f32, y: f32, dx: f32, dy: f32, phase: u8) {
        self.send(SCROLL, &floats_then(&[x, y, dx, dy], phase));
    }

    /// A pinch's step, `amount` the change in scale since the last; the phase is the input event's.
    pub fn magnify(&self, x: f32, y: f32, amount: f32, phase: u8) {
        self.send(MAGNIFY, &floats_then(&[x, y, amount], phase));
    }

    pub fn key(&self, keysym: u32, down: bool) {
        let mut body = keysym.to_be_bytes().to_vec();
        body.push(u8::from(down));
        self.send(KEY, &body);
    }

    pub fn text(&self, text: &str) {
        self.send(TEXT, text.as_bytes());
    }

    /// Puts the device's keyboard away, which leaves the editor.
    pub fn leave_text_input(&self) {
        self.send(LEAVE, &[]);
    }

    pub fn unlock(&self, password: &str) {
        self.send(UNLOCK, password.as_bytes());
    }

    /// Starts or stops taking the device's sound, which plays on the device again once it stops. Each start's packets
    /// come from an encoder started afresh.
    pub fn hear(&self, on: bool) {
        if on {
            *lock(&self.packets) = Packets::default();
        }
        self.send(AUDIO, &[u8::from(on)]);
    }

    /// Turns the device's display wide or tall, as the operating phone shows it. Each new size comes as the display
    /// does; the device's own rotation comes back when the stream stops.
    pub fn orient(&self, wide: bool) {
        self.send(ORIENT, &[u8::from(wide)]);
    }

    /// Keeps the device awake while phones are there, or lets it sleep again, and covers its own screen as `cover` says:
    /// its picture is still captured, without the cover. The child brings the screen back in view as it goes.
    pub fn keep(&self, awake: bool, cover: Cover) {
        self.covered.store(cover != Cover::Open, Ordering::Relaxed);
        let cover = match cover {
            Cover::Open => 0,
            Cover::Covered => 1,
            Cover::Waiting => 2,
        };
        self.send(KEEP, &[u8::from(awake), cover]);
    }

    /// Lights the covered screen for a few seconds, for someone at the device to see why it is dark. `left` is how many
    /// more seconds they have to hold the button they hold, 0 when none.
    pub fn hint(&self, left: u8) {
        self.send(HINT, &[left]);
    }

    /// Locks the device and puts it to sleep.
    pub fn sleep(&self) {
        self.send(SLEEP, &[]);
    }

    /// Locks the device, which stays awake on its lock screen.
    pub fn lock_now(&self) {
        self.send(LOCK_NOW, &[]);
    }

    /// Puts `text` on the device's clipboard, which doesn't come back as copied.
    pub fn put_clipboard(&self, text: &str) {
        self.send(CLIPBOARD, text.as_bytes());
    }

    pub async fn verify(&self, password: String) -> bool {
        self.ask(VERIFY, password.as_bytes()).await.is_some_and(|reply| reply == [1])
    }

    /// A JPEG of the screen as it is now, without a stream running; empty when none came.
    pub async fn preview(&self) -> Vec<u8> {
        self.ask(PREVIEW, &[]).await.unwrap_or_default()
    }

    /// The device's launcher apps and its recent tasks, as the phone's launcher shows them.
    pub async fn launcher(&self) -> Option<LauncherContents> {
        let json = self.ask(LAUNCHER, &[]).await?;
        serde_json::from_slice(&json).inspect_err(|error| log::warn!("Unreadable launcher: {error}")).ok()
    }

    /// The PNG icon of the app at `path`: `None` once it is gone.
    pub async fn icon(&self, path: &str) -> Option<Vec<u8>> {
        self.ask(ICON, path.as_bytes()).await
    }

    /// A JPEG of task `task` as the overview shows it: `None` when there is none.
    pub async fn thumbnail(&self, task: u32) -> Option<Vec<u8>> {
        self.ask(THUMBNAIL, &task.to_be_bytes()).await
    }

    /// Opens the app at `path`, a launcher activity, as the device's launcher does; done once its window is up.
    pub async fn open(&self, path: &str) -> Result<(), Failure> {
        let reply = self.ask(OPEN, path.as_bytes()).await.unwrap_or_default();
        let detail = String::from_utf8_lossy(reply.get(1..).unwrap_or_default()).into_owned();
        match reply.first() {
            Some(&OPENED) => Ok(()),
            Some(&NOT_INSTALLED) => Err(Failure::AppNotInstalled { app: detail }),
            _ => Err(Failure::OpenFailed { detail }),
        }
    }

    /// Brings task `task` forward: false when it is gone.
    pub async fn show(&self, task: u32) -> bool {
        self.ask(SHOW, &task.to_be_bytes()).await.is_some_and(|reply| reply == [1])
    }

    /// Closes task `task`, or the one in front without one, as swiping it away does: whether it is gone.
    pub async fn close(&self, task: Option<u32>) -> bool {
        let body = task.map_or_else(Vec::new, |task| task.to_be_bytes().to_vec());
        self.ask(CLOSE, &body).await.is_some_and(|reply| reply == [1])
    }

    /// Asks the child, which replies when it can while it goes on with commands: `None` when the ask failed, or the
    /// child is gone, so an ask never outwaits it.
    async fn ask(&self, kind: u8, body: &[u8]) -> Option<Vec<u8>> {
        let id = self.next_ask.fetch_add(1, Ordering::Relaxed);
        let (answer, waiting) = oneshot::channel();
        lock(&self.asking).as_mut()?.insert(id, answer);
        let mut asked = id.to_be_bytes().to_vec();
        asked.extend_from_slice(body);
        self.send(kind, &asked);
        waiting.await.ok().filter(|reply| !reply.is_empty())
    }

    fn send(&self, kind: u8, body: &[u8]) {
        let mut frame = Vec::with_capacity(body.len() + 5);
        frame.extend(((body.len() + 1) as u32).to_be_bytes());
        frame.push(kind);
        frame.extend_from_slice(body);
        self.commands.send(frame).ok();
    }

    fn handle(&self, kind: u8, body: &[u8]) -> Option<()> {
        match kind {
            DISPLAY => {
                let size = Size { width: u32_at(body, 0)?, height: u32_at(body, 4)? };
                self.hevc.store(*body.get(8)? != 0, Ordering::Relaxed);
                self.display.send_replace(Some(size));
            }
            PICTURE => {
                let [keyframe, hevc, annexb @ ..] = body else { return None };
                let codec = if *hevc != 0 { VideoCodec::Hevc } else { VideoCodec::H264 };
                self.pictures.send(Arc::new(Picture { keyframe: *keyframe != 0, packed: video::pack(codec, annexb) })).ok();
            }
            LOCK => {
                self.locked.send_replace(*body.first()? != 0);
            }
            REPLY => {
                let waiter = lock(&self.asking).as_mut()?.remove(&u32_at(body, 0)?)?;
                waiter.send(body[4..].to_vec()).ok();
            }
            SOUND => {
                let samples: Vec<f32> = body
                    .chunks_exact(2)
                    .map(|sample| f32::from(i16::from_le_bytes([sample[0], sample[1]])) / 32768.0)
                    .collect();
                lock(&self.packets).push(&samples, &mut |packet| {
                    self.sounds.send(packet).ok();
                });
            }
            COPIED => {
                self.copied.send(String::from_utf8_lossy(body).into_owned()).ok();
            }
            FAILED => log::warn!("Platform failed: {}", String::from_utf8_lossy(body)),
            TEXT_INPUT => {
                let caret = match body.get(17)? {
                    0 => None,
                    _ => Some(rect_at(body, 18)?),
                };
                let state = TextInputState { frame: rect_at(body, 1)?, caret };
                match body.first()? {
                    0 => self.text_input.send_modify(|input| input.state = None),
                    1 => self.text_input.send_modify(|input| {
                        *input = TextInput { focuses: input.focuses.wrapping_add(1), state: Some(state) };
                    }),
                    2 => self.text_input.send_modify(|input| input.state = Some(state)),
                    _ => return None,
                }
            }
            _ => return None,
        }
        Some(())
    }
}

#[async_trait]
impl LoginPassword for Platform {
    async fn is_right(&self, password: String) -> bool {
        self.verify(password).await
    }
}

async fn write_commands(mut stdin: ChildStdin, mut queue: mpsc::UnboundedReceiver<Vec<u8>>) {
    while let Some(frame) = queue.recv().await {
        if let Err(error) = stdin.write_all(&frame).await {
            log::error!("Could not reach the platform child: {error}");
            return;
        }
    }
}

async fn receive(platform: Arc<Platform>, mut stdout: ChildStdout) {
    while let Some((kind, body)) = read_message(&mut stdout).await {
        if platform.handle(kind, &body).is_none() {
            log::warn!("Unreadable platform message {kind:#x}");
        }
    }
    lock(&platform.asking).take();
    log::error!("The platform child closed its output");
}

async fn read_message(stdout: &mut ChildStdout) -> Option<(u8, Vec<u8>)> {
    let len = stdout.read_u32().await.ok()?.checked_sub(1)?;
    if len > MAX_BODY {
        return None;
    }
    let kind = stdout.read_u8().await.ok()?;
    let mut body = vec![0u8; len as usize];
    stdout.read_exact(&mut body).await.ok()?;
    Some((kind, body))
}

/// The host can neither show the screen nor check a password without the child, so it goes down with it. A child that
/// died couldn't light the panel it had turned off, and the awake device looks dead: asleep, it is lit as it wakes.
async fn wait_for_exit(platform: Arc<Platform>, mut child: Child) {
    let status = child.wait().await;
    log::error!("Platform child exited: {status:?}");
    if platform.covered.load(Ordering::Relaxed) {
        let slept = Command::new("/system/bin/input").args(["keyevent", "KEYCODE_SLEEP"]).status().await;
        log::info!("Put the covered device to sleep: {slept:?}");
    }
    std::process::exit(1);
}

/// `values` as big-endian f32s, then `last`.
fn floats_then(values: &[f32], last: u8) -> Vec<u8> {
    let mut body: Vec<u8> = values.iter().flat_map(|value| value.to_be_bytes()).collect();
    body.push(last);
    body
}

fn u32_at(body: &[u8], at: usize) -> Option<u32> {
    let bytes: [u8; 4] = body.get(at..at + 4)?.try_into().ok()?;
    Some(u32::from_be_bytes(bytes))
}

/// Four big-endian f32s: x, y, width and height.
fn rect_at(body: &[u8], at: usize) -> Option<CgRect> {
    let float = |offset| u32_at(body, at + offset).map(|bits| f64::from(f32::from_bits(bits)));
    Some(CgRect(WireRect { x: float(0)?, y: float(4)?, width: float(8)?, height: float(12)? }))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
