//! The device's microphone as an input of this PC: an emulated USB microphone (`device`), plugged into a virtual USB
//! controller (`controller`) while a device that can record is connected, which apps record the device from.
//!
//! Windows makes a microphone the default input as it is plugged in, and goes back to the one before as it is pulled
//! out. The host asks for the sound (`captureWanted`) only while some app records, and asks one session at a time: the
//! newest to start takes the microphone over. The device sends one Opus frame a packet, 48 kHz mono, 480 samples
//! (section 7), decoded by a decoder started afresh each time an app starts recording and played behind about 40 ms of
//! queue, which rides out the network's jitter.

mod controller;
mod device;

use std::collections::VecDeque;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, mpsc};
use std::time::Duration;

use opus_rs::OpusDecoder;

use controller::Plugged;
/// Whether there is a controller to plug the microphone into, for `hello` to offer the microphone.
pub use controller::is_installed;
pub use device::hardware_id;

/// Samples in one of the device's packets: 10 ms.
const PACKET: usize = 480;
/// Lost packets made up before the next one, at most: the rest of a longer gap is left out.
const CONCEAL: u32 = 4;
/// Samples queued before playing starts, and again after the queue ran dry: 40 ms.
const START: usize = 1_920;
/// Past 150 ms queued, the oldest goes, down to `START`: a burst after a stall doesn't stay on as delay.
const MOST: usize = 7_200;
/// How long the microphone stays plugged in after the last device left: pulling it out ends the recording of the app
/// that uses it, which a device that comes right back should find going on.
const SPARE_TIME: Duration = Duration::from_secs(5);

static MICROPHONE: LazyLock<(Arc<Sound>, mpsc::Sender<()>)> = LazyLock::new(|| {
    let sound = Arc::new(Sound::default());
    let (changed, changes) = mpsc::channel();
    let heard = Arc::clone(&sound);
    let spawned = std::thread::Builder::new()
        .name("pinnace-microphone".into())
        .spawn(move || keep_plugged(&heard, &changes));
    if let Err(error) = spawned {
        log::error!("No thread for the microphone: {error}");
    }
    (sound, changed)
});

/// One session's hold on the microphone, until it is dropped or a newer session takes the microphone over.
pub struct Microphone {
    claim: u64,
}

impl Drop for Microphone {
    fn drop(&mut self) {
        MICROPHONE.0.release(self.claim);
        let _ = MICROPHONE.1.send(());
    }
}

impl Microphone {
    /// Takes the microphone over from the session that had it. `want` hears each time this session's device is to send
    /// its sound or to stop, the last time once this hold ends.
    pub fn claim(want: impl Fn(bool) + Send + 'static) -> Microphone {
        let claim = MICROPHONE.0.claim(want);
        let _ = MICROPHONE.1.send(());
        Microphone { claim }
    }

    /// One packet of the device's sound, which came after `lost` that never arrived.
    pub fn play(&self, payload: &[u8], lost: u32) {
        MICROPHONE.0.play(self.claim, payload, lost);
    }
}

/// Plugs the microphone in while a session holds it, and pulls it out `SPARE_TIME` after the last one let go.
fn keep_plugged(sound: &Arc<Sound>, changes: &mpsc::Receiver<()>) {
    let port = match device::start(Arc::clone(sound)) {
        Ok(port) => port,
        Err(error) => return log::error!("The microphone has no port of its own: {error}"),
    };
    let mut plugged: Option<Plugged> = None;
    loop {
        let held = sound.lock().want.is_some();
        if held && plugged.is_none() {
            plugged = Plugged::new(port)
                .inspect_err(|error| log::error!("The microphone can't be plugged in: {error}"))
                .ok();
        }
        if held || plugged.is_none() {
            let Ok(()) = changes.recv() else { return };
        } else if changes.recv_timeout(SPARE_TIME).is_err() {
            plugged = None;
        }
    }
}

