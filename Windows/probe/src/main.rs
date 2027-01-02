//! A stand-in phone for testing a Pinnace host from another machine, over the real network: it connects as the phone
//! does (QUIC and TCP raced), pairs through the code the PC shows and a password, fetches the preview, starts a session
//! and records its video, and with `--input` plays a script of touches and keys while it marks checkpoints: at each
//! one it asks for a keyframe and keeps it as a file of its own, to look at once decoded. With `--camera FILE` it is the
//! PC's camera too, showing the pictures of an earlier run's `video.pkts`, one with `--h264`. With `--files FOLDER` it
//! sends files, to be kept, pasted and dropped into that folder of the PC's, open on its screen, at `--drop-at X,Y`, in
//! fractions of the picture, and drags what is at `--drag-from X,Y` there back, unless `--no-drag-back`; or with
//! `--drag-to X,Y`, it only drags that there, on the PC. With `--copy-at X,Y` it only copies what is there on the PC, and
//! fetches the files the PC then offers.
//!
//! Output in `--out`: `log.txt`, `preview.jpg`, `video.h264` (Annex B, for ffmpeg), `video.pkts` (each packet's
//! length-prefixed units after a u32 length, for `vtdecode.swift`), and `cp-NN-label.pkts` per checkpoint.

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, anyhow, bail};
use pinnace_core::wire::Channel;
use pinnace_ffi::codec::{
    AdmissionRequest, AdmissionResponse, AudioCodec, Blob, CaptureSource, ClientCodeExchange, ClientInfo, CodeEnd,
    ControlRequest, ControlResponse, DeviceKind, DisplayMode, DisplayRequest, DisplaySize, DragItem, DragRequest,
    FileMessage, HOLDS_FILES, InputEvent, Integer, MagnifyPhase, MenuRequest, MenuSource, ScrollPhase, SessionOptions, SessionRole,
    StageRequest, StageWindow, StreamOptions, VideoCodec, VideoHeader, decode_blob, decode_file, decode_response,
    decode_video_header,
};
use pinnace_ffi::{Connection, Frame, Identity, PathGroup, PinnaceError};
use pinnace_protocol::files::{Transfer, Transfers};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::task::JoinHandle;

const CONTROL: u32 = 0xFFE3;
const RETURN: u32 = 0xFF0D;
const ESCAPE: u32 = 0xFF1B;

/// A connection as the phone makes one, over a group of ways to the host that holds just this address; the group lives
/// as long as the connection.
struct Connected {
    connection: Arc<Connection>,
    _ways: Arc<PathGroup>,
}

impl std::ops::Deref for Connected {
    type Target = Arc<Connection>;

    fn deref(&self) -> &Arc<Connection> {
        &self.connection
    }
}

async fn connect(identity: Arc<Identity>, host: String, port: u16, host_key: Option<String>) -> Result<Connected, PinnaceError> {
    let ways = PathGroup::new(identity, host_key.map(|key| vec![key]))?;
    ways.add_address(host, port).await?;
    Ok(Connected { connection: ways.connect().await?, _ways: ways })
}

struct Args {
    host: String,
    port: u16,
    host_key: Option<String>,
    identity: PathBuf,
    code_file: Option<PathBuf>,
    password: Option<String>,
    out: PathBuf,
    input: bool,
    cleanup: bool,
    close_tab: bool,
    text_test: bool,
    tap_shift: bool,
    close_window: bool,
    /// The session asks for the PC's sound, kept in `audio.pkts`.
    audio: bool,
    /// The pictures to show as the PC's camera, each one's length-prefixed units; none without a camera.
    camera: Arc<[Vec<u8>]>,
    /// The launcher, menus, text focus and windows (`desk_test`).
    desk: bool,
    /// The PC's folder files go to (`files_test`), and where in it.
    files: Option<String>,
    places: Places,
    /// Offers only H.264, as a phone without HEVC does; else HEVC comes first.
    h264: bool,
    /// Says it decodes 4:4:4.
    full_chroma: bool,
    /// Asks for this many frames a second; the host's own limit otherwise.
    fps: Option<i64>,
    seconds: u64,
}

fn args() -> anyhow::Result<Args> {
    let mut args = Args {
        host: String::new(),
        port: 5988,
        host_key: None,
        identity: PathBuf::from("probe-identity.txt"),
        code_file: None,
        password: None,
        out: PathBuf::from("probe-out"),
        input: false,
        cleanup: false,
        close_tab: false,
        text_test: false,
        tap_shift: false,
        close_window: false,
        audio: false,
        camera: Arc::new([]),
        desk: false,
        files: None,
        places: Places { from: (0.3, 0.3), to: None, drop: (0.6, 0.75), back: true, copy: None },
        h264: false,
        full_chroma: false,
        fps: None,
        seconds: 5,
    };
    let mut words = std::env::args().skip(1);
    while let Some(word) = words.next() {
        let mut value = || words.next().ok_or_else(|| anyhow!("{word} needs a value"));
        match word.as_str() {
            "--host" => args.host = value()?,
            "--port" => args.port = value()?.parse()?,
            "--host-key" => args.host_key = Some(value()?),
            "--identity" => args.identity = value()?.into(),
            "--code-file" => args.code_file = Some(value()?.into()),
            "--password" => args.password = Some(value()?),
            "--out" => args.out = value()?.into(),
            "--seconds" => args.seconds = value()?.parse()?,
            "--input" => args.input = true,
            "--cleanup" => args.cleanup = true,
            "--close-tab" => args.close_tab = true,
            "--text-test" => args.text_test = true,
            "--tap-shift" => args.tap_shift = true,
            "--close-window" => args.close_window = true,
            "--audio" => args.audio = true,
            "--camera" => args.camera = pictures(&fs::read(value()?)?),
            "--desk" => args.desk = true,
            "--files" => args.files = Some(value()?),
            "--drag-from" => args.places.from = place(&value()?)?,
            "--drag-to" => args.places.to = Some(place(&value()?)?),
            "--drop-at" => args.places.drop = place(&value()?)?,
            "--no-drag-back" => args.places.back = false,
            "--copy-at" => args.places.copy = Some(place(&value()?)?),
            "--h264" => args.h264 = true,
            "--full-chroma" => args.full_chroma = true,
            "--fps" => args.fps = Some(value()?.parse()?),
            other => bail!("unknown argument {other}"),
        }
    }
    if args.host.is_empty() {
        bail!(
            "pinnace-probe --host IP [--port N] [--host-key HEX] [--identity FILE] [--code-file FILE] [--password PW] \
             [--out DIR] [--seconds N] [--input]"
        );
    }
    Ok(args)
}

/// `X,Y`, in fractions of the picture.
fn place(text: &str) -> anyhow::Result<(f64, f64)> {
    let (x, y) = text.split_once(',').ok_or_else(|| anyhow!("a place is X,Y"))?;
    Ok((x.parse()?, y.parse()?))
}

/// What the run saw, as it happened.
struct Log {
    started: Instant,
    file: Mutex<fs::File>,
}

