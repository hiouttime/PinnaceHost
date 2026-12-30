//! Pictures to video: BGRA to 4:2:0 YUV at the size the stream goes out at, then the GPU's own encoder through Media
//! Foundation (`hardware`), H.264 or HEVC, or OpenH264 in software, H.264 only, where the GPU has none. The GPU that
//! draws the screen converts its pictures too (`gpu`) when it can encode them as they are; otherwise they come through
//! memory, converted here. HEVC in 4:4:4, with every pixel's colour, only Intel's and NVIDIA's own encoders write
//! (`onevpl`, `nvenc`). Either way the output is the length-prefixed units a video packet carries, a keyframe's
//! parameter sets first (section 7).

use openh264::OpenH264API;
use openh264::encoder::{
    BitRate, Encoder, EncoderConfig, FrameRate, FrameType, RateControlMode, UsageType, VuiConfig,
};
use openh264::formats::YUVSource;
use pinnace_protocol::codec::VideoCodec;
use pinnace_protocol::rate::PictureShape;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;

use crate::capture::{Captured, Picture, Stage};
use crate::gpu::Converter;
use crate::units::{Encoded, Packer};
use crate::{hardware, nvenc, onevpl};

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

/// The size `stage` goes out at: `percent` of its own while it has at most `max_pixels`, else of the size scaled down to
/// fit them, in even numbers.
fn encoded_size(stage: Stage, max_pixels: u64, percent: u8) -> (usize, usize) {
    let pixels = u64::from(stage.width) * u64::from(stage.height);
    let fit = if pixels > max_pixels { (max_pixels as f64 / pixels as f64).sqrt() } else { 1.0 };
    let even = |side: u32| (((f64::from(side) * fit * f64::from(percent) / 100.0) as usize) & !1).max(2);
    (even(stage.width), even(stage.height))
}