/// What the emulated microphone hears: the sound of the device whose session holds it, and silence for what is missing.
#[derive(Default)]
struct Sound(Mutex<State>);

#[derive(Default)]
struct State {
    /// How many sessions have claimed the microphone, which numbers the last one's hold.
    claims: u64,
    /// The last one's `want`, until it lets go.
    want: Option<Box<dyn Fn(bool) + Send>>,
    /// Whether an app records.
    recording: bool,
    /// The holder's sound, while an app records it.
    stream: Option<Stream>,
}

impl Sound {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn claim(&self, want: impl Fn(bool) + Send + 'static) -> u64 {
        let mut state = self.lock();
        state.stop();
        state.claims += 1;
        state.want = Some(Box::new(want));
        state.start();
        state.claims
    }

    fn release(&self, claim: u64) {
        let mut state = self.lock();
        if state.claims == claim {
            state.stop();
            state.want = None;
        }
    }

    /// What comes while no app records, or from a session that lost the microphone, is dropped.
    fn play(&self, claim: u64, payload: &[u8], lost: u32) {
        let mut state = self.lock();
        if state.claims == claim
            && let Some(stream) = &mut state.stream
        {
            stream.push(payload, lost);
        }
    }

    /// An app started recording, or the last one stopped.
    fn set_recording(&self, recording: bool) {
        let mut state = self.lock();
        state.recording = recording;
        if recording { state.start() } else { state.stop() }
    }

    /// The next samples an app records.
    fn fill(&self, samples: &mut [i16]) {
        match &mut self.lock().stream {
            Some(stream) => stream.fill(samples),
            None => samples.fill(0),
        }
    }
}

impl State {
    /// Asks the holder's device for its sound, if an app records and it isn't asked already.
    fn start(&mut self) {
        let Some(want) = self.want.as_ref().filter(|_| self.recording && self.stream.is_none()) else { return };
        match OpusDecoder::new(48_000, 1) {
            Ok(decoder) => {
                self.stream = Some(Stream { decoder, queue: VecDeque::new(), playing: false });
                want(true);
            }
            Err(error) => log::error!("No decoder for the microphone: {error}"),
        }
    }

    fn stop(&mut self) {
        if self.stream.take().is_some()
            && let Some(want) = &self.want
        {
            want(false);
        }
    }
}

struct Stream {
    decoder: OpusDecoder,
    queue: VecDeque<i16>,
    /// Since the queue last reached `START`, until it runs dry.
    playing: bool,
}

impl Stream {
    /// Decodes a packet onto the queue, after making up for those lost before it. A packet of another length than the
    /// protocol's 480 samples is dropped.
    fn push(&mut self, payload: &[u8], lost: u32) {
        let mut pcm = [0f32; PACKET];
        // An empty packet is a lost one: the decoder makes up 10 ms from what it played last.
        for packet in std::iter::repeat_n(&[][..], lost.min(CONCEAL) as usize).chain([payload]) {
            match self.decoder.decode(packet, PACKET, &mut pcm) {
                Ok(count) => self.queue.extend(pcm[..count].iter().map(|sample| (sample * 32_767.0) as i16)),
                Err(error) => log::debug!("An unreadable microphone packet: {error}"),
            }
        }
        if self.queue.len() > MOST {
            self.queue.drain(..self.queue.len() - START);
        }
    }

    fn fill(&mut self, samples: &mut [i16]) {
        self.playing |= self.queue.len() >= START;
        let taken = if self.playing { self.queue.len().min(samples.len()) } else { 0 };
        // Ran dry, as when the network falls behind: playing waits for `START` again rather than stutter on.
        self.playing = taken == samples.len();
        let (sound, silence) = samples.split_at_mut(taken);
        sound.iter_mut().zip(self.queue.drain(..taken)).for_each(|(slot, sample)| *slot = sample);
        silence.fill(0);
    }
}