impl Log {
    fn line(&self, text: impl AsRef<str>) {
        let line = format!("[{:7.3}] {}", self.started.elapsed().as_secs_f64(), text.as_ref());
        println!("{line}");
        let _ = writeln!(self.file.lock().unwrap(), "{line}");
    }
}

fn client() -> ClientInfo {
    ClientInfo { name: "Pinnace Probe".into(), kind: DeviceKind::Iphone }
}

/// A display of `width` by `height` points, as a phone at two pixels a point asks for it.
fn display(width: i64, height: i64) -> DisplayRequest {
    let size = DisplaySize { width: Integer(width), height: Integer(height) };
    DisplayRequest { size, mode: DisplayMode::Windowed, scale: 2.0 }
}

fn stream(max_bitrate: i64, max_fps: Option<i64>, audio: bool) -> StreamOptions {
    StreamOptions {
        max_bitrate: Integer(max_bitrate),
        max_fps: max_fps.map(Integer),
        frame_spread: Integer(1),
        fits_content: false,
        audio,
        porthole: None,
    }
}

/// The phone's own key, kept between runs so that the second run comes back as a paired device.
fn identity(path: &Path) -> anyhow::Result<Arc<Identity>> {
    if let Ok(text) = fs::read_to_string(path) {
        let mut lines = text.lines();
        if let (Some(certificate), Some(key)) = (lines.next(), lines.next()) {
            return Ok(Identity::from_der(hex::decode(certificate)?, hex::decode(key)?)?);
        }
    }
    let identity = Identity::generate()?;
    fs::write(path, format!("{}\n{}\n", hex::encode(identity.certificate()), hex::encode(identity.private_key())))?;
    Ok(identity)
}

async fn send(connection: &Connection, request: ControlRequest) -> anyhow::Result<()> {
    connection.send(Frame { channel: Channel::Control, payload: request.encode(), took_us: 0, lost: 0 }).await?;
    Ok(())
}

async fn input(connection: &Connection, event: InputEvent) -> anyhow::Result<()> {
    connection.send(Frame { channel: Channel::Input, payload: event.encode(), took_us: 0, lost: 0 }).await?;
    Ok(())
}

/// The next control message, past bottles and pongs, during admission.
async fn reply(connection: &Connection, log: &Log) -> anyhow::Result<ControlResponse> {
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(30), connection.recv())
            .await
            .context("the host said nothing for 30 s")??;
        match frame.channel {
            Channel::Bottle | Channel::Pong => continue,
            Channel::Control => {
                let response = decode_response(frame.payload).ok_or_else(|| anyhow!("a control message off spec"))?;
                log.line(format!("host: {}", short(&response)));
                return Ok(response);
            }
            other => log.line(format!("host sent {other:?} ({} bytes) during admission", frame.payload.len())),
        }
    }
}

fn short(response: &ControlResponse) -> String {
    let text = format!("{response:?}");
    if text.len() > 300 { format!("{}…", &text[..text.floor_char_boundary(300)]) } else { text }
}

