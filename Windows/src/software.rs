//! OpenH264, which encodes H.264 on the CPU where the GPU has no encoder for it. Each picture is cut into slices, one a
//! core, and the bitrate is kept by the clock: a screen that stood still has room for a large picture. When it still
//! falls behind, `Effort` makes the pictures smaller.

use std::ffi::c_int;
use std::time::{Duration, Instant};

use openh264::encoder::{BitRate, EncoderConfig, FrameRate, FrameType, RateControlMode, UsageType, VuiConfig};
use openh264::{OpenH264API, Timestamp};
use openh264_sys2::{
    ENCODER_OPTION, ENCODER_OPTION_BITRATE, ENCODER_OPTION_SVC_ENCODE_PARAM_EXT, SBitrateInfo, SEncParamExt,
    SM_FIXEDSLCNUM_SLICE, SPATIAL_LAYER_ALL,
};
use pinnace_protocol::codec::VideoCodec;

use crate::encode::Yuv420;
use crate::units::{Encoded, Packer};

/// The most it sends at.
pub const MAX_BITRATE: u32 = 8_000_000;
/// The most pixels it takes on: about 1920 × 1250. Larger monitors are scaled down to it.
pub const MAX_PIXELS: u64 = 2_400_000;
/// It keeps up with 30 pictures a second at that size on most PCs.
pub const MAX_FPS: u32 = 30;
/// The most threads OpenH264 works with.
const MAX_SLICES: usize = 4;

/// As many slices as this PC encodes side by side.
pub fn slices() -> u32 {
    std::thread::available_parallelism().map_or(1, |cores| cores.get().min(MAX_SLICES)) as u32
}

pub struct Encoder {
    encoder: openh264::encoder::Encoder,
    clock: Clock,
    packer: Packer,
}

impl Encoder {
    /// For `width` × `height` pictures, each in `slices` slices.
    pub fn open(width: usize, height: usize, bitrate: u32, fps: u32, slices: u32) -> anyhow::Result<Self> {
        let config = EncoderConfig::new()
            .bitrate(BitRate::from_bps(bitrate))
            .max_frame_rate(FrameRate::from_hz(fps as f32))
            .usage_type(UsageType::ScreenContentRealTime)
            .rate_control_mode(RateControlMode::Timestamp)
            // A picture the encoder skips to keep to the bitrate is tried again with the next.
            .skip_frames(true)
            .vui(VuiConfig::bt709());
        let encoder = openh264::encoder::Encoder::with_api_config(OpenH264API::from_source(), config)?;
        let mut opened = Encoder { encoder, clock: Clock::new(), packer: Packer::new(VideoCodec::H264) };
        // The crate starts OpenH264 at its first picture, always with a single slice, which can be changed only then.
        opened.encoder.encode(&Yuv420::i420(width, height))?;
        let mut params = SEncParamExt::default();
        opened.option(ENCODER_OPTION_SVC_ENCODE_PARAM_EXT, &mut params, false)?;
        params.iMultipleThreadIdc = slices as u16;
        params.sSpatialLayers[0].sSliceArgument.uiSliceMode = SM_FIXEDSLCNUM_SLICE;
        params.sSpatialLayers[0].sSliceArgument.uiSliceNum = slices;
        // The bitrate to start at is none to stay under.
        params.sSpatialLayers[0].iMaxSpatialBitrate = MAX_BITRATE as c_int;
        opened.option(ENCODER_OPTION_SVC_ENCODE_PARAM_EXT, &mut params, true)?;
        Ok(opened)
    }

    /// Encodes `picture`, as a keyframe when `keyframe`. `None` when the encoder skipped it.
    pub fn encode(&mut self, picture: &Yuv420, keyframe: bool) -> anyhow::Result<Option<Encoded>> {
        anyhow::ensure!(!picture.interleaved(), "OpenH264 takes I420");
        if keyframe {
            self.encoder.force_intra_frame();
        }
        let stream = self.encoder.encode_at(picture, self.clock.at(Instant::now()))?;
        let keyframe = matches!(stream.frame_type(), FrameType::IDR | FrameType::I);
        Ok(self.packer.pack(&stream.to_vec(), keyframe))
    }

