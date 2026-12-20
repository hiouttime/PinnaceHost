//! The PC's sound for a session, as the Mac host's `SystemAudioTap` and `AudioEncoder` give the Mac's: what plays on
//! its speakers, through WASAPI's loopback of the default output, as Opus, 48 kHz stereo, 480 samples a packet
//! (section 7). Once the PC has been silent for 100 ms, one empty packet says so and nothing follows until there is
//! sound again, from an encoder started afresh, as the phone's decoder is.
//!
//! Opus is encoded in Rust (`opus-rs`), so the host builds without a C toolchain for it. AAC-ELD, which the Mac sends,
//! has no encoder on Windows: a phone that takes only that gets no sound.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use opus_rs::{Application, OpusEncoder};
use pinnace_core::wire::Channel;
use pinnace_ffi::Frame;
use tokio::sync::mpsc;
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator,
    MMDeviceEnumerator, WAVEFORMATEX, eConsole, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};

const RATE: u32 = 48_000;
const CHANNELS: usize = 2;
/// Samples a channel in one packet: 10 ms.
const PACKET: usize = 480;
/// 100 ms of digital silence, after which the empty packet goes out.
const SILENCE_AFTER: usize = 4_800;
/// As the Mac's AAC-ELD: averaged over time, quiet moments take a few bytes a packet.
const BITRATE: i32 = 128_000;
/// `WAVE_FORMAT_IEEE_FLOAT`.
const IEEE_FLOAT: u16 = 3;
/// `AUDCLNT_BUFFERFLAGS_SILENT`: the buffer is to be read as zeros, whatever it holds.
const BUFFER_SILENT: u32 = 2;

struct Shared {
    on: AtomicBool,
    stopped: AtomicBool,
}

/// The sound of one session, captured and sent on a thread of its own while it is on.
pub struct Audio {
    shared: Arc<Shared>,
}

impl Drop for Audio {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::Relaxed);
    }
}

impl Audio {
    /// Sends each packet on `send`, from now on while `on`.
    pub fn start(on: bool, send: mpsc::UnboundedSender<Frame>) -> Audio {
        let shared = Arc::new(Shared { on: AtomicBool::new(on), stopped: AtomicBool::new(false) });
        let thread_shared = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("pinnace-audio".into())
            .spawn(move || {
                // SAFETY: COM for this thread, undone when it ends.
                let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
                run(&thread_shared, &send);
                if com {
                    // SAFETY: matches the CoInitializeEx above, after every COM object of the thread is gone.
                    unsafe { CoUninitialize() };
                }
            })
            .expect("a thread for audio");
        Audio { shared }
    }

    /// `setAudio`: on, the sound resumes; off, the host sends none.
    pub fn set_on(&self, on: bool) {
        self.shared.on.store(on, Ordering::Relaxed);
    }
}