/// The code the PC shows, as a person reads it off the screen: here, from a file someone keeps current.
async fn read_code(path: &Path, after: SystemTime, log: &Log) -> anyhow::Result<String> {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let (Ok(text), Ok(meta)) = (fs::read_to_string(path), fs::metadata(path)) {
            let code: String = text.chars().filter(char::is_ascii_digit).collect();
            if code.len() == 6 && meta.modified().is_ok_and(|modified| modified >= after) {
                log.line(format!("read the code {code}"));
                return Ok(code);
            }
        }
        if Instant::now() > deadline {
            bail!("no fresh code in {}", path.display());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn check_code(
    connection: &Connection,
    log: &Log,
    phone_key: &str,
    host_key: &str,
    code: &str,
) -> anyhow::Result<()> {
    let (exchange, message) = ClientCodeExchange::start(code, phone_key, host_key);
    send(connection, ControlRequest::Admission(AdmissionRequest::CodeExchange { message })).await?;
    let ControlResponse::Admission(AdmissionResponse::CodeExchange { message }) = reply(connection, log).await? else {
        bail!("no answer to the code exchange");
    };
    let key = exchange.finish(&message).ok_or_else(|| anyhow!("the host's message of the exchange is malformed"))?;
    send(connection, ControlRequest::Admission(AdmissionRequest::CodeConfirm { confirmation: key.confirmation(CodeEnd::Client) }))
        .await?;
    let ControlResponse::Admission(AdmissionResponse::CodeConfirm { confirmation }) = reply(connection, log).await? else {
        bail!("the code is wrong");
    };
    if !key.confirms(CodeEnd::Host, &confirmation) {
        bail!("the host's confirmation is wrong: it is not who it says");
    }
    Ok(())
}

/// A checkpoint waiting for its keyframe.
struct Pending {
    label: String,
    done: oneshot::Sender<()>,
}

#[derive(Default)]
struct VideoStats {
    packets: u64,
    keyframes: u64,
    bytes: u64,
    gaps: u64,
    largest: usize,
    first_at: Option<Instant>,
    last_at: Option<Instant>,
    next_sequence: Option<u32>,
    audio_packets: u64,
    audio_empty: u64,
    audio_bytes: u64,
    icons: u64,
    thumbnails: u64,
}

/// Every control message of the session, in order, for scripts to wait on.
type Told = Arc<Mutex<Vec<ControlResponse>>>;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = args()?;
    fs::create_dir_all(&args.out)?;
    let log = Arc::new(Log { started: Instant::now(), file: Mutex::new(fs::File::create(args.out.join("log.txt"))?) });
    let phone = identity(&args.identity)?;
    let phone_key = phone.key();
    log.line(format!("phone key {phone_key}"));

    // Admission, as the phone goes through it.
    let started = Instant::now();
    let connection = connect(Arc::clone(&phone), args.host.clone(), args.port, args.host_key.clone())
        .await
        .with_context(|| format!("connecting to {}:{}", args.host, args.port))?;
    log.line(format!("connected over {:?} in {} ms", connection.carrier(), started.elapsed().as_millis()));
    let pairing_started = Instant::now();
    loop {
        match reply(&connection, &log).await? {
            ControlResponse::Hello { host } => {
                log.line(format!("let in after {} ms: {host:?}", pairing_started.elapsed().as_millis()));
                break;
            }
            ControlResponse::Admission(AdmissionResponse::PairingRequired {}) => {
                send(&connection, ControlRequest::Admission(AdmissionRequest::RequestCode { client: client() })).await?
            }
            ControlResponse::Admission(AdmissionResponse::EnterCode {}) => {
                let host_key = args.host_key.as_deref().ok_or_else(|| anyhow!("pairing needs --host-key"))?;
                let path = args.code_file.as_deref().ok_or_else(|| anyhow!("pairing needs --code-file"))?;
                let code = read_code(path, SystemTime::now() - Duration::from_secs(1), &log).await?;
                check_code(&connection, &log, &phone_key, host_key, &code).await?;
                log.line("the code passed");
            }
            ControlResponse::Admission(AdmissionResponse::PasswordRequired { .. }) => {
                let password = args.password.clone().ok_or_else(|| anyhow!("the host asks for a password: --password"))?;
                send(&connection, ControlRequest::Admission(AdmissionRequest::Authenticate { password, client: client() }))
                    .await?;
            }
            ControlResponse::Admission(AdmissionResponse::Failed { reason }) => bail!("turned away: {reason:?}"),
            ControlResponse::Admission(AdmissionResponse::PasswordRejected {}) => bail!("the password was rejected"),
            _ => {}
        }
    }

    // The preview.
    send(&connection, ControlRequest::FetchPreview {}).await?;
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(10), connection.recv()).await.context("no preview")??;
        if frame.channel == Channel::Blob {
            if let Some(Blob::Preview { jpeg }) = decode_blob(frame.payload) {
                log.line(format!("preview: {} bytes of JPEG", jpeg.len()));
                fs::write(args.out.join("preview.jpg"), jpeg)?;
                break;
            }
        }
    }

    // The session.
    let options = SessionOptions {
        display: display(1180, 820),
        stream: stream(8_000_000, args.fps, args.audio),
        full_chroma: args.full_chroma,
        hdr: false,
        video_codecs: if args.h264 { vec![VideoCodec::H264] } else { vec![VideoCodec::Hevc, VideoCodec::H264] },
        audio_codecs: vec![AudioCodec::AacEld, AudioCodec::Opus],
        captures: if args.camera.is_empty() { vec![] } else { vec![CaptureSource::Camera] },
    };
    send(&connection, ControlRequest::BeginSession { options, role: SessionRole::Control }).await?;
    let session_asked = Instant::now();

    let pending: Arc<Mutex<Option<Pending>>> = Arc::default();
    let stats: Arc<Mutex<VideoStats>> = Arc::default();
    let told: Told = Arc::default();
    let files = Files::new(&connection);
    let receiver = tokio::spawn({
        let connection = Arc::clone(&connection);
        let log = Arc::clone(&log);
        let pending = Arc::clone(&pending);
        let stats = Arc::clone(&stats);
        let told = Arc::clone(&told);
        let (camera, out, files) = (Arc::clone(&args.camera), args.out.clone(), Arc::clone(&files));
        async move { receive(&connection, &log, &pending, &stats, &told, &files, &camera, &out, session_asked).await }
    });

    // Let the first pictures come.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let mut checkpoints = 0;
    let mut checkpoint = |label: &'static str| {
        checkpoints += 1;
        let label = format!("{checkpoints:02}-{label}");
        let pending = Arc::clone(&pending);
        let connection = Arc::clone(&connection);
        let log = Arc::clone(&log);
        async move {
            let (done, wait) = oneshot::channel();
            *pending.lock().unwrap() = Some(Pending { label: label.clone(), done });
            send(&connection, ControlRequest::RequestKeyframe {}).await?;
            if tokio::time::timeout(Duration::from_secs(5), wait).await.is_err() {
                log.line(format!("checkpoint {label}: no keyframe in 5 s"));
            }
            anyhow::Ok(())
        }
    };
    checkpoint("start").await?;

    if args.desk {
        desk_test(&connection, &log, &told, &args.out, &mut checkpoint).await?;
    } else if let Some(folder) = args.files {
        files_test(&connection, &log, &told, &files, &args.out, folder, args.places, &mut checkpoint).await?;
    } else if args.tap_shift {
        log.line("Shift, alone: switches Microsoft Pinyin between Chinese and English");
        key(&connection, 0xFFE1).await?;
        pause(500).await;
        checkpoint("tapped").await?;
    } else if args.text_test {
        text_test(&connection, &log, &mut checkpoint).await?;
    } else if args.close_tab {
        log.line("Ctrl+S: save the test file, so closing it asks nothing");
        control(&connection, 's' as u32).await?;
        pause(800).await;
        log.line("Ctrl+W: close the tab in front");
        control(&connection, 'w' as u32).await?;
        pause(1000).await;
        checkpoint("closed").await?;
    } else if args.close_window {
        log.line("Ctrl+Shift+W: close the window in front");
        input(&connection, InputEvent::Key { keysym: 0xFFE1, down: true }).await?;
        pause(30).await;
        control(&connection, 'w' as u32).await?;
        input(&connection, InputEvent::Key { keysym: 0xFFE1, down: false }).await?;
        pause(1000).await;
        checkpoint("window-closed").await?;
    } else if args.cleanup {
        cleanup(&connection, &log, &mut checkpoint).await?;
    } else if args.input {
        script(&connection, &log, &mut checkpoint).await?;
    } else {
        tokio::time::sleep(Duration::from_secs(args.seconds)).await;
        checkpoint("end").await?;
    }

    tokio::time::sleep(Duration::from_millis(500)).await;
    connection.close();
    let _ = tokio::time::timeout(Duration::from_secs(3), receiver).await;
    let stats = stats.lock().unwrap();
    let seconds = match (stats.first_at, stats.last_at) {
        (Some(first), Some(last)) => last.duration_since(first).as_secs_f64().max(0.001),
        _ => 0.0,
    };
    log.line(format!(
        "audio: {} packets, {} empty, {} bytes; blobs: {} icons, {} previews",
        stats.audio_packets, stats.audio_empty, stats.audio_bytes, stats.icons, stats.thumbnails
    ));
    log.line(format!(
        "video: {} packets ({} keyframes), {} gaps, {:.0} kbps, {:.1} packets/s, largest {} bytes",
        stats.packets,
        stats.keyframes,
        stats.gaps,
        stats.bytes as f64 * 8.0 / seconds.max(0.001) / 1000.0,
        stats.packets as f64 / seconds.max(0.001),
        stats.largest
    ));

    // Back as a paired device: let in at once.
    let again = connect(phone, args.host.clone(), args.port, args.host_key.clone()).await?;
    match reply(&again, &log).await? {
        ControlResponse::Hello { .. } => log.line("came back as a paired device: let in at once"),
        other => log.line(format!("came back and got {}", short(&other))),
    }
    again.close();
    log.line("done");
    Ok(())
}

/// The pictures of a file written as `video.pkts` is.
fn pictures(mut file: &[u8]) -> Arc<[Vec<u8>]> {
    std::iter::from_fn(|| {
        let (length, rest) = file.split_first_chunk()?;
        let (picture, rest) = rest.split_at(u32::from_be_bytes(*length) as usize);
        file = rest;
        Some(picture.to_vec())
    })
    .collect()
}

/// The PC's camera: `pictures` over and over at 30 a second, from the first, a keyframe, again when `keyframe` asks.
async fn film(connection: Arc<Connection>, pictures: Arc<[Vec<u8>]>, keyframe: Arc<Notify>) -> anyhow::Result<()> {
    let mut tick = tokio::time::interval(Duration::from_millis(33));
    let mut next = 0;
    for sequence in 0.. {
        tokio::select! {
            _ = tick.tick() => {}
            _ = keyframe.notified() => next = 0,
        }
        // A keyframe starts with its SPS, unit type 7.
        let header = VideoHeader { keyframe: pictures[next][4] & 0x1F == 7, sequence, sent_at: 0 };
        let payload = [&header.encode()[..], &pictures[next]].concat();
        connection.send(Frame { channel: Channel::Video, payload, took_us: 0, lost: 0 }).await?;
        next = (next + 1) % pictures.len();
    }
    Ok(())
}

