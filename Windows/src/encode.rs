//! Pictures to video: BGRA to 4:2:0 YUV at the size the stream goes out at, then the GPU's own encoder through Media
//! Foundation (`hardware`), H.264 or HEVC, or OpenH264 in software, H.264 only, where the GPU has none. The GPU that
//! draws the screen converts its pictures too (`gpu`) when it can encode them as they are; otherwise they come through
//! memory, converted here. Either way the output is the length-prefixed units a video packet carries, a keyframe's
//! parameter sets first (section 7).

use openh264::OpenH264API;
use openh264::encoder::{
    BitRate, Encoder, EncoderConfig, FrameRate, FrameType, RateControlMode, UsageType, VuiConfig,
};
use openh264::formats::YUVSource;
use pinnace_protocol::codec::VideoCodec;
use pinnace_protocol::rate::{MINIMUM_BITRATE, initial_bitrate};

use crate::capture::{Captured, Picture, Stage};
use crate::gpu::Converter;
use crate::hardware;

/// One picture in 4:2:0 YUV: the luma plane, then either both chroma planes (I420, for OpenH264) or their samples
/// interleaved (NV12, for the GPU).
#[derive(Clone)]
pub struct Yuv420 {
    width: usize,
    height: usize,
    interleaved: bool,
    data: Vec<u8>,
}

impl Yuv420 {
    fn new(width: usize, height: usize, interleaved: bool) -> Self {
        assert!(width % 2 == 0 && height % 2 == 0, "4:2:0 needs even sizes");
        Yuv420 { width, height, interleaved, data: vec![0; width * height * 3 / 2] }
    }

    pub fn i420(width: usize, height: usize) -> Self {
        Self::new(width, height, false)
    }

    pub fn nv12(width: usize, height: usize) -> Self {
        Self::new(width, height, true)
    }

    pub fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    pub fn interleaved(&self) -> bool {
        self.interleaved
    }

    pub fn bytes(&self) -> &[u8] {
        &self.data
    }

    /// Fills this picture from `picture`, scaled to this one's size: each pixel from the nearest source pixel, each
    /// chroma sample from the average of its four. Large pictures are converted in bands, one per core.
    pub fn fill(&mut self, picture: &Picture<'_>) {
        let (width, height) = (self.width, self.height);
        let columns: Vec<usize> = (0..width).map(|x| (x * picture.width / width).min(picture.width - 1) * 4).collect();
        let rows: Vec<usize> = (0..height).map(|y| (y * picture.height / height).min(picture.height - 1)).collect();
        let pairs = height / 2;
        let threads = if width * height < 512 * 512 {
            1
        } else {
            std::thread::available_parallelism().map_or(1, |cores| cores.get()).clamp(1, 8)
        };
        let band = pairs.div_ceil(threads);
        let (y_plane, chroma) = self.data.split_at_mut(width * height);
        // Each band's luma rows, then its chroma: one interleaved run (NV12), or a run of each plane (I420).
        let y_bands = y_plane.chunks_mut(band * 2 * width);
        let interleaved = self.interleaved;
        let chroma_bands: Vec<(&mut [u8], &mut [u8])> = if interleaved {
            chroma.chunks_mut(band * width).map(|uv| (uv, &mut [][..])).collect()
        } else {
            let (u_plane, v_plane) = chroma.split_at_mut(width * height / 4);
            u_plane.chunks_mut(band * width / 2).zip(v_plane.chunks_mut(band * width / 2)).collect()
        };
        let work = y_bands.zip(chroma_bands).enumerate();
        let fill_band = |(index, (y_band, (first, second))): (usize, (&mut [u8], (&mut [u8], &mut [u8])))| {
            let first_pair = index * band;
            fill_rows(picture, &columns, &rows[first_pair * 2..], width, y_band, first, second, interleaved);
        };
        if threads == 1 {
            work.for_each(fill_band);
        } else {
            std::thread::scope(|scope| {
                for job in work {
                    scope.spawn(move || fill_band(job));
                }
            });
        }
    }
}

