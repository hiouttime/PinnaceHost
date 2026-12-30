//! The phone as the PC's microphone, without a driver of Pinnace's own: the phone's sound plays into an output whose
//! sound comes back out of an input, a loopback pair other software installed (Steam's streaming devices, VB-Audio's
//! Virtual Cable or VoiceMeeter), and apps record the phone from that input.
//!
//! The host asks for the microphone (`captureWanted`) only while some app records from the pair's input, and asks one
//! session at a time: the newest to start takes the microphone over. The phone sends one Opus frame a packet, 48 kHz
//! mono, 480 samples (section 7), decoded by a decoder started afresh each time the microphone is wanted again and
//! played through WASAPI behind about 40 ms of queue, which rides out the network's jitter.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use opus_rs::OpusDecoder;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
    AudioSessionStateActive, DEVICE_STATE_ACTIVE, EDataFlow, IAudioClient, IAudioRenderClient, IAudioSessionManager2,
    IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, eCapture, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, STGM_READ};

use crate::hardware::Com;

const RATE: u32 = 48_000;
/// Samples in one of the phone's packets: 10 ms.
const PACKET: usize = 480;
/// Lost packets made up before the next one, at most: the rest of a longer gap is left out.
const CONCEAL: u32 = 4;
/// Samples queued before playing starts, and again after the queue ran dry: 40 ms.
const START: usize = 1_920;
/// Past 150 ms queued, the oldest goes, down to `START`: a burst after a stall doesn't stay on as delay.
const MOST: usize = 7_200;
/// How far ahead of the output the samples are written: 30 ms.
const LEAD: u32 = 1_440;
/// `WAVE_FORMAT_IEEE_FLOAT`.
const IEEE_FLOAT: u16 = 3;
/// How often the thread looks for the pair and for an app recording from it. A poll, as the thread is awake anyway:
/// notifications would take a COM object for every session of the input and another for the sessions to come.
const LOOK_EVERY: Duration = Duration::from_millis(500);
/// How often the output is topped up while playing.
const TICK: Duration = Duration::from_millis(5);

/// Outputs whose sound comes back out of an input, by words in their names: the output's, then the input's. The part
/// of a name in brackets names the device, and stays when someone renames the endpoint, as "CABLE Input (VB-Audio
/// Virtual Cable)".
const PAIRS: [(&str, &str); 3] = [
    ("steam streaming speakers", "steam streaming microphone"),
    ("vb-audio virtual cable", "vb-audio virtual cable"),
    ("vb-audio voicemeeter vaio", "vb-audio voicemeeter vaio"),
];

/// The stop flag of the session that took the microphone last, which a newer one sets.
static OWNER: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);

/// Whether a loopback pair is there now, for `hello` to offer the microphone.
pub fn available() -> bool {
    input().is_some()
}

/// The input apps record the phone from, by the name they list it under, while a loopback pair is there.
pub fn input() -> Option<String> {
    let _com = Com::new();
    Pair::find().map(|pair| pair.input_name)
}

/// One session's hold on the microphone, until it is dropped or a newer session takes the microphone over.
pub struct Microphone {
    stopped: Arc<AtomicBool>,
    packets: mpsc::Sender<(Vec<u8>, u32)>,
}

impl Drop for Microphone {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
    }
}

impl Microphone {
    /// Takes the microphone over from the session that had it. `want` hears each time this session's phone is to send
    /// its sound or to stop, the last time once this hold ends.
    pub fn claim(want: impl Fn(bool) + Send + 'static) -> Microphone {
        let stopped = Arc::new(AtomicBool::new(false));
        let (packets, received) = mpsc::channel();
        let previous = OWNER.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).replace(Arc::clone(&stopped));
        if let Some(previous) = previous {
            previous.store(true, Ordering::Relaxed);
        }
        let thread_stopped = Arc::clone(&stopped);
        let spawned = std::thread::Builder::new().name("pinnace-microphone".into()).spawn(move || {
            let _com = Com::new();
            run(&thread_stopped, &received, &want);
        });
        if let Err(error) = spawned {
            log::error!("No thread for the microphone: {error}");
        }
        Microphone { stopped, packets }
    }

    /// One packet of the phone's sound, which came after `lost` that never arrived.
    pub fn play(&self, payload: Vec<u8>, lost: u32) {
        let _ = self.packets.send((payload, lost));
    }
}