async fn receive(
    connection: &Arc<Connection>,
    log: &Log,
    pending: &Mutex<Option<Pending>>,
    stats: &Mutex<VideoStats>,
    told: &Told,
    files: &Arc<Files>,
    camera: &Arc<[Vec<u8>]>,
    out: &Path,
    session_asked: Instant,
) -> anyhow::Result<()> {
    let keyframe = Arc::new(Notify::new());
    let mut filming: Option<JoinHandle<anyhow::Result<()>>> = None;
    let mut annex_b = fs::File::create(out.join("video.h264"))?;
    let mut packets = fs::File::create(out.join("video.pkts"))?;
    let mut audio = fs::File::create(out.join("audio.pkts"))?;
    fs::create_dir_all(out.join("icons"))?;
    fs::create_dir_all(out.join("previews"))?;
    loop {
        let Ok(frame) = connection.recv().await else {
            return Ok(());
        };
        match frame.channel {
            Channel::Video => {
                let payload = &frame.payload;
                let Some(header) = decode_video_header(payload[..13.min(payload.len())].to_vec()) else {
                    log.line("a video packet without a header");
                    continue;
                };
                let units = &payload[13..];
                let Some(list) = split_units(units) else {
                    log.line(format!("packet {}: units don't fill it", header.sequence));
                    continue;
                };
                {
                    let mut stats = stats.lock().unwrap();
                    let now = Instant::now();
                    if stats.first_at.is_none() {
                        log.line(format!(
                            "first picture {} ms after beginSession, keyframe {}, first unit's header byte {:#04x}",
                            session_asked.elapsed().as_millis(),
                            header.keyframe,
                            list.first().map_or(0, |unit| unit[0])
                        ));
                        stats.first_at = Some(now);
                    }
                    stats.last_at = Some(now);
                    if let Some(expected) = stats.next_sequence {
                        if header.sequence != expected {
                            stats.gaps += 1;
                            log.line(format!("sequence {} after {}", header.sequence, expected.wrapping_sub(1)));
                        }
                    }
                    stats.next_sequence = Some(header.sequence.wrapping_add(1));
                    stats.packets += 1;
                    stats.keyframes += u64::from(header.keyframe);
                    stats.bytes += payload.len() as u64;
                    stats.largest = stats.largest.max(payload.len());
                }
                for unit in &list {
                    annex_b.write_all(&[0, 0, 0, 1])?;
                    annex_b.write_all(unit)?;
                }
                packets.write_all(&(units.len() as u32).to_be_bytes())?;
                packets.write_all(units)?;
                if header.keyframe {
                    if let Some(waiting) = pending.lock().unwrap().take() {
                        let mut file = fs::File::create(out.join(format!("cp-{}.pkts", waiting.label)))?;
                        file.write_all(&(units.len() as u32).to_be_bytes())?;
                        file.write_all(units)?;
                        log.line(format!("checkpoint {}: keyframe {} ({} bytes)", waiting.label, header.sequence, units.len()));
                        let _ = waiting.done.send(());
                    }
                }
            }
            Channel::Control => match decode_response(frame.payload) {
                Some(response) => {
                    log.line(format!("host: {}", short(&response)));
                    // As a phone does: pings come every 2 s from here on, so a quiet phone isn't taken for gone.
                    if matches!(response, ControlResponse::SessionReady { .. }) {
                        connection.enter_session();
                    }
                    if let ControlResponse::CaptureWanted { camera: want, .. } = &response {
                        filming.take().inspect(JoinHandle::abort);
                        let film = || film(Arc::clone(connection), Arc::clone(camera), Arc::clone(&keyframe));
                        filming = want.as_ref().map(|_| tokio::spawn(film()));
                    }
                    if matches!(response, ControlResponse::RequestCameraKeyframe {}) {
                        keyframe.notify_one();
                    }
                    told.lock().unwrap().push(response);
                }
                None => log.line("host: a control message off spec"),
            },
            Channel::Audio => {
                let mut stats = stats.lock().unwrap();
                if stats.audio_packets == 0 {
                    log.line(format!("first audio packet: {} bytes", frame.payload.len()));
                }
                stats.audio_packets += 1;
                stats.audio_bytes += frame.payload.len() as u64;
                if frame.payload.is_empty() {
                    stats.audio_empty += 1;
                    log.line("audio: the PC fell silent (empty packet)");
                }
                audio.write_all(&(frame.payload.len() as u32).to_be_bytes())?;
                audio.write_all(&frame.payload)?;
            }
            Channel::Blob => match decode_blob(frame.payload) {
                Some(Blob::AppIcon { path, png }) => {
                    let mut stats = stats.lock().unwrap();
                    stats.icons += 1;
                    if stats.icons <= 12 {
                        log.line(format!("icon {} bytes for {path}", png.len()));
                        fs::write(out.join("icons").join(format!("{:02}.png", stats.icons)), png)?;
                    }
                }
                Some(Blob::WindowThumbnail { id, jpeg }) => {
                    stats.lock().unwrap().thumbnails += 1;
                    log.line(format!("preview of window {id}: {} bytes", jpeg.len()));
                    fs::write(out.join("previews").join(format!("{id}.jpg")), jpeg)?;
                }
                Some(other) => log.line(format!("blob {:?}", std::mem::discriminant(&other))),
                None => log.line("a blob off spec"),
            },
            Channel::File => match decode_file(frame.payload) {
                Some(message) => files.receive(message),
                None => log.line("a file message off spec"),
            },
            Channel::Bottle | Channel::Pong => {}
            other => log.line(format!("host sent {other:?} ({} bytes)", frame.payload.len())),
        }
    }
}

/// The files crossing the connection, as the client keeps them.
struct Files {
    steps: mpsc::UnboundedSender<FileMessage>,
    transfers: Mutex<Transfers>,
    /// What the host may ask for.
    own: Mutex<HashMap<u32, PathBuf>>,
    /// Each that came to its end, by number, with the name it was kept under.
    over: Mutex<HashMap<u32, Result<String, String>>>,
}

impl Files {
    fn new(connection: &Arc<Connection>) -> Arc<Self> {
        let (steps, mut queue) = mpsc::unbounded_channel::<FileMessage>();
        let connection = Arc::clone(connection);
        tokio::spawn(async move {
            while let Some(step) = queue.recv().await {
                let _ = connection.send(Frame { channel: Channel::File, payload: step.encode(), took_us: 0, lost: 0 }).await;
            }
        });
        Arc::new(Files { steps, transfers: Mutex::default(), own: Mutex::default(), over: Mutex::default() })
    }

    fn receive(self: &Arc<Self>, message: FileMessage) {
        let FileMessage::Ask { transfer } = message else { return self.transfers.lock().unwrap().receive(message) };
        self.send(transfer, false);
    }

    fn send(self: &Arc<Self>, id: u32, to_downloads: bool) {
        let path = self.own.lock().unwrap()[&id].clone();
        self.run(id, move |transfer| transfer.send(&path, &path.file_name().unwrap().to_string_lossy(), to_downloads));
    }

