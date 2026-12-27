//! The PC's sound for a session, as the Mac host's `SystemAudioTap` gives the Mac's: what plays on its speakers,
//! through WASAPI's loopback of the default output, made into packets by the shared host's `Packets`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use pinnace_core::wire::Channel;
use pinnace_ffi::Frame;
use pinnace_host_common::{CHANNELS, Packets, RATE};
use tokio::sync::mpsc;
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator,
    MMDeviceEnumerator, WAVEFORMATEX, eConsole, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};

use crate::hardware::Com;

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
                let _com = Com::new();
                run(&thread_shared, &send);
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
    let mut send_packet = |payload: Vec<u8>| {
        let _ = send.send(Frame { channel: Channel::Audio, payload, took_us: 0, lost: 0 });
    };
    let mut loopback: Option<Loopback> = None;
    let mut packets = Packets::default();
    let mut failing_since: Option<Instant> = None;
    while !shared.stopped.load(Ordering::Relaxed) {
        if !shared.on.load(Ordering::Relaxed) {
            // Off: nothing is captured, and the sound starts afresh when it comes back on.
            if loopback.take().is_some() {
                packets = Packets::default();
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
                    packets = Packets::default();
                    send_packet(Vec::new());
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
        match capture.read(|samples| packets.push(samples, &mut send_packet)) {
            Ok(0) => packets.idle(&mut send_packet),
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