    /// Changes the bitrate on the go, with no keyframe.
    pub fn set_bitrate(&mut self, bitrate: u32) -> anyhow::Result<()> {
        let mut wanted = SBitrateInfo { iLayer: SPATIAL_LAYER_ALL, iBitrate: bitrate as c_int };
        self.option(ENCODER_OPTION_BITRATE, &mut wanted, true)
    }

    /// Reads `option` into `value`, or sets it to that.
    fn option<T>(&mut self, option: ENCODER_OPTION, value: &mut T, set: bool) -> anyhow::Result<()> {
        // SAFETY: each option is given the type OpenH264 has for it, which it reads or writes within the call.
        let result = unsafe {
            let api = self.encoder.raw_api();
            let value = std::ptr::from_mut(value).cast();
            if set { api.set_option(option, value) } else { api.get_option(option, value) }
        };
        anyhow::ensure!(result == 0, "OpenH264 doesn't take option {option}: {result}");
        Ok(())
    }
}

/// The time OpenH264 keeps the bitrate by.
struct Clock {
    last: Instant,
    time: Duration,
}

impl Clock {
    /// The longest a pause counts. OpenH264 takes one over a second for a clock set wrong, and counts a single frame's
    /// time; its budget is full again well before that.
    const LONGEST: Duration = Duration::from_millis(960);

    fn new() -> Self {
        Clock { last: Instant::now(), time: Duration::ZERO }
    }

    /// Always later than the time before: OpenH264 makes up its own otherwise.
    fn at(&mut self, now: Instant) -> Timestamp {
        self.time += now.duration_since(self.last).clamp(Duration::from_millis(1), Self::LONGEST);
        self.last = now;
        Timestamp::from_millis(self.time.as_millis() as u64)
    }
}

/// How large the pictures may be for this PC to keep up, in percent of the size they would go out at, from how long
/// each takes: the same steps as on a slow link (`PictureShape`).
pub struct Effort {
    percent: u8,
    /// What the last pictures of `size` percent took, newest last.
    times: Vec<Duration>,
    size: u8,
    /// How many pictures have to show room before they get larger, which doubles each time that didn't last.
    patience: usize,
    raised: bool,
}

impl Effort {
    /// The longest a picture may take: 25 a second still look fluid.
    const BUDGET: Duration = Duration::from_millis(40);
    /// How many pictures, by the one in their middle, show that it is too long. A lone slow one doesn't.
    const SLOW: usize = 10;
    const PATIENCE: usize = 90;

    pub fn new() -> Self {
        Effort { percent: 100, times: Vec::new(), size: 100, patience: Self::PATIENCE, raised: false }
    }

    pub fn percent(&self) -> u8 {
        self.percent
    }

    /// A picture of `size` percent, which a slow link may hold below `percent`, took `time` to load and encode.
    pub fn took(&mut self, size: u8, time: Duration) {
        if size != std::mem::replace(&mut self.size, size) {
            self.times.clear();
        }
        self.times.push(time);
        let latest = &self.times[self.times.len().saturating_sub(Self::SLOW)..];
        if latest.len() == Self::SLOW && quantile(latest, 50) > Self::BUDGET {
            self.percent = if size > 75 { 75 } else { 50 };
            if std::mem::take(&mut self.raised) {
                self.patience = (self.patience * 2).min(Self::PATIENCE * 16);
            }
            return;
        }
        if size != self.percent || size == 100 {
            self.times.drain(..self.times.len().saturating_sub(Self::SLOW));
        } else if self.times.len() >= self.patience {
            // The work goes with the pixels. Most pictures, not only the one in the middle, have to leave room to spare.
            let larger = if size < 75 { 75 } else { 100 };
            let growth = f64::from(larger) * f64::from(larger) / (f64::from(size) * f64::from(size));
            if quantile(&self.times, 90).mul_f64(growth) < Self::BUDGET * 7 / 10 {
                self.percent = larger;
                self.raised = true;
            }
            self.times.clear();
        }
    }
}