    fn fetch(self: &Arc<Self>, id: u32, place: PathBuf) {
        self.run(id, move |transfer| transfer.receive(&place, Some));
        let _ = self.steps.send(FileMessage::Ask { transfer: id });
    }

    fn run(self: &Arc<Self>, id: u32, work: impl FnOnce(Transfer) -> std::io::Result<String> + Send + 'static) {
        let steps = self.steps.clone();
        let transfer = Transfer {
            id,
            steps: self.transfers.lock().unwrap().open(id),
            tell: Box::new(move |step| drop(steps.send(step))),
            progress: Box::new(|_| {}),
        };
        let files = Arc::clone(self);
        std::thread::spawn(move || {
            let kept = work(transfer).map_err(|error| error.to_string());
            files.over.lock().unwrap().insert(id, kept);
        });
    }

    /// How transfer `id` ended, if it does within 20 seconds.
    async fn ended(&self, id: u32) -> Result<String, String> {
        for _ in 0..200 {
            if let Some(kept) = self.over.lock().unwrap().remove(&id) {
                return kept;
            }
            pause(100).await;
        }
        Err("nothing came of it".into())
    }
}

/// Where the files are dragged, in fractions of the picture.
#[derive(Clone, Copy)]
struct Places {
    from: (f64, f64),
    to: Option<(f64, f64)>,
    drop: (f64, f64),
    /// Whether the files dragged out of the PC are dragged back to where they were.
    back: bool,
    /// Where a file is clicked and copied on the PC, to be fetched here, if any.
    copy: Option<(f64, f64)>,
}

/// Carries `items` over the picture to `drop`, and holds them there.
async fn carry(connection: &Connection, items: Vec<DragItem>, drop: (f64, f64)) -> anyhow::Result<()> {
    send(connection, ControlRequest::Drag(DragRequest::Enter { x: 0.5, y: 0.6, items, frames: vec![] })).await?;
    for step in 0..20 {
        let x = drop.0 - 0.1 + 0.005 * f64::from(step);
        input(connection, InputEvent::Pointer { x, y: drop.1, buttons: HOLDS_FILES }).await?;
        pause(16).await;
    }
    Ok(())
}

