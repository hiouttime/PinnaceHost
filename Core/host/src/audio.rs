//! A host's sound into packets, as the Mac host's `AudioEncoder` makes them: Opus, 48 kHz stereo, 480 samples a packet
//! (section 7). Once the host has been silent for 100 ms, one empty packet says so and nothing follows until there is
//! sound again, from an encoder started afresh, as the phone's decoder is.
//!
//! Opus is encoded in Rust (`opus-rs`), so a host builds without a C toolchain for it. AAC-ELD, which the Mac sends,
//! has no encoder here: a phone that takes only that gets no sound.

use std::time::{Duration, Instant};

use opus_rs::{Application, OpusEncoder};

pub const RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;
/// Samples a channel in one packet: 10 ms.
const PACKET: usize = 480;
/// 100 ms of digital silence, after which the empty packet goes out.
const SILENCE_AFTER: usize = 4_800;
/// As the Mac's AAC-ELD: averaged over time, quiet moments take a few bytes a packet.
const BITRATE: i32 = 128_000;

/// Interleaved stereo samples into packets, each handed to the caller's `send`: the samples waiting for a whole
/// packet, and how long it has been silent.
pub struct Packets {
    encoder: Option<OpusEncoder>,
    waiting: Vec<f32>,
    /// Frames of digital silence in a row.
    silent: usize,
    /// When the capture last gave anything: some give nothing at all while nothing plays.
    last_sound: Instant,
}

impl Default for Packets {
    fn default() -> Self {
        Packets { encoder: None, waiting: Vec::new(), silent: 0, last_sound: Instant::now() }
    }
}

impl Packets {
    /// The capture gave nothing just now. Nothing playing at all is silence too, which counts once 100 ms have passed.
    pub fn idle(&mut self, send: &mut impl FnMut(Vec<u8>)) {
        if !self.is_silent() && self.last_sound.elapsed() >= Duration::from_millis(100) {
            self.fall_silent(send);
        }
    }

    pub fn push(&mut self, samples: &[f32], send: &mut impl FnMut(Vec<u8>)) {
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
            self.encoder = new_encoder();
        }
        let Some(encoder) = self.encoder.as_mut() else { return };
        self.waiting.extend_from_slice(samples);
        let mut packet = [0u8; 1276];
        let whole = self.waiting.len() / (PACKET * CHANNELS) * PACKET * CHANNELS;
        for pcm in self.waiting[..whole].chunks_exact(PACKET * CHANNELS) {
            match encoder.encode(pcm, PACKET, &mut packet) {
                Ok(length) if length > 0 => send(packet[..length].to_vec()),
                Ok(_) => {}
                Err(error) => log::error!("Opus encoding failed: {error}"),
            }
        }
        self.waiting.drain(..whole);
    }

    fn is_silent(&self) -> bool {
        self.silent >= SILENCE_AFTER
    }

    fn fall_silent(&mut self, send: &mut impl FnMut(Vec<u8>)) {
        self.silent = SILENCE_AFTER;
        // What the encoder still holds is silence too. It starts afresh with the sound, as the phone's decoder does.
        self.encoder = None;
        self.waiting.clear();
        send(Vec::new());
    }
}

fn new_encoder() -> Option<OpusEncoder> {
    let mut encoder = OpusEncoder::new(RATE as i32, CHANNELS, Application::RestrictedLowDelay)
        .inspect_err(|error| log::error!("The Opus encoder won't start: {error}"))
        .ok()?;
    encoder.bitrate_bps = BITRATE;
    encoder.use_cbr = false;
    Some(encoder)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packets_of(packets: &mut Packets, samples: &[f32]) -> Vec<Vec<u8>> {
        let mut sent = Vec::new();
        packets.push(samples, &mut |packet| sent.push(packet));
        sent
    }

    fn tone(frames: usize) -> Vec<f32> {
        (0..frames)
            .flat_map(|index| {
                let sample = (index as f32 * 440.0 * std::f32::consts::TAU / RATE as f32).sin() * 0.3;
                [sample, sample]
            })
            .collect()
    }

    #[test]
    fn sound_goes_out_a_packet_every_480_samples() {
        let mut packets = Packets::default();
        let sent = packets_of(&mut packets, &tone(1000));
        assert_eq!(sent.len(), 2, "two whole packets; 40 frames wait for the next");
        assert!(sent.iter().all(|packet| !packet.is_empty() && packet.len() <= 1276));
        // The second call completes the third packet.
        assert_eq!(packets_of(&mut packets, &tone(440)).len(), 1);
    }

    #[test]
    fn silence_sends_one_empty_packet_then_nothing() {
        let mut packets = Packets::default();
        assert_eq!(packets_of(&mut packets, &tone(480)).len(), 1);
        // A buffer that brings the silence to 100 ms ends it with the empty packet.
        let quiet = vec![0.0; SILENCE_AFTER * CHANNELS];
        let sent = packets_of(&mut packets, &quiet);
        assert_eq!(sent.last(), Some(&Vec::new()), "the empty packet ends it");
        assert!(packets_of(&mut packets, &quiet).is_empty(), "nothing while it stays silent");
        // Sound again, from a new encoder.
        let sent = packets_of(&mut packets, &tone(480));
        assert_eq!(sent.len(), 1);
        assert!(!sent[0].is_empty());
    }

    #[test]
    fn nothing_from_the_capture_for_100_ms_is_silence() {
        let mut packets = Packets::default();
        packets_of(&mut packets, &tone(480));
        packets.last_sound -= Duration::from_millis(100);
        let mut sent = Vec::new();
        packets.idle(&mut |packet| sent.push(packet));
        assert_eq!(sent, [Vec::<u8>::new()]);
    }
}
