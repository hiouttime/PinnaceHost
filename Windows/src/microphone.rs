//! The device's microphone as an input of this PC: an emulated USB microphone (`device`), plugged into a virtual USB
//! controller (`controller`) while a device that can record is connected, which apps record the device from.
//!
//! Windows makes a microphone the default input as it is plugged in, and goes back to the one before as it is pulled
//! out. The device sends one Opus frame a packet, 48 kHz mono, 480 samples (section 7), which is played behind about
//! 40 ms of queue, to ride out the network's jitter.

mod controller;
mod device;

use std::collections::VecDeque;
use std::sync::{Arc, LazyLock};

use opus_rs::OpusDecoder;

use crate::source::{Hold, Source};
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

static MICROPHONE: LazyLock<Arc<Source<Sound>>> = LazyLock::new(|| {
    Source::start("pinnace-microphone", |microphone| match device::start(Arc::clone(microphone)) {
        Ok(port) => microphone.keep_plugged(|| {
            Plugged::new(port).inspect_err(|error| log::error!("The microphone can't be plugged in: {error}"))
        }),
        Err(error) => log::error!("The microphone has no port of its own: {error}"),
    })
});

/// One session's hold on the microphone.
pub type Microphone = Hold<Sound>;

impl Microphone {
    /// Takes the microphone over: `want` hears each time this session's device is to send its sound or to stop.
    pub fn claim(want: impl Fn(bool) + Send + 'static) -> Microphone {
        MICROPHONE.claim(want)
    }

    /// One packet of the device's sound, which came after `lost` that never arrived.
    pub fn play(&self, payload: &[u8], lost: u32) {
        self.push(|sound| sound.push(payload, lost));
    }
}

/// The device's sound on its way to the app that records it.
pub struct Sound {
    decoder: OpusDecoder,
    queue: VecDeque<i16>,
    /// Since the queue last reached `START`, until it runs dry.
    playing: bool,
}

impl Default for Sound {
    fn default() -> Self {
        let decoder = OpusDecoder::new(48_000, 1).expect("Opus has 48 kHz mono");
        Sound { decoder, queue: VecDeque::new(), playing: false }
    }
}

impl Sound {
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