/// Files both ways: kept in Downloads, pasted, dropped at `places.drop` with `folder` open, taken back out
/// of the picture, and dragged from `places.from` to here and back; or only from there to `places.to`, on the PC.
async fn files_test<F, Fut>(
    connection: &Connection,
    log: &Log,
    told: &Told,
    files: &Arc<Files>,
    out: &Path,
    folder: String,
    places: Places,
    checkpoint: &mut F,
) -> anyhow::Result<()>
where
    F: FnMut(&'static str) -> Fut,
    Fut: Future<Output = anyhow::Result<()>>,
{
    let own = out.join("own");
    let _ = fs::remove_dir_all(&own);
    fs::create_dir_all(own.join("夹/inner"))?;
    let big: Vec<u8> = (0..3_000_000u32).map(|at| (at % 251) as u8).collect();
    for name in ["kept 12:30?.bin", "dropped.bin", "夹/inner/a:b.bin", "left.bin"] {
        fs::write(own.join(name), &big)?;
    }
    // Long enough on its way for the pointer to go on meanwhile.
    fs::write(own.join("夹/long.bin"), big.repeat(50))?;
    let names = ["kept 12:30?.bin", "dropped.bin", "夹", "left.bin"];
    files.own.lock().unwrap().extend((1..).zip(names.map(|name| own.join(name))));
    let item = |transfer: u32| DragItem {
        transfer,
        name: names[transfer as usize - 1].into(),
        is_folder: own.join(names[transfer as usize - 1]).is_dir(),
    };
    let to = |x: f64, y: f64, buttons: u8| InputEvent::Pointer { x, y, buttons };
    let drop = ControlRequest::Drag(DragRequest::Drop { x: places.drop.0, y: places.drop.1 });

    log.line(format!("opening {folder}"));
    send(connection, ControlRequest::Stage(StageRequest::OpenApp { path: folder.clone() })).await?;
    pause(4000).await;
    // A folder isn't an app, whose window the host would bring in front.
    send(connection, ControlRequest::Stage(StageRequest::Launcher { cached_icons: vec![] })).await?;
    let launcher = wait_for(told, 0, 20, |response| matches!(response, ControlResponse::Launcher(_))).await;
    let Some(ControlResponse::Launcher(contents)) = launcher else { bail!("no launcher") };
    let name = folder.rsplit('\\').next().unwrap_or_default();
    if let Some(window) = contents.windows.iter().find(|window| window.title.contains(name)) {
        send(connection, ControlRequest::Stage(StageRequest::ShowWindow { id: window.id })).await?;
        pause(1500).await;
    }
    checkpoint("open").await?;

    if let Some((at_x, at_y)) = places.copy {
        // Copied on the PC: the device hears of the files, and asks for each as it pastes it.
        click(connection, at_x, at_y, 1).await?;
        pause(300).await;
        let at = mark(told);
        control(connection, 'c' as u32).await?;
        let copied = wait_for(told, at, 5, |response| matches!(response, ControlResponse::Pasteboard { items, .. } if !items.is_empty())).await;
        let Some(ControlResponse::Pasteboard { text, items }) = copied else {
            log.line("copied: no files were heard of");
            return checkpoint("copied").await;
        };
        log.line(format!("copied, text {text:?}, the PC offers {items:?}"));
        for item in &items {
            let place = own.join(format!("copied {}", item.transfer));
            files.fetch(item.transfer, place.clone());
            let kept = files.ended(item.transfer).await;
            log.line(format!("came {}: {kept:?}, there {}", item.name, place.exists()));
        }
        pause(500).await;
        return checkpoint("copied").await;
    }

    let (x, y) = places.from;
    if let Some((to_x, to_y)) = places.to {
        log.line(format!("dragging what is at {x}, {y} on the PC to {to_x}, {to_y}"));
        input(connection, to(x, y, 0)).await?;
        pause(200).await;
        for step in 0..=40 {
            let along = f64::from(step) / 40.0;
            input(connection, to(x + (to_x - x) * along, y + (to_y - y) * along, 1)).await?;
            pause(25).await;
        }
        pause(500).await;
        input(connection, to(to_x, to_y, 0)).await?;
        pause(2000).await;
        return checkpoint("dragged-within").await;
    }

    files.send(1, true);
    log.line(format!("sent, to be kept: {:?}", files.ended(1).await));
    files.send(1, false);
    let kept = files.ended(1).await;
    log.line(format!("sent, to be pasted: {kept:?}"));
    if kept.is_ok() {
        click(connection, 0.6, 0.75, 1).await?;
        send(connection, ControlRequest::CopyFiles { transfers: vec![1] }).await?;
        control(connection, 'v' as u32).await?;
        pause(2000).await;
        checkpoint("pasted").await?;
    }

    log.line("a drag of a file and a folder over the picture, dropped");
    carry(connection, vec![item(2), item(3)], places.drop).await?;
    send(connection, drop.clone()).await?;
    // On with the pointer while they come: they still go where they were dropped.
    for step in 0..10 {
        pause(16).await;
        input(connection, to(0.7, 0.13 + 0.001 * f64::from(step), 0)).await?;
    }
    log.line(format!("dropped: {:?}, {:?}", files.ended(2).await, files.ended(3).await));
    pause(2000).await;
    checkpoint("dropped").await?;

    log.line("another, which leaves again");
    carry(connection, vec![item(4)], places.drop).await?;
    send(connection, ControlRequest::Drag(DragRequest::Leave {})).await?;
    pause(1500).await;
    log.line(format!("left: asked for {}", files.over.lock().unwrap().contains_key(&4)));
    checkpoint("left").await?;
    if !places.back {
        return Ok(());
    }

    log.line(format!("dragging what is at {x}, {y} on the PC"));
    told.lock().unwrap().clear();
    input(connection, to(x, y, 0)).await?;
    pause(200).await;
    // Fast, out of the picture before the PC can tell of the files, which it does with the pointer held at the edge.
    for step in 0..=20 {
        input(connection, to(x + (1.0 - x) * f64::from(step) / 20.0, y, 1)).await?;
        pause(8).await;
    }
    wait_for(told, 0, 3, |told| matches!(told, ControlResponse::Dragging { .. })).await;
    let dragged = || {
        let told = told.lock().unwrap();
        told.iter().find_map(|told| if let ControlResponse::Dragging { items } = told { Some(items.clone()) } else { None })
    };
    send(connection, ControlRequest::Drag(DragRequest::Leave {})).await?;
    input(connection, to(1.0, y, 0)).await?;
    let items = dragged().unwrap_or_default();
    log.line(format!("the PC tells of {items:?}"));
    for item in &items {
        let place = own.join(format!("back {}", item.transfer));
        files.fetch(item.transfer, place.clone());
        let kept = files.ended(item.transfer).await;
        log.line(format!("took {}: {kept:?}, whole {}", item.name, fs::read(&place).is_ok_and(|bytes| bytes == big)));
    }
    pause(500).await;
    checkpoint("dragged-out").await?;
    if !items.is_empty() {
        log.line("and back over the picture, dropped");
        carry(connection, items, places.drop).await?;
        send(connection, drop).await?;
        pause(2000).await;
        checkpoint("came-back").await?;
    }
    Ok(())
}

fn split_units(mut bytes: &[u8]) -> Option<Vec<&[u8]>> {
    let mut units = Vec::new();
    while !bytes.is_empty() {
        let length = u32::from_be_bytes(bytes.get(..4)?.try_into().ok()?) as usize;
        let unit = bytes.get(4..4 + length)?;
        if unit.is_empty() {
            return None;
        }
        units.push(unit);
        bytes = &bytes[4 + length..];
    }
    Some(units)
}

async fn pause(milliseconds: u64) {
    tokio::time::sleep(Duration::from_millis(milliseconds)).await;
}

async fn key(connection: &Connection, keysym: u32) -> anyhow::Result<()> {
    input(connection, InputEvent::Key { keysym, down: true }).await?;
    pause(8).await;
    input(connection, InputEvent::Key { keysym, down: false }).await?;
    pause(8).await;
    Ok(())
}

/// Types ASCII text key by key, as the phone's keyboard does: each character's own keysym.
async fn type_keys(connection: &Connection, text: &str) -> anyhow::Result<()> {
    for character in text.chars() {
        key(connection, character as u32).await?;
    }
    Ok(())
}

async fn control(connection: &Connection, keysym: u32) -> anyhow::Result<()> {
    input(connection, InputEvent::Key { keysym: CONTROL, down: true }).await?;
    pause(30).await;
    key(connection, keysym).await?;
    input(connection, InputEvent::Key { keysym: CONTROL, down: false }).await?;
    pause(100).await;
    Ok(())
}

async fn click(connection: &Connection, x: f64, y: f64, button: u8) -> anyhow::Result<()> {
    input(connection, InputEvent::Pointer { x, y, buttons: 0 }).await?;
    pause(50).await;
    input(connection, InputEvent::Pointer { x, y, buttons: button }).await?;
    pause(60).await;
    input(connection, InputEvent::Pointer { x, y, buttons: 0 }).await?;
    pause(100).await;
    Ok(())
}

/// The touches and keys, against a maximized Notepad on the PC with an empty file open.
async fn script<F, Fut>(connection: &Connection, log: &Log, checkpoint: &mut F) -> anyhow::Result<()>
where
    F: FnMut(&'static str) -> Fut,
    Fut: Future<Output = anyhow::Result<()>>,
{
    log.line("pointer: the four corners and the middle");
    for (x, y) in [(0.5, 0.5), (0.1, 0.1), (0.9, 0.1), (0.9, 0.9), (0.1, 0.9), (0.25, 0.75), (0.5, 0.5)] {
        input(connection, InputEvent::Pointer { x, y, buttons: 0 }).await?;
        log.line(format!("pointer at ({x}, {y})"));
        pause(300).await;
    }

    log.line("click in the middle, clear the file, then type");
    click(connection, 0.5, 0.5, 1).await?;
    control(connection, 'a' as u32).await?;
    key(connection, 0xFF08).await?;
    pause(300).await;
    type_keys(connection, "Hello Pinnace 123!").await?;
    key(connection, RETURN).await?;
    pause(300).await;
    send(connection, ControlRequest::Text("你好，Pinnace！ ünïcödé".into())).await?;
    pause(500).await;
    key(connection, RETURN).await?;
    // More lines than the screen holds, so that there is something to scroll.
    for line in 1..=150 {
        type_keys(connection, &format!("line {line}")).await?;
        key(connection, RETURN).await?;
    }
    pause(500).await;
    checkpoint("typed").await?;

    log.line("scroll: a finger dragging down, so the text moves down and the top comes back");
    input(connection, InputEvent::Scroll { x: 0.5, y: 0.5, dx: 0.0, dy: 0.0, phase: ScrollPhase::Began }).await?;
    for step in 1..=15 {
        let dy = 0.02 * f64::from(step);
        input(connection, InputEvent::Scroll { x: 0.5, y: 0.5, dx: 0.0, dy, phase: ScrollPhase::Changed }).await?;
        pause(16).await;
    }
    input(connection, InputEvent::Scroll { x: 0.5, y: 0.5, dx: 0.0, dy: 0.3, phase: ScrollPhase::Ended }).await?;
    pause(500).await;
    checkpoint("scrolled-up").await?;

    log.line("flick up: the glide carries the text back toward the end");
    input(connection, InputEvent::Scroll { x: 0.5, y: 0.5, dx: 0.0, dy: -3.0, phase: ScrollPhase::MomentumBegan })
        .await?;
    pause(2500).await;
    checkpoint("flicked").await?;

    log.line("pinch out: zoom in");
    input(connection, InputEvent::Magnify { x: 0.5, y: 0.5, amount: 0.0, phase: MagnifyPhase::Began }).await?;
    for _ in 0..5 {
        input(connection, InputEvent::Magnify { x: 0.5, y: 0.5, amount: 0.1, phase: MagnifyPhase::Changed }).await?;
        pause(50).await;
    }
    input(connection, InputEvent::Magnify { x: 0.5, y: 0.5, amount: 0.0, phase: MagnifyPhase::Ended }).await?;
    pause(600).await;
    checkpoint("zoomed").await?;
    control(connection, '0' as u32).await?;

    log.line("Ctrl+A: select all");
    control(connection, 'a' as u32).await?;
    pause(300).await;
    checkpoint("selected").await?;

    log.line("right click: the context menu");
    click(connection, 0.4, 0.4, 2).await?;
    pause(600).await;
    checkpoint("context-menu").await?;
    key(connection, ESCAPE).await?;
    pause(300).await;

    log.line("a lower bitrate, then a keyframe");
    send(connection, ControlRequest::SetStream(stream(1_000_000, None, false))).await?;
    pause(800).await;
    checkpoint("low-bitrate").await?;
    send(connection, ControlRequest::SetStream(stream(8_000_000, None, false))).await?;
    send(connection, ControlRequest::ResizeDisplay(display(932, 430))).await?;

    log.line("Ctrl+S: save, so the typing can be read back from the file");
    click(connection, 0.5, 0.5, 1).await?;
    control(connection, 's' as u32).await?;
    pause(800).await;
    checkpoint("saved").await?;
    Ok(())
}

/// Answers the Save As dialog the test file can leave open (saving to the test file, replacing it), then closes the
/// test file's tab, so Notepad keeps nothing of the test.
async fn cleanup<F, Fut>(connection: &Connection, log: &Log, checkpoint: &mut F) -> anyhow::Result<()>
where
    F: FnMut(&'static str) -> Fut,
    Fut: Future<Output = anyhow::Result<()>>,
{
    const ALT: u32 = 0xFFE9;
    log.line("Return: save under the name the dialog offers");
    key(connection, RETURN).await?;
    pause(1000).await;
    checkpoint("asked-to-replace").await?;
    log.line("Alt+Y: replace the test file");
    input(connection, InputEvent::Key { keysym: ALT, down: true }).await?;
    pause(30).await;
    key(connection, 'y' as u32).await?;
    input(connection, InputEvent::Key { keysym: ALT, down: false }).await?;
    pause(1000).await;
    checkpoint("saved").await?;
    log.line("Ctrl+W: close the test file's tab");
    control(connection, 'w' as u32).await?;
    pause(800).await;
    checkpoint("closed").await?;
    Ok(())
}

/// Typing as a phone does it, into the test file in front: text the phone composed, keys, and keys with the PC's
/// Caps Lock the other way round (pressed from here, and pressed again at the end, so it ends as it began). Saves, so
/// the file can be checked against `TEXT_TEST_EXPECTED`.
async fn text_test<F, Fut>(connection: &Connection, log: &Log, checkpoint: &mut F) -> anyhow::Result<()>
where
    F: FnMut(&'static str) -> Fut,
    Fut: Future<Output = anyhow::Result<()>>,
{
    const CAPS_LOCK: u32 = 0xFFE5;
    const BACKSPACE: u32 = 0xFF08;
    click(connection, 0.5, 0.5, 1).await?;
    control(connection, 'a' as u32).await?;
    key(connection, BACKSPACE).await?;
    pause(300).await;
    log.line("text: Chinese and accents");
    send(connection, ControlRequest::Text("你好，Pinnace！ ünïcödé".into())).await?;
    pause(800).await;
    key(connection, RETURN).await?;
    log.line("keys: mixed case");
    type_keys(connection, "abc Hello XYZ").await?;
    key(connection, RETURN).await?;
    pause(300).await;
    log.line("Caps Lock pressed: typing with it the other way round");
    key(connection, CAPS_LOCK).await?;
    pause(300).await;
    type_keys(connection, "lower Case 42").await?;
    key(connection, RETURN).await?;
    pause(300).await;
    send(connection, ControlRequest::Text("mixed ünï 中文 text".into())).await?;
    pause(800).await;
    key(connection, RETURN).await?;
    key(connection, CAPS_LOCK).await?;
    pause(300).await;
    type_keys(connection, "back again").await?;
    pause(300).await;
    checkpoint("typed").await?;
    control(connection, 's' as u32).await?;
    pause(800).await;
    checkpoint("saved").await?;
    Ok(())
}

/// Waits up to `seconds` for a control message after the first `from` that `wanted` picks.
async fn wait_for(
    told: &Told,
    from: usize,
    seconds: u64,
    wanted: impl Fn(&ControlResponse) -> bool,
) -> Option<ControlResponse> {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    loop {
        if let Some(found) = told.lock().unwrap().iter().skip(from).find(|response| wanted(response)) {
            return Some(found.clone());
        }
        if Instant::now() >= deadline {
            return None;
        }
        pause(50).await;
    }
}

fn mark(told: &Told) -> usize {
    told.lock().unwrap().len()
}

/// The parts of the protocol a PC's desktop serves, as a phone uses them: the menu bar, the launcher, a window shown
/// and closed, an app opened, and text focus. Works on the test file's Notepad, whose title has "typing" in it.
async fn desk_test<F, Fut>(connection: &Connection, log: &Log, told: &Told, out: &Path, checkpoint: &mut F) -> anyhow::Result<()>
where
    F: FnMut(&'static str) -> Fut,
    Fut: Future<Output = anyhow::Result<()>>,
{
    let verdict = |what: &str, ok: bool| log.line(format!("{} {what}", if ok { "PASS" } else { "FAIL" }));

    // The launcher: lists, then icons and previews.
    let at = mark(told);
    send(connection, ControlRequest::Stage(StageRequest::Launcher { cached_icons: vec![] })).await?;
    let Some(ControlResponse::Launcher(contents)) =
        wait_for(told, at, 20, |response| matches!(response, ControlResponse::Launcher(_))).await
    else {
        verdict("launcher listed", false);
        bail!("no launcher");
    };
    verdict(&format!("launcher: {} windows, {} pins, {} apps", contents.windows.len(), contents.dock.len(), contents.apps.len()), !contents.apps.is_empty());
    for window in &contents.windows {
        log.line(format!("  window {} pid {} {:?} app {:?} {:.0}x{:.0}", window.id, window.pid, window.title, window.app_name, window.width, window.height));
    }
    for app in &contents.dock {
        log.line(format!("  pin {:?} running {} {}", app.name, app.is_running, app.path));
    }
    for app in contents.apps.iter().take(8) {
        log.line(format!("  app {:?} ({:?}) {}", app.name, app.file_name, app.path));
    }
    fs::write(out.join("launcher.txt"), format!("{contents:#?}"))?;
    let notepad = contents.windows.iter().find(|window| window.title.contains("typing")).map(|window| window.id);
    let calculator_open = contents.windows.iter().any(|window| window.app_path.as_deref().is_some_and(|path| path.contains("Calculator")));
    let calculator = contents
        .apps
        .iter()
        .find(|app| app.path.contains("Microsoft.WindowsCalculator"))
        .map(|app| app.path.clone());
    pause(8000).await;

    // The test file's window, shown on the stage.
    let Some(notepad) = notepad else { bail!("no window with \"typing\" in its title") };
    let at = mark(told);
    send(connection, ControlRequest::Stage(StageRequest::ShowWindow { id: notepad })).await?;
    let shown = wait_for(told, at, 5, |response| {
        matches!(response, ControlResponse::StageWindow(StageWindow::Shown {} | StageWindow::LaunchFailed { .. }))
    })
    .await;
    verdict(&format!("show the test window: {shown:?}"), matches!(shown, Some(ControlResponse::StageWindow(StageWindow::Shown {}))));
    pause(500).await;
    checkpoint("shown").await?;

    // The menu bar (pushed automatically by the host), and every menu of it.
    let bar = wait_for(told, 0, 10, |response| matches!(response, ControlResponse::MenuBar(_))).await;
    let Some(ControlResponse::MenuBar(bar)) = bar else { bail!("no menu bar") };
    verdict(&format!("menu bar of {:?}: {:?}", bar.app_name, bar.titles), !bar.titles.is_empty());
    let mut select_all = None;
    for index in 0..bar.titles.len() {
        let at = mark(told);
        send(
            connection,
            ControlRequest::Menu(MenuRequest::Fetch {
                source: MenuSource::Bar { pid: bar.pid, index: Integer(index as i64) },
            }),
        )
        .await?;
        let menu = wait_for(told, at, 15, |response| matches!(response, ControlResponse::Menu { .. })).await;
        match menu {
            Some(ControlResponse::Menu { items, failure: None, .. }) => {
                verdict(&format!("menu {:?}: {} items", bar.titles[index], items.len()), !items.is_empty());
                for (position, item) in items.iter().enumerate() {
                    let submenu = item.submenu.as_ref().map(|items| format!(" ▸ {:?}", items.iter().map(|item| item.title.clone()).collect::<Vec<_>>())).unwrap_or_default();
                    log.line(format!("    {:?} enabled {} mark {:?} shortcut {:?}{submenu}", item.title, item.is_enabled, item.mark, item.shortcut));
                    if item.shortcut.as_deref() == Some("⌘A") {
                        select_all = Some((Integer(index as i64), vec![Integer(position as i64)]));
                    }
                }
            }
            other => verdict(&format!("menu {:?}: {other:?}", bar.titles[index]), false),
        }
    }
    pause(500).await;
    checkpoint("menus-read").await?;

    // Text focus: a click in the text, typing, the phone leaving it, and a click taking it back in.
    let at = mark(told);
    click(connection, 0.5, 0.5, 1).await?;
    let focus = wait_for(told, at, 3, |response| matches!(response, ControlResponse::TextInput { state: Some(_), focused: true })).await;
    verdict(&format!("click in the text: {focus:?}"), focus.is_some());
    let at = mark(told);
    type_keys(connection, "focus test").await?;
    let moved = wait_for(told, at, 3, |response| matches!(response, ControlResponse::TextInput { state: Some(_), focused: false })).await;
    verdict(&format!("typing moves the caret: {moved:?}"), moved.is_some());
    let at = mark(told);
    send(connection, ControlRequest::LeaveTextInput {}).await?;
    let left = wait_for(told, at, 3, |response| matches!(response, ControlResponse::TextInput { state: None, .. })).await;
    verdict("leaving the input", left.is_some());
    let at = mark(told);
    click(connection, 0.5, 0.6, 1).await?;
    let back = wait_for(told, at, 3, |response| matches!(response, ControlResponse::TextInput { state: Some(_), focused: true })).await;
    verdict("a click takes it back in", back.is_some());

    // A menu item pressed: Select All, then the typing is cleared.
    match select_all {
        Some((index, item)) => {
            let at = mark(told);
            send(
                connection,
                ControlRequest::Menu(MenuRequest::Press { source: MenuSource::Bar { pid: bar.pid, index }, item }),
            )
            .await?;
            let failed = wait_for(told, at, 2, |response| matches!(response, ControlResponse::ActionFailed { .. })).await;
            verdict(&format!("press Select All: {failed:?}"), failed.is_none());
            pause(500).await;
            checkpoint("selected-by-menu").await?;
            key(connection, 0xFF08).await?;
        }
        None => verdict("a Select All item (⌘A) in the menus", false),
    }
    pause(300).await;
    checkpoint("cleared").await?;

    // An app opened from the launcher, then closed: Calculator, unless one is open already.
    match (calculator, calculator_open) {
        (Some(path), false) => {
            let at = mark(told);
            send(connection, ControlRequest::Stage(StageRequest::OpenApp { path: path.clone() })).await?;
            let awaiting = wait_for(told, at, 5, |response| {
                matches!(response, ControlResponse::StageWindow(StageWindow::Awaiting { .. } | StageWindow::LaunchFailed { .. }))
            })
            .await;
            verdict(&format!("open {path}: {awaiting:?}"), matches!(awaiting, Some(ControlResponse::StageWindow(StageWindow::Awaiting { .. }))));
            let launched = wait_for(told, at, 12, |response| {
                matches!(
                    response,
                    ControlResponse::StageWindow(StageWindow::Shown {} | StageWindow::NoWindow {} | StageWindow::LaunchFailed { .. })
                )
            })
            .await;
            verdict(&format!("its window: {launched:?}"), matches!(launched, Some(ControlResponse::StageWindow(StageWindow::Shown {}))));
            pause(1500).await;
            checkpoint("calculator").await?;
            let at = mark(told);
            send(connection, ControlRequest::Stage(StageRequest::Launcher { cached_icons: vec![] })).await?;
            let Some(ControlResponse::Launcher(contents)) = wait_for(told, at, 20, |response| matches!(response, ControlResponse::Launcher(_))).await else { bail!("no launcher") };
            let window = contents.windows.iter().find(|window| window.app_path.as_deref().is_some_and(|path| path.contains("Calculator")));
            log.line(format!("  calculator's window: {window:?}"));
            if let Some(window) = window {
                pause(3000).await;
                let at = mark(told);
                send(connection, ControlRequest::Stage(StageRequest::CloseWindow { id: Some(window.id) })).await?;
                let closed = wait_for(told, at, 6, |response| matches!(response, ControlResponse::Launcher(_) | ControlResponse::ActionFailed { .. })).await;
                verdict("close it: the launcher comes back", matches!(closed, Some(ControlResponse::Launcher(_))));
                let gone = wait_for(told, at, 3, |response| matches!(response, ControlResponse::StageWindow(StageWindow::Closed {}))).await;
                verdict("the phone hears its window closed", gone.is_some());
            } else {
                verdict("calculator listed among the windows", false);
            }
        }
        (None, _) => verdict("Calculator in Start", false),
        (_, true) => log.line("Calculator is open already: not opened or closed by the test"),
    }

    // Back to the test file.
    let at = mark(told);
    send(connection, ControlRequest::Stage(StageRequest::ShowWindow { id: notepad })).await?;
    let shown = wait_for(told, at, 5, |response| {
        matches!(response, ControlResponse::StageWindow(StageWindow::Shown {} | StageWindow::LaunchFailed { .. }))
    })
    .await;
    verdict("the test window again", matches!(shown, Some(ControlResponse::StageWindow(StageWindow::Shown {}))));
    pause(800).await;
    checkpoint("end").await?;
    Ok(())
}