fn run(shared: &Shared, send: &mpsc::UnboundedSender<Frame>) {
    let mut loopback: Option<Loopback> = None;
    let mut encoder = Packets::new();
    let mut failing_since: Option<Instant> = None;
    while !shared.stopped.load(Ordering::Relaxed) {
        if !shared.on.load(Ordering::Relaxed) {
            // Off: nothing is captured, and the sound starts afresh when it comes back on.
            if loopback.take().is_some() {
                encoder = Packets::new();
                log::info!("Sound off");
            }
            std::thread::sleep(Duration::from_millis(50));
            continue;
        }
        let Some(capture) = loopback.as_mut() else {
            match Loopback::new() {
                Ok(new) => {
                    log::info!("Sound on, from the default output");
                    loopback = Some(new);
                    failing_since = None;
                    // The phone may still hold the end of the sound before: it starts afresh too.
                    encoder = Packets::new();
                    let _ = send.send(audio_frame(Vec::new()));
                }
                Err(error) => {
                    if failing_since.is_none() {
                        log::info!("The PC's sound can't be captured for now: {error}");
                        failing_since = Some(Instant::now());
                    }
                    std::thread::sleep(Duration::from_secs(1));
                }
            }
            continue;
        };
        match capture.read(|samples| encoder.push(samples, send)) {
            Ok(0) => encoder.idle(send),
            Ok(_) => {}
            Err(error) => {
                // The output changed, as when headphones go in: the new default is captured instead.
                log::info!("The sound capture restarts: {error}");
                loopback = None;
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn audio_frame(payload: Vec<u8>) -> Frame {
    Frame { channel: Channel::Audio, payload, took_us: 0, lost: 0 }
}

/// The output's sound as WASAPI shares it, converted by Windows to 48 kHz stereo floats.
struct Loopback {
    client: IAudioClient,
    capture: IAudioCaptureClient,
}

impl Drop for Loopback {
    fn drop(&mut self) {
        // SAFETY: a plain COM call on a live client.
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

impl Loopback {
    fn new() -> windows::core::Result<Self> {
        let format = WAVEFORMATEX {
            wFormatTag: IEEE_FLOAT,
            nChannels: CHANNELS as u16,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * (CHANNELS as u32) * 4,
            nBlockAlign: (CHANNELS as u16) * 4,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        // SAFETY: COM calls on this thread's apartment; `format` lives for the call that reads it.
        unsafe {
            let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let output = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: IAudioClient = output.Activate(CLSCTX_ALL, None)?;
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                // 100 ms of room, read every 5.
                1_000_000,
                0,
                &format,
                None,
            )?;
            let capture: IAudioCaptureClient = client.GetService()?;
            client.Start()?;
            Ok(Loopback { client, capture })
        }
    }

    /// Hands every packet waiting to `take`, as interleaved stereo samples, and returns how many frames there were.
    fn read(&mut self, mut take: impl FnMut(&[f32])) -> windows::core::Result<usize> {
        let mut total = 0;
        // SAFETY: each buffer is read between GetBuffer and ReleaseBuffer, `frames` frames of the format asked for.
        unsafe {
            while self.capture.GetNextPacketSize()? > 0 {
                let mut data: *mut u8 = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                let count = frames as usize * CHANNELS;
                if flags & BUFFER_SILENT != 0 || data.is_null() {
                    take(&vec![0.0; count]);
                } else {
                    take(std::slice::from_raw_parts(data.cast::<f32>(), count));
                }
                self.capture.ReleaseBuffer(frames)?;
                total += frames as usize;
            }
        }
        Ok(total)
    }
}

/// Sound into packets: the samples waiting for a whole packet, and how long it has been silent.
struct Packets {
    encoder: Option<OpusEncoder>,
    waiting: Vec<f32>,
    /// Frames of digital silence in a row.
    silent: usize,
    /// When the loopback last gave anything: it gives nothing at all while nothing plays.
    last_sound: Instant,
}

impl Packets {
    fn new() -> Self {
        Packets { encoder: None, waiting: Vec::new(), silent: 0, last_sound: Instant::now() }
    }

    fn is_silent(&self) -> bool {
        self.silent >= SILENCE_AFTER
    }

    /// The output gave nothing just now. Nothing playing at all is silence too, which counts once 100 ms have passed.
    fn idle(&mut self, send: &mpsc::UnboundedSender<Frame>) {
        if !self.is_silent() && self.last_sound.elapsed() >= Duration::from_millis(100) {
            self.fall_silent(send);
        }
    }

    fn fall_silent(&mut self, send: &mpsc::UnboundedSender<Frame>) {
        self.silent = SILENCE_AFTER;
        // What the encoder still holds is silence too. It starts afresh with the sound, as the phone's decoder does.
        self.encoder = None;
        self.waiting.clear();
        let _ = send.send(audio_frame(Vec::new()));
    }

    fn push(&mut self, samples: &[f32], send: &mpsc::UnboundedSender<Frame>) {
        self.last_sound = Instant::now();
        let was_silent = self.is_silent();
        if samples.iter().all(|sample| *sample == 0.0) {
            self.silent += samples.len() / CHANNELS;
        } else {
            self.silent = 0;
        }
        if self.is_silent() {
            if !was_silent {
                self.fall_silent(send);
            }
            return;
        }
        if self.encoder.is_none() {
            match OpusEncoder::new(RATE as i32, CHANNELS, Application::RestrictedLowDelay) {
                Ok(mut encoder) => {
                    encoder.bitrate_bps = BITRATE;
                    encoder.use_cbr = false;
                    self.encoder = Some(encoder);
                }
                Err(error) => {
                    log::error!("The Opus encoder won't start: {error}");
                    return;
                }
            }
        }
        let Some(encoder) = self.encoder.as_mut() else { return };
        self.waiting.extend_from_slice(samples);
        let mut packet = [0u8; 1276];
        let mut start = 0;
        while self.waiting.len() - start >= PACKET * CHANNELS {
            let pcm = &self.waiting[start..start + PACKET * CHANNELS];
            start += PACKET * CHANNELS;
            match encoder.encode(pcm, PACKET, &mut packet) {
                Ok(length) if length > 0 => {
                    let _ = send.send(audio_frame(packet[..length].to_vec()));
                }
                Ok(_) => {}
                Err(error) => log::error!("Opus encoding failed: {error}"),
            }
        }
        self.waiting.drain(..start);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packets_of(packets: &mut Packets, samples: &[f32]) -> Vec<Vec<u8>> {
        let (send, mut received) = mpsc::unbounded_channel();
        packets.push(samples, &send);
        drop(send);
        let mut out = Vec::new();
        while let Ok(frame) = received.try_recv() {
            assert_eq!(frame.channel, Channel::Audio);
            out.push(frame.payload);
        }
        out
    }

    fn tone(frames: usize) -> Vec<f32> {
        (0..frames).flat_map(|index| {
            let sample = (index as f32 * 440.0 * std::f32::consts::TAU / RATE as f32).sin() * 0.3;
            [sample, sample]
        }).collect()
    }

    #[test]
    fn sound_goes_out_a_packet_every_480_samples() {
        let mut packets = Packets::new();
        let sent = packets_of(&mut packets, &tone(1000));
        assert_eq!(sent.len(), 2, "two whole packets; 40 frames wait for the next");
        assert!(sent.iter().all(|packet| !packet.is_empty() && packet.len() <= 1276));
        // The second call completes the third packet.
        assert_eq!(packets_of(&mut packets, &tone(440)).len(), 1);
    }

    #[test]
    fn silence_sends_one_empty_packet_then_nothing() {
        let mut packets = Packets::new();
        assert_eq!(packets_of(&mut packets, &tone(480)).len(), 1);
        // A buffer that brings the silence to 100 ms ends it with the empty packet.
        let quiet = vec![0.0; 4800 * CHANNELS];
        let sent = packets_of(&mut packets, &quiet);
        assert_eq!(sent.last(), Some(&Vec::new()), "the empty packet ends it");
        assert!(packets_of(&mut packets, &quiet).is_empty(), "nothing while it stays silent");
        // Sound again, from a new encoder.
        let sent = packets_of(&mut packets, &tone(480));
        assert_eq!(sent.len(), 1);
        assert!(!sent[0].is_empty());
    }
}