/// Fills the luma rows `y_band` holds, and their chroma, from the source rows `rows` names from its start.
#[allow(clippy::too_many_arguments)]
fn fill_rows(
    picture: &Picture<'_>,
    columns: &[usize],
    rows: &[usize],
    width: usize,
    y_band: &mut [u8],
    first: &mut [u8],
    second: &mut [u8],
    interleaved: bool,
) {
    for pair in 0..y_band.len() / (2 * width) {
        let top = &picture.bgra[rows[pair * 2] * picture.pitch..];
        let bottom = &picture.bgra[rows[pair * 2 + 1] * picture.pitch..];
        let (y_top, y_bottom) = y_band[pair * 2 * width..(pair * 2 + 2) * width].split_at_mut(width);
        for column in 0..width / 2 {
            let (mut r_sum, mut g_sum, mut b_sum) = (0i32, 0i32, 0i32);
            for (dx, offset) in [columns[column * 2], columns[column * 2 + 1]].into_iter().enumerate() {
                for (row, luma) in [(top, &mut *y_top), (bottom, &mut *y_bottom)] {
                    let (b, g, r) = (i32::from(row[offset]), i32::from(row[offset + 1]), i32::from(row[offset + 2]));
                    luma[column * 2 + dx] = luma_709(r, g, b);
                    r_sum += r;
                    g_sum += g;
                    b_sum += b;
                }
            }
            let (r, g, b) = ((r_sum + 2) >> 2, (g_sum + 2) >> 2, (b_sum + 2) >> 2);
            // Each row of coefficients sums to zero, so grays stay neutral.
            let u = clamp(((-26 * r - 86 * g + 112 * b + 128) >> 8) + 128);
            let v = clamp(((112 * r - 102 * g - 10 * b + 128) >> 8) + 128);
            if interleaved {
                let at = pair * width + column * 2;
                first[at] = u;
                first[at + 1] = v;
            } else {
                let at = pair * width / 2 + column;
                first[at] = u;
                second[at] = v;
            }
        }
    }
}

/// BT.709, limited range, as the stream's VUI says.
fn luma_709(r: i32, g: i32, b: i32) -> u8 {
    clamp(((47 * r + 157 * g + 16 * b + 128) >> 8) + 16)
}

fn clamp(value: i32) -> u8 {
    value.clamp(0, 255) as u8
}

/// OpenH264's view of an I420 picture.
impl YUVSource for Yuv420 {
    fn dimensions(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    fn strides(&self) -> (usize, usize, usize) {
        (self.width, self.width / 2, self.width / 2)
    }

    fn y(&self) -> &[u8] {
        &self.data[..self.width * self.height]
    }

    fn u(&self) -> &[u8] {
        let luma = self.width * self.height;
        &self.data[luma..luma + luma / 4]
    }

    fn v(&self) -> &[u8] {
        let luma = self.width * self.height;
        &self.data[luma + luma / 4..]
    }
}

/// The size a `width` × `height` monitor goes out at: whole while it has at most `max_pixels`, else scaled down to fit
/// them, in even numbers.
pub fn encoded_size(width: u32, height: u32, max_pixels: u64) -> (usize, usize) {
    let pixels = u64::from(width) * u64::from(height);
    let scale = if pixels > max_pixels { (max_pixels as f64 / pixels as f64).sqrt() } else { 1.0 };
    let even = |side: u32| (((f64::from(side) * scale) as usize) & !1).max(2);
    (even(width), even(height))
}

/// An encoded picture: its units, each after its u32 big-endian length, and whether it is a keyframe, which then
/// carries its parameter sets first.
pub struct Encoded {
    pub units: Vec<u8>,
    pub keyframe: bool,
}

pub struct H264 {
    encoder: Encoder,
}

impl H264 {
    pub fn new(bitrate: u32, fps: f32) -> anyhow::Result<Self> {
        let config = EncoderConfig::new()
            .bitrate(BitRate::from_bps(bitrate))
            .max_frame_rate(FrameRate::from_hz(fps))
            .usage_type(UsageType::ScreenContentRealTime)
            .rate_control_mode(RateControlMode::Bitrate)
            // A picture the encoder skips to keep to the bitrate is simply not sent.
            .skip_frames(true)
            .vui(VuiConfig::bt709());
        Ok(H264 { encoder: Encoder::with_api_config(OpenH264API::from_source(), config)? })
    }