fn run(stopped: &AtomicBool, packets: &mpsc::Receiver<(Vec<u8>, u32)>, want: &dyn Fn(bool)) {
    let mut pair: Option<Pair> = None;
    let mut player: Option<Player> = None;
    let mut wanted = false;
    let mut looked: Option<Instant> = None;
    while !stopped.load(Ordering::Relaxed) {
        if looked.is_none_or(|at| at.elapsed() >= LOOK_EVERY) {
            looked = Some(Instant::now());
            if pair.is_none() {
                pair = Pair::find();
                if let Some(found) = &pair {
                    log::info!("The phone's microphone plays into {}", found.name);
                }
            }
            let recording = match pair.as_ref().map(Pair::recording) {
                Some(Ok(recording)) => recording,
                Some(Err(error)) => {
                    log::info!("The microphone's loopback pair is gone: {error}");
                    pair = None;
                    false
                }
                None => false,
            };
            if !recording {
                player = None;
            }
            if recording
                && player.is_none()
                && let Some(found) = &pair
            {
                match Player::open(&found.output) {
                    Ok(opened) => {
                        // What came while the microphone wasn't wanted is old.
                        packets.try_iter().for_each(drop);
                        player = Some(opened);
                    }
                    Err(error) => {
                        log::error!("The microphone can't play into {}: {error}", found.name);
                        break;
                    }
                }
            }
            if player.is_some() != wanted {
                wanted = player.is_some();
                want(wanted);
            }
        }
        match player.as_mut() {
            Some(playing) => {
                packets.try_iter().for_each(|(payload, lost)| playing.push(&payload, lost));
                if let Err(error) = playing.feed() {
                    // As when the endpoint is disabled: the next look finds the pair again, if it is still there.
                    log::info!("The microphone stopped playing: {error}");
                    player = None;
                    pair = None;
                }
            }
            None => packets.try_iter().for_each(drop),
        }
        std::thread::sleep(if player.is_some() { TICK } else { LOOK_EVERY });
    }
    if wanted {
        want(false);
    }
}

/// An output whose sound comes back out of an input, and the input's audio sessions, which tell whether an app records.
struct Pair {
    /// The output's name, for the log.
    name: String,
    output: IMMDevice,
    input_name: String,
    input: IMMDevice,
    sessions: IAudioSessionManager2,
}

impl Pair {
    /// The first of `PAIRS` whose output and input are both active.
    fn find() -> Option<Pair> {
        // SAFETY: COM calls on this thread's apartment, on interfaces that live for them.
        unsafe {
            let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
            let (outputs, inputs) = (endpoints(&devices, eRender), endpoints(&devices, eCapture));
            PAIRS.iter().find_map(|(output_words, input_words)| {
                let (name, output) = outputs.iter().find(|(name, _)| name.to_lowercase().contains(output_words))?;
                let (input_name, input) = inputs.iter().find(|(name, _)| name.to_lowercase().contains(input_words))?;
                Some(Pair {
                    name: name.clone(),
                    output: output.clone(),
                    input_name: input_name.clone(),
                    input: input.clone(),
                    sessions: input.Activate(CLSCTX_ALL, None).ok()?,
                })
            })
        }
    }

    /// Whether an app records from the input now. An error once either end is gone.
    fn recording(&self) -> anyhow::Result<bool> {
        // SAFETY: COM calls on interfaces that live for them.
        unsafe {
            anyhow::ensure!(
                self.output.GetState()? == DEVICE_STATE_ACTIVE && self.input.GetState()? == DEVICE_STATE_ACTIVE,
                "{} is no longer active",
                self.name
            );
            // A snapshot: sessions that start later show in the next one.
            let sessions = self.sessions.GetSessionEnumerator()?;
            Ok((0..sessions.GetCount()?).any(|index| {
                sessions
                    .GetSession(index)
                    .and_then(|session| session.GetState())
                    .is_ok_and(|state| state == AudioSessionStateActive)
            }))
        }
    }
}