pub struct H264 {
    encoder: Encoder,
    packer: Packer,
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
        let encoder = Encoder::with_api_config(OpenH264API::from_source(), config)?;
        Ok(H264 { encoder, packer: Packer::new(VideoCodec::H264) })
    }

    /// Encodes `picture`, as a keyframe when `keyframe`. `None` when the encoder skipped it.
    pub fn encode(&mut self, picture: &Yuv420, keyframe: bool) -> anyhow::Result<Option<Encoded>> {
        anyhow::ensure!(!picture.interleaved(), "OpenH264 takes I420");
        if keyframe {
            self.encoder.force_intra_frame();
        }
        let stream = self.encoder.encode(picture)?;
        let keyframe = matches!(stream.frame_type(), FrameType::IDR | FrameType::I);
        Ok(self.packer.pack(&stream.to_vec(), keyframe))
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

/// A GPU's encoder that takes its pictures as textures: a `Converter`'s, whose device it was opened on.
pub trait TextureEncoder {
    fn name(&self) -> &str;

    /// Encodes `picture`, as a keyframe when `keyframe`. `None` when the encoder skipped it.
    fn encode_texture(&mut self, picture: &ID3D11Texture2D, keyframe: bool) -> anyhow::Result<Option<Encoded>>;

    /// Changes the bitrate on the go, with no keyframe.
    fn set_bitrate(&mut self, bitrate: u32) -> anyhow::Result<()>;
}

/// Each with the newest picture, as it takes it.
enum Engine {
    /// The pictures never leave the GPU. The encoder reads the converter's textures, so it goes first.
    Gpu(Box<dyn TextureEncoder>, Converter),
    /// The GPU's encoder, fed from memory.
    Hardware(hardware::Encoder, Yuv420),
    Software(H264, Yuv420),
}

/// One stream's encoder, the GPU's or OpenH264.
pub struct VideoEncoder {
    engine: Engine,
    codec: VideoCodec,
    width: usize,
    height: usize,
    /// Of the size the monitor would go out at whole.
    percent: u8,
    fps: u32,
    bitrate: u32,
}

/// What a stream asks of its encoder: the codec the session named, the monitor, the most frames a second it will get,
/// the bitrate to start at, and the pictures' size and chroma, which is 4:4:4 only in HEVC and where the GPU can.
pub struct Wanted {
    pub codec: VideoCodec,
    pub stage: Stage,
    pub max_fps: u32,
    pub bitrate: u32,
    pub shape: PictureShape,
}

/// The most OpenH264 sends at.
const SOFTWARE_BITRATE: u32 = 8_000_000;
/// The most pixels OpenH264 takes on: about 1920 × 1250. Larger monitors are scaled down to it.
const SOFTWARE_MAX_PIXELS: u64 = 2_400_000;
/// OpenH264 keeps up with 30 pictures a second at that size on most PCs.
const SOFTWARE_MAX_FPS: u32 = 30;
/// A 4K monitor goes out whole when its pictures stay on the GPU.
const GPU_MAX_PIXELS: u64 = 3840 * 2160;
/// Through memory only a 2560 × 1600 one does, as the pictures are converted to YUV on the CPU.
const HARDWARE_MAX_PIXELS: u64 = 2560 * 1600;

impl VideoEncoder {
    /// The GPU's encoder for `wanted.codec`, or for H.264 OpenH264 when the GPU's won't start. In 4:2:0 where 4:4:4 is
    /// wanted and the GPU can't.
    pub fn open(wanted: &Wanted) -> anyhow::Result<Self> {
        let Wanted { codec, stage, max_fps: fps, bitrate, shape: PictureShape { percent, .. } } = *wanted;
        if !software_only() {
            let (width, height) = encoded_size(stage, GPU_MAX_PIXELS, percent);
            let on_gpu = |full_chroma: bool| -> anyhow::Result<Self> {
                let converter = Converter::new(stage, (width, height), fps, full_chroma)?;
                let encoder: Box<dyn TextureEncoder> = match converter.vendor {
                    _ if !full_chroma => {
                        Box::new(hardware::Encoder::open(codec, width, height, bitrate, fps, Some(&converter))?)
                    }
                    onevpl::VENDOR => Box::new(onevpl::Encoder::open(&converter, bitrate)?),
                    nvenc::VENDOR => Box::new(nvenc::Encoder::open(&converter, bitrate)?),
                    vendor => anyhow::bail!("no encoder for it on GPUs of {vendor:#06x}"),
                };
                let engine = Engine::Gpu(encoder, converter);
                let mut opened = VideoEncoder { engine, codec, width, height, percent, fps, bitrate };
                // A blank picture all the way through: a driver that can't do it must fail here, where another way can
                // still take over. One asked for 4:4:4 may go on with 4:2:0 and say nothing, so its own words count.
                opened.load_screenshot(vec![0; width * height * 4])?;
                let blank = opened.encode(true)?;
                anyhow::ensure!(
                    !full_chroma || blank.is_some_and(|blank| blank.chroma_format() == Some(3)),
                    "the encoder wrote something else"
                );
                Ok(opened)
            };
            if wanted.shape.full_chroma && codec == VideoCodec::Hevc {
                match on_gpu(true) {
                    Ok(opened) => return Ok(opened),
                    Err(error) => log::info!("The pictures go out in 4:2:0, as 4:4:4 doesn't work here: {error}"),
                }
            }
            match on_gpu(false) {
                Ok(opened) => return Ok(opened),
                Err(error) => log::info!("The pictures go through memory, as they can't stay on the GPU: {error}"),
            }
            let (width, height) = encoded_size(stage, HARDWARE_MAX_PIXELS, percent);
            match hardware::Encoder::open(codec, width, height, bitrate, fps, None) {
                Ok(encoder) => {
                    let engine = Engine::Hardware(encoder, Yuv420::nv12(width, height));
                    return Ok(VideoEncoder { engine, codec, width, height, percent, fps, bitrate });
                }
                Err(error) if codec == VideoCodec::H264 => {
                    log::warn!("The GPU's H.264 encoder won't start, so OpenH264 encodes: {error}");
                }
                Err(error) => return Err(error),
            }
        }
        anyhow::ensure!(codec == VideoCodec::H264, "OpenH264 encodes only H.264");
        let (width, height) = encoded_size(stage, SOFTWARE_MAX_PIXELS, percent);
        let (fps, bitrate) = (fps.min(SOFTWARE_MAX_FPS), bitrate.min(SOFTWARE_BITRATE));
        let engine = Engine::Software(H264::new(bitrate, fps as f32)?, Yuv420::i420(width, height));
        Ok(VideoEncoder { engine, codec, width, height, percent, fps, bitrate })
    }

    /// The size pictures go out at.
    pub fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    /// How much that is of the size the monitor would go out at whole.
    pub fn percent(&self) -> u8 {
        self.percent
    }

    /// The most frames a second it keeps up with.
    pub fn fps(&self) -> u32 {
        self.fps
    }

    pub fn bitrate(&self) -> u32 {
        self.bitrate
    }

    /// Whether the pictures go out in 4:4:4.
    pub fn full_chroma(&self) -> bool {
        self.converter().is_some_and(|converter| converter.full_chroma)
    }

    /// For the log: which encoder, the codec and the chroma.
    pub fn describe(&self) -> String {
        let chroma = if self.full_chroma() { "4:4:4" } else { "4:2:0" };
        let by = match &self.engine {
            Engine::Gpu(encoder, _) => format!("on the GPU, start to end ({})", encoder.name()),
            Engine::Hardware(encoder, _) => format!("on the GPU ({})", encoder.name()),
            Engine::Software(..) => "in software (OpenH264)".into(),
        };
        format!("{:?} {chroma} {by}", self.codec)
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

    /// Sends at `bitrate` from now on. The GPU's encoder changes it on the go; OpenH264 starts over, with a keyframe.
    pub fn set_bitrate(&mut self, bitrate: u32) -> anyhow::Result<()> {
        let bitrate = if self.is_hardware() { bitrate } else { bitrate.min(SOFTWARE_BITRATE) };
        match &mut self.engine {
            Engine::Gpu(encoder, _) => encoder.set_bitrate(bitrate)?,
            Engine::Hardware(encoder, _) => encoder.set_bitrate(bitrate)?,
            Engine::Software(encoder, _) => *encoder = H264::new(bitrate, self.fps as f32)?,
        }
        self.bitrate = bitrate;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use pinnace_protocol::video::units;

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
        let size = |width, height, percent| {
            encoded_size(Stage { left: 0, top: 0, width, height, scale: 1.0 }, 2_400_000, percent)
        };
        assert_eq!(size(1920, 1080, 100), (1920, 1080));
        assert_eq!(size(1920, 1080, 75), (1440, 810));
        assert_eq!(size(1366, 768, 50), (682, 384));
        let (width, height) = size(3840, 2160, 100);
        assert!(width * height <= 2_400_000 && width % 2 == 0 && height % 2 == 0);
        assert!((width as f64 / height as f64 - 16.0 / 9.0).abs() < 0.01, "{width}x{height} keeps the shape");
        assert_eq!(size(3840, 2160, 50), (width / 2 & !1, height / 2 & !1));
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
        let stage = crate::capture::primary_stage().unwrap();
        for (codec, full_chroma, percent, bitrate) in [
            (VideoCodec::Hevc, true, 100, 16_000_000),
            (VideoCodec::Hevc, true, 100, 150_000_000),
            (VideoCodec::Hevc, false, 100, 10_000_000),
            (VideoCodec::Hevc, false, 75, 1_400_000),
            (VideoCodec::Hevc, false, 50, 400_000),
            (VideoCodec::H264, false, 100, 10_000_000),
            (VideoCodec::H264, false, 50, 400_000),
        ] {
            let shape = PictureShape { fps: 60, percent, full_chroma };
            let mut encoder = VideoEncoder::open(&Wanted { codec, stage, max_fps: 60, bitrate, shape }).unwrap();
            println!("{:?} at {bitrate} bps, {}", encoder.size(), encoder.describe());
            assert!(encoder.converter().is_some(), "the pictures stay on the GPU");
            let (width, height) = encoder.size();
            encoder.load_screenshot(pattern(width, height)).unwrap();
            for keyframe in [true, false, false] {
                let encoded = encoder.encode(keyframe).unwrap().expect("each picture comes out");
                assert!(units(&encoded.units).is_some());
                assert_eq!(encoded.keyframe, keyframe);
                if keyframe && codec == VideoCodec::Hevc {
                    let expected = if encoder.full_chroma() { 3 } else { 1 };
                    assert_eq!(encoded.chroma_format(), Some(expected));
                }
            }
            // Up to the most a phone allows and back down, in the same stream.
            for bitrate in [30_000_000, 150_000_000, 5_000_000] {
                encoder.set_bitrate(bitrate).unwrap();
                let encoded = encoder.encode(false).unwrap().expect("each picture comes out");
                assert!(!encoded.keyframe, "{bitrate} bps takes no keyframe");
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