    /// Encodes `picture`, as a keyframe when `keyframe`. `None` when the encoder skipped it.
    pub fn encode(&mut self, picture: &Yuv420, keyframe: bool) -> anyhow::Result<Option<Encoded>> {
        anyhow::ensure!(!picture.interleaved(), "OpenH264 takes I420");
        if keyframe {
            self.encoder.force_intra_frame();
        }
        let stream = self.encoder.encode(picture)?;
        let frame_type = stream.frame_type();
        if matches!(frame_type, FrameType::Skip | FrameType::Invalid) {
            return Ok(None);
        }
        let mut units = Vec::new();
        for layer in (0..stream.num_layers()).filter_map(|index| stream.layer(index)) {
            for nal in (0..layer.nal_count()).filter_map(|index| layer.nal_unit(index)) {
                let unit = without_start_code(nal);
                if unit.is_empty() {
                    continue;
                }
                units.extend_from_slice(&(unit.len() as u32).to_be_bytes());
                units.extend_from_slice(unit);
            }
        }
        if units.is_empty() {
            return Ok(None);
        }
        Ok(Some(Encoded { units, keyframe: matches!(frame_type, FrameType::IDR | FrameType::I) }))
    }
}

/// `PINNACE_ENCODER=software` keeps the GPU out of it: OpenH264 and H.264 only, as on a PC without a hardware encoder.
fn software_only() -> bool {
    std::env::var("PINNACE_ENCODER").is_ok_and(|value| value.eq_ignore_ascii_case("software"))
}

/// The codec a session's video goes out in: the first the phone offers that this PC encodes, with what encodes it.
/// HEVC only through the GPU; H.264 through the GPU or else OpenH264. Opens each GPU encoder it tries, briefly, so it
/// takes a moment; call it off the session's own task.
pub fn choose_codec(offered: &[VideoCodec]) -> Option<(VideoCodec, String)> {
    let _com = hardware::Com::new();
    for &codec in offered {
        if software_only() {
            if codec == VideoCodec::H264 {
                return Some((codec, "OpenH264 (PINNACE_ENCODER=software)".into()));
            }
            continue;
        }
        match hardware::probe(codec) {
            Ok(name) => return Some((codec, name)),
            Err(error) => log::info!("The GPU doesn't encode {codec:?} here: {error}"),
        }
        if codec == VideoCodec::H264 {
            return Some((codec, "OpenH264".into()));
        }
    }
    None
}

/// Each with the newest picture, as it takes it.
enum Engine {
    /// The pictures never leave the GPU.
    Gpu(hardware::Encoder, Converter),
    /// The GPU's encoder, fed from memory.
    Hardware(hardware::Encoder, Yuv420),
    Software(H264, Yuv420),
}

/// One stream's encoder, the GPU's or OpenH264.
pub struct VideoEncoder {
    engine: Engine,
    width: usize,
    height: usize,
    fps: u32,
    bitrate: u32,
}

/// What a stream asks of its encoder: the codec the session named, the monitor, and the phone's most frames a second
/// and bits per second.
pub struct Wanted {
    pub codec: VideoCodec,
    pub stage: Stage,
    pub fps: i64,
    pub max_bitrate: i64,
}

/// OpenH264's bitrate: it can't change on the go, nor follow the link.
const SOFTWARE_BITRATE: i64 = 8_000_000;

/// The bitrate to send at while the phone allows `max_bitrate`: the GPU's starts where every host's stream does.
fn bitrate_for(max_bitrate: i64, hardware: bool) -> u32 {
    if hardware {
        return initial_bitrate(max_bitrate) as u32;
    }
    max_bitrate.min(SOFTWARE_BITRATE).max(MINIMUM_BITRATE) as u32
}

/// The most pixels OpenH264 takes on: about 1920 × 1250. Larger monitors are scaled down to it.
const SOFTWARE_MAX_PIXELS: u64 = 2_400_000;
/// OpenH264 keeps up with 30 pictures a second at that size on most PCs.
const SOFTWARE_MAX_FPS: u32 = 30;
/// A 4K monitor goes out whole when its pictures stay on the GPU.
const GPU_MAX_PIXELS: u64 = 3840 * 2160;
/// Through memory only a 2560 × 1600 one does, as the pictures are converted to YUV on the CPU.
const HARDWARE_MAX_PIXELS: u64 = 2560 * 1600;
/// As on the Mac: the capture gives at most 60.
const HARDWARE_MAX_FPS: u32 = 60;

impl VideoEncoder {
    /// The GPU's encoder for `wanted.codec`, or for H.264 OpenH264 when the GPU's won't start.
    pub fn open(wanted: &Wanted) -> anyhow::Result<Self> {
        let stage = wanted.stage;
        if !software_only() {
            let fps = wanted.fps.clamp(1, i64::from(HARDWARE_MAX_FPS)) as u32;
            let bitrate = bitrate_for(wanted.max_bitrate, true);
            let (width, height) = encoded_size(stage.width, stage.height, GPU_MAX_PIXELS);
            let on_gpu = Converter::new(stage, (width, height), fps).and_then(|converter| {
                let encoder = hardware::Encoder::open(wanted.codec, width, height, bitrate, fps, Some(&converter))?;
                let mut opened =
                    VideoEncoder { engine: Engine::Gpu(encoder, converter), width, height, fps, bitrate };
                // A blank picture all the way through: a driver that can't do it must fail here, where memory can still
                // take over.
                opened.load_screenshot(vec![0; width * height * 4])?;
                opened.encode(true)?;
                Ok(opened)
            });
            match on_gpu {
                Ok(opened) => return Ok(opened),
                Err(error) => log::info!("The pictures go through memory, as they can't stay on the GPU: {error}"),
            }
            let (width, height) = encoded_size(stage.width, stage.height, HARDWARE_MAX_PIXELS);
            match hardware::Encoder::open(wanted.codec, width, height, bitrate, fps, None) {
                Ok(encoder) => {
                    let engine = Engine::Hardware(encoder, Yuv420::nv12(width, height));
                    return Ok(VideoEncoder { engine, width, height, fps, bitrate });
                }
                Err(error) if wanted.codec == VideoCodec::H264 => {
                    log::warn!("The GPU's H.264 encoder won't start, so OpenH264 encodes: {error}");
                }
                Err(error) => return Err(error),
            }
        }
        anyhow::ensure!(wanted.codec == VideoCodec::H264, "OpenH264 encodes only H.264");
        let (width, height) = encoded_size(stage.width, stage.height, SOFTWARE_MAX_PIXELS);
        let fps = wanted.fps.clamp(1, i64::from(SOFTWARE_MAX_FPS)) as u32;
        let bitrate = bitrate_for(wanted.max_bitrate, false);
        let engine = Engine::Software(H264::new(bitrate, fps as f32)?, Yuv420::i420(width, height));
        Ok(VideoEncoder { engine, width, height, fps, bitrate })
    }