/// The active endpoints `flow` goes through, each with its name.
fn endpoints(devices: &IMMDeviceEnumerator, flow: EDataFlow) -> Vec<(String, IMMDevice)> {
    // SAFETY: COM calls on interfaces that live for them; each name's value is freed as it drops.
    unsafe {
        let Ok(collection) = devices.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) else { return Vec::new() };
        (0..collection.GetCount().unwrap_or(0))
            .filter_map(|index| {
                let device = collection.Item(index).ok()?;
                let name = device.OpenPropertyStore(STGM_READ).ok()?.GetValue(&PKEY_Device_FriendlyName).ok()?;
                Some((name.to_string(), device))
            })
            .collect()
    }
}

/// The phone's sound into the pair's output, as 48 kHz mono floats that Windows converts to the output's format.
struct Player {
    client: IAudioClient,
    render: IAudioRenderClient,
    decoder: OpusDecoder,
    queue: VecDeque<f32>,
    /// Since the queue last reached `START`, until it runs dry.
    playing: bool,
}

impl Drop for Player {
    fn drop(&mut self) {
        // SAFETY: a plain COM call on a live client.
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

impl Player {
    fn open(output: &IMMDevice) -> anyhow::Result<Self> {
        let decoder = OpusDecoder::new(RATE as i32, 1).map_err(anyhow::Error::msg)?;
        let format = WAVEFORMATEX {
            wFormatTag: IEEE_FLOAT,
            nChannels: 1,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * 4,
            nBlockAlign: 4,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        // SAFETY: COM calls on this thread's apartment; `format` lives for the call that reads it.
        unsafe {
            let client: IAudioClient = output.Activate(CLSCTX_ALL, None)?;
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                // 100 ms of room, kept `LEAD` full.
                1_000_000,
                0,
                &format,
                None,
            )?;
            let render: IAudioRenderClient = client.GetService()?;
            client.Start()?;
            Ok(Player { client, render, decoder, queue: VecDeque::new(), playing: false })
        }
    }

    /// Decodes a packet onto the queue, after making up for those lost before it. A packet of another length than the
    /// protocol's 480 samples is dropped.
    fn push(&mut self, payload: &[u8], lost: u32) {
        let mut pcm = [0f32; PACKET];
        for _ in 0..lost.min(CONCEAL) {
            // An empty packet is a lost one: the decoder makes up 10 ms from what it played last.
            if let Ok(count) = self.decoder.decode(&[], PACKET, &mut pcm) {
                self.queue.extend(&pcm[..count]);
            }
        }
        match self.decoder.decode(payload, PACKET, &mut pcm) {
            Ok(count) => self.queue.extend(&pcm[..count]),
            Err(error) => log::debug!("An unreadable microphone packet: {error}"),
        }
        if self.queue.len() > MOST {
            self.queue.drain(..self.queue.len() - START);
        }
    }

    /// Tops the output up to `LEAD` ahead: from the queue while playing, and with silence for what it lacks.
    fn feed(&mut self) -> windows::core::Result<()> {
        // SAFETY: the buffer is written between GetBuffer and ReleaseBuffer, `frames` frames of the format asked for.
        unsafe {
            let frames = LEAD.saturating_sub(self.client.GetCurrentPadding()?);
            if frames == 0 {
                return Ok(());
            }
            self.playing |= self.queue.len() >= START;
            let taken = if self.playing { self.queue.len().min(frames as usize) } else { 0 };
            let buffer = std::slice::from_raw_parts_mut(self.render.GetBuffer(frames)?.cast::<f32>(), frames as usize);
            let (sound, silence) = buffer.split_at_mut(taken);
            sound.iter_mut().zip(self.queue.drain(..taken)).for_each(|(slot, sample)| *slot = sample);
            silence.fill(0.0);
            // Ran dry, as when the network falls behind: playing waits for `START` again rather than stutter on.
            if taken < frames as usize {
                self.playing = false;
            }
            self.render.ReleaseBuffer(frames, 0)
        }
    }
}