/// The time `percent` of `times`, of which there is at least one, stay within.
fn quantile(times: &[Duration], percent: usize) -> Duration {
    let mut times = times.to_vec();
    times.sort_unstable();
    times[(times.len() * percent / 100).min(times.len() - 1)]
}

#[cfg(test)]
mod tests {
    use openh264::decoder::Decoder;
    use openh264::formats::YUVSource;
    use pinnace_protocol::video::units;

    use super::*;
    use crate::capture::Picture;

    /// A picture no two of which are alike, as a page jumped to is.
    fn noise(width: usize, height: usize, seed: usize) -> Yuv420 {
        let bgra: Vec<u8> = (0..width * height)
            .flat_map(|i| {
                let value = ((i / 3 + seed * 977).wrapping_mul(2_654_435_761) >> 13) as u8;
                [value, value.wrapping_mul(3), value ^ 0x55, 255]
            })
            .collect();
        let mut picture = Yuv420::i420(width, height);
        picture.fill(&Picture { bgra: &bgra, pitch: width * 4, width, height });
        picture
    }

    fn kinds(encoded: &Encoded) -> Vec<u8> {
        units(&encoded.units).unwrap().iter().map(|unit| unit[0] & 0x1f).collect()
    }

    /// As a decoder takes them: each unit after a start code.
    fn annex_b(encoded: &Encoded) -> Vec<u8> {
        units(&encoded.units).unwrap().iter().flat_map(|unit| [&[0, 0, 0, 1], *unit].concat()).collect()
    }

    #[test]
    fn a_picture_goes_out_in_slices_that_decode_to_it() {
        // The last one's sides are no multiples of 16.
        for (width, height) in [(1280, 720), (682, 384), (1366, 768)] {
            let mut encoder = Encoder::open(width, height, 8_000_000, 30, 4).unwrap();
            let mut decoder = Decoder::new().unwrap();
            let mut gray = Yuv420::i420(width, height);
            // A little brighter each time: for another picture altogether the encoder starts over with a keyframe.
            for (index, level) in [60u8, 63, 66].into_iter().enumerate() {
                let bgra = [level, level, level, 255].repeat(width * height);
                gray.fill(&Picture { bgra: &bgra, pitch: width * 4, width, height });
                let encoded = encoder.encode(&gray, index == 0).unwrap().expect("each picture comes out");
                assert_eq!(encoded.keyframe, index == 0);
                let expected: &[u8] = if index == 0 { &[7, 8, 5, 5, 5, 5] } else { &[1, 1, 1, 1] };
                assert_eq!(kinds(&encoded), expected, "SPS and PPS lead a keyframe, then a unit a slice");
                let decoded = decoder.decode(&annex_b(&encoded)).unwrap().expect("a picture");
                assert_eq!(decoded.dimensions(), (width, height));
                assert!(decoded.y()[..width].iter().all(|y| y.abs_diff(gray.y()[0]) <= 4));
            }
        }
    }