    /// The size pictures go out at.
    pub fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    pub fn fps(&self) -> u32 {
        self.fps
    }

    pub fn bitrate(&self) -> u32 {
        self.bitrate
    }

    /// For the log: which encoder, and the codec.
    pub fn describe(&self) -> String {
        match &self.engine {
            Engine::Gpu(encoder, _) => format!("{:?} on the GPU, start to end ({})", encoder.codec(), encoder.name()),
            Engine::Hardware(encoder, _) => format!("{:?} on the GPU ({})", encoder.codec(), encoder.name()),
            Engine::Software(..) => "H264 in software (OpenH264)".into(),
        }
    }

    /// The converter whose device the screen must be captured on, when the pictures stay on the GPU.
    pub fn converter(&self) -> Option<&Converter> {
        match &self.engine {
            Engine::Gpu(_, converter) => Some(converter),
            _ => None,
        }
    }

    /// Takes the screen's picture as the newest.
    pub fn load(&mut self, captured: Captured<'_>) -> anyhow::Result<()> {
        match &mut self.engine {
            Engine::Gpu(_, converter) => converter.load(&captured),
            Engine::Hardware(_, picture) | Engine::Software(_, picture) => captured.read(|read| picture.fill(&read)),
        }
    }

    /// Takes a screenshot as the newest picture: BGRA at the size pictures go out at, its rows side by side.
    pub fn load_screenshot(&mut self, bgra: Vec<u8>) -> anyhow::Result<()> {
        let (width, height) = (self.width, self.height);
        match &mut self.engine {
            Engine::Gpu(_, converter) => converter.load_screenshot(bgra, width, height)?,
            Engine::Hardware(_, picture) | Engine::Software(_, picture) => {
                picture.fill(&Picture { bgra: &bgra, pitch: width * 4, width, height })
            }
        }
        Ok(())
    }