    #[test]
    fn the_bitrate_changes_with_no_keyframe() {
        let mut encoder = Encoder::open(640, 360, 100_000, 30, 2).unwrap();
        // A video plays in the top quarter of a page that stands still.
        let bgra = |seed: usize| noise(640, 360, seed).y().iter().flat_map(|y| [*y; 4]).collect::<Vec<u8>>();
        let page = bgra(0);
        let mut video = (1..).map(|seed| {
            let bgra = [&bgra(seed)[..640 * 90 * 4], &page[640 * 90 * 4..]].concat();
            let mut picture = Yuv420::i420(640, 360);
            picture.fill(&Picture { bgra: &bgra, pitch: 640 * 4, width: 640, height: 360 });
            picture
        });
        encoder.encode(&video.next().unwrap(), true).unwrap();
        let mut skipped = [0; 2];
        for (skipped, bitrate) in skipped.iter_mut().zip([100_000, MAX_BITRATE]) {
            encoder.set_bitrate(bitrate).unwrap();
            for picture in video.by_ref().take(20) {
                std::thread::sleep(Duration::from_millis(33));
                match encoder.encode(&picture, false).unwrap() {
                    Some(encoded) => assert!(!encoded.keyframe),
                    None => *skipped += 1,
                }
            }
        }
        assert!(skipped[0] > 10 && skipped[1] < 5, "{skipped:?} of 20, past the bitrate it was opened at");
    }

    #[test]
    fn a_pause_makes_room_for_a_picture() {
        let mut encoder = Encoder::open(640, 360, 1_000_000, 30, 2).unwrap();
        encoder.encode(&noise(640, 360, 0), true).unwrap();
        // Faster than the bitrate allows, until it skips one.
        let skipped = (1..60).any(|seed| encoder.encode(&noise(640, 360, seed), false).unwrap().is_none());
        assert!(skipped);
        std::thread::sleep(Duration::from_millis(1200));
        assert!(encoder.encode(&noise(640, 360, 99), false).unwrap().is_some());
    }

    #[test]
    fn a_long_pause_counts_as_just_under_a_second() {
        let mut clock = Clock::new();
        let start = clock.last;
        let mut at = |milliseconds| clock.at(start + Duration::from_millis(milliseconds));
        assert_eq!(at(0), Timestamp::from_millis(1), "never 0, and never twice the same");
        assert_eq!(at(0), Timestamp::from_millis(2));
        assert_eq!(at(33), Timestamp::from_millis(35));
        assert_eq!(at(10_033), Timestamp::from_millis(995));
    }

    fn take(effort: &mut Effort, pictures: usize, milliseconds: u64) -> u8 {
        for _ in 0..pictures {
            effort.took(effort.percent(), Duration::from_millis(milliseconds));
        }
        effort.percent()
    }

    #[test]
    fn pictures_get_smaller_while_they_take_too_long() {
        let mut effort = Effort::new();
        assert_eq!(take(&mut effort, 500, 38), 100);
        assert_eq!(take(&mut effort, 4, 200), 100, "a few slow ones change nothing");
        assert_eq!(take(&mut effort, 100, 38), 100);
        assert_eq!(take(&mut effort, 5, 90), 75, "half of the last ten do");
        assert_eq!(take(&mut effort, 9, 50), 75, "those of the size before count no more");
        assert_eq!(take(&mut effort, 1, 50), 50);
        assert_eq!(take(&mut effort, 100, 90), 50, "there is no smaller one");
    }

    #[test]
    fn they_get_larger_once_there_is_room_and_wait_longer_when_that_didnt_last() {
        let mut effort = Effort::new();
        take(&mut effort, 10, 60);
        assert_eq!(take(&mut effort, 1000, 20), 75, "whole, they would take 36 ms, which leaves too little to spare");
        effort = Effort::new();
        take(&mut effort, 10, 60);
        assert_eq!(take(&mut effort, 89, 10), 75);
        assert_eq!(take(&mut effort, 1, 10), 100);
        assert_eq!(take(&mut effort, 10, 60), 75);
        assert_eq!(take(&mut effort, 179, 10), 75);
        assert_eq!(take(&mut effort, 1, 10), 100);
    }

    #[test]
    fn a_size_the_link_keeps_small_says_nothing_of_a_larger_one() {
        let mut effort = Effort::new();
        for _ in 0..200 {
            effort.took(50, Duration::from_millis(5));
        }
        assert_eq!(effort.percent(), 100);
        for _ in 0..10 {
            effort.took(75, Duration::from_millis(60));
        }
        assert_eq!(effort.percent(), 50);
    }
}