    /// Encodes the newest picture, as a keyframe when `keyframe`. `None` when the encoder skipped it.
    pub fn encode(&mut self, keyframe: bool) -> anyhow::Result<Option<Encoded>> {
        match &mut self.engine {
            Engine::Gpu(encoder, converter) => {
                encoder.encode_texture(converter.newest().ok_or_else(|| anyhow::anyhow!("no picture yet"))?, keyframe)
            }
            Engine::Hardware(encoder, picture) => encoder.encode(picture, keyframe),
            Engine::Software(encoder, picture) => encoder.encode(picture, keyframe),
        }
    }

    pub fn is_hardware(&self) -> bool {
        !matches!(self.engine, Engine::Software(..))
    }

    /// Sends at `bitrate` from now on, on the GPU's encoder, which changes it on the go.
    pub fn set_bitrate(&mut self, bitrate: u32) -> anyhow::Result<()> {
        let (Engine::Gpu(encoder, _) | Engine::Hardware(encoder, _)) = &mut self.engine else {
            anyhow::bail!("OpenH264 keeps its bitrate")
        };
        anyhow::ensure!(encoder.set_bitrate(bitrate), "the GPU's encoder won't take {bitrate} bps");
        self.bitrate = bitrate;
        Ok(())
    }

    /// Follows the most the phone now allows. The GPU's encoder changes its bitrate on the go; OpenH264 starts over,
    /// so the next picture must be a keyframe, and then this says `true`.
    pub fn set_max_bitrate(&mut self, max_bitrate: i64) -> anyhow::Result<bool> {
        let bitrate = bitrate_for(max_bitrate, self.is_hardware());
        if bitrate == self.bitrate {
            return Ok(false);
        }
        let keyframe = match &mut self.engine {
            Engine::Gpu(encoder, _) | Engine::Hardware(encoder, _) => {
                anyhow::ensure!(encoder.set_bitrate(bitrate), "the GPU's encoder won't take {bitrate} bps");
                false
            }
            Engine::Software(encoder, _) => {
                *encoder = H264::new(bitrate, self.fps as f32)?;
                true
            }
        };
        self.bitrate = bitrate;
        Ok(keyframe)
    }
}

/// A unit as OpenH264 writes it, after its Annex B start code.
fn without_start_code(nal: &[u8]) -> &[u8] {
    if let Some(rest) = nal.strip_prefix(&[0, 0, 0, 1]) {
        rest
    } else if let Some(rest) = nal.strip_prefix(&[0, 0, 1]) {
        rest
    } else {
        nal
    }
}

/// The units of a packet, past their lengths; `None` unless one or more, none empty, fill it exactly. Each app checks
/// a packet's units itself (section 7), and so does this one before it sends its own.
pub fn units(mut packed: &[u8]) -> Option<Vec<&[u8]>> {
    let mut found = Vec::new();
    loop {
        let (length, rest) = packed.split_first_chunk::<4>()?;
        let length = u32::from_be_bytes(*length) as usize;
        if length == 0 || length > rest.len() {
            return None;
        }
        found.push(&rest[..length]);
        packed = &rest[length..];
        if packed.is_empty() {
            return Some(found);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(width: usize, height: usize, bgra: [u8; 4]) -> Vec<u8> {
        bgra.repeat(width * height)
    }

    #[test]
    fn colours_land_where_bt709_puts_them() {
        let white = solid(4, 2, [255, 255, 255, 255]);
        let mut picture = Yuv420::i420(4, 2);
        picture.fill(&Picture { bgra: &white, pitch: 16, width: 4, height: 2 });
        assert!(picture.y().iter().all(|y| *y == 235));
        assert!(picture.u().iter().chain(picture.v()).all(|c| *c == 128));
        let red = solid(4, 2, [0, 0, 255, 255]);
        picture.fill(&Picture { bgra: &red, pitch: 16, width: 4, height: 2 });
        assert_eq!(picture.y()[0], 63);
        assert_eq!(picture.v()[0], 240);
    }

    #[test]
    fn big_monitors_are_scaled_to_fit_in_even_sizes() {
        assert_eq!(encoded_size(1920, 1080, 2_400_000), (1920, 1080));
        let (width, height) = encoded_size(3840, 2160, 2_400_000);
        assert!(width * height <= 2_400_000 && width % 2 == 0 && height % 2 == 0);
        assert!((width as f64 / height as f64 - 16.0 / 9.0).abs() < 0.01, "{width}x{height} keeps the shape");
    }

    #[test]
    fn units_must_fill_the_packet() {
        assert_eq!(units(&[0, 0, 0, 1, 9, 0, 0, 0, 2, 7, 7]), Some(vec![&[9][..], &[7, 7][..]]));
        assert_eq!(units(&[0, 0, 0, 0]), None);
        assert_eq!(units(&[0, 0, 0, 2, 9]), None);
        assert_eq!(units(&[]), None);
    }

    #[test]
    fn a_keyframe_carries_its_parameter_sets_first() {
        let mut encoder = H264::new(2_000_000, 30.0).unwrap();
        let mut picture = Yuv420::i420(320, 240);
        let gray = solid(320, 240, [90, 120, 150, 255]);
        picture.fill(&Picture { bgra: &gray, pitch: 320 * 4, width: 320, height: 240 });
        let first = encoder.encode(&picture, true).unwrap().expect("the first picture is encoded");
        assert!(first.keyframe);
        let kinds: Vec<u8> = units(&first.units).unwrap().iter().map(|unit| unit[0] & 0x1f).collect();
        assert_eq!(&kinds[..2], &[7, 8], "SPS, then PPS");
        assert!(kinds.contains(&5), "an IDR slice");
    }

    /// Needs a monitor and a GPU that encodes, so it runs only when asked: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn the_screens_own_gpu_encodes_its_pictures() {
        for codec in [VideoCodec::Hevc, VideoCodec::H264] {
            let stage = crate::capture::primary_stage().unwrap();
            let mut encoder = VideoEncoder::open(&Wanted { codec, stage, fps: 60, max_bitrate: 20_000_000 }).unwrap();
            println!("{:?}, {}", encoder.size(), encoder.describe());
            assert!(encoder.converter().is_some(), "the pictures stay on the GPU");
            let (width, height) = encoder.size();
            encoder.load_screenshot(pattern(width, height)).unwrap();
            for keyframe in [true, false, false] {
                let encoded = encoder.encode(keyframe).unwrap().expect("each picture comes out");
                assert!(units(&encoded.units).is_some());
                assert!(encoded.keyframe || !keyframe);
            }
        }
    }

    fn pattern(width: usize, height: usize) -> Vec<u8> {
        (0..width * height).flat_map(|i| [(i * 7 % 256) as u8, (i * 13 % 256) as u8, (i * 3 % 256) as u8, 255]).collect()
    }

    #[test]
    fn nv12_holds_the_same_samples_as_i420_band_for_band() {
        // Large enough to be converted in bands, with an odd number of row pairs, scaled from a different size.
        let (width, height) = (1280, 726);
        let bgra = pattern(1500, 800);
        let source = Picture { bgra: &bgra, pitch: 1500 * 4, width: 1500, height: 800 };
        let mut planar = Yuv420::i420(width, height);
        let mut interleaved = Yuv420::nv12(width, height);
        planar.fill(&source);
        interleaved.fill(&source);
        let luma = width * height;
        assert_eq!(planar.y(), &interleaved.bytes()[..luma]);
        let uv = &interleaved.bytes()[luma..];
        assert!(planar.u().iter().zip(planar.v()).enumerate().all(|(i, (u, v))| uv[i * 2] == *u && uv[i * 2 + 1] == *v));
        // And bands give what one pass does: a picture under the threshold is converted whole.
        let mut small = Yuv420::i420(400, 300);
        let bgra_small = pattern(400, 300);
        small.fill(&Picture { bgra: &bgra_small, pitch: 1600, width: 400, height: 300 });
        assert_eq!(small.y()[400 * 150 + 7], luma_709(
            i32::from(bgra_small[(400 * 150 + 7) * 4 + 2]),
            i32::from(bgra_small[(400 * 150 + 7) * 4 + 1]),
            i32::from(bgra_small[(400 * 150 + 7) * 4]),
        ));
    }

    /// How long the conversion takes at a 1440p monitor's size: `cargo test --release -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn conversion_keeps_up_with_60_fps() {
        let (width, height) = (2560, 1440);
        let bgra = pattern(width, height);
        let source = Picture { bgra: &bgra, pitch: width * 4, width, height };
        let mut picture = Yuv420::nv12(width, height);
        picture.fill(&source);
        let started = std::time::Instant::now();
        for _ in 0..60 {
            picture.fill(&source);
        }
        let each = started.elapsed() / 60;
        println!("{width}x{height} BGRA to NV12: {each:?} a picture");
        assert!(each < std::time::Duration::from_millis(8), "{each:?} leaves too little of a 60 fps frame");
    }
}
