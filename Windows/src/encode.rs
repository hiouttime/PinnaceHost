//! Pictures to video: BGRA to 4:2:0 YUV at the size the stream goes out at, then the GPU's own encoder through Media
//! Foundation (`hardware`), H.264 or HEVC, or OpenH264 in software (`software`), H.264 only, where the GPU has none.
//! The GPU that draws the screen scales and converts its pictures (`gpu`), which then go straight to its encoder when
//! it has one that takes them, and through memory to any other; where it can't, the CPU converts them here. HEVC in
//! 4:4:4, with every pixel's colour, only Intel's and NVIDIA's own encoders write (`onevpl`, `nvenc`). Either way the
//! output is the length-prefixed units a video packet carries, a keyframe's parameter sets first (section 7).

use openh264::formats::YUVSource;
use pinnace_protocol::codec::VideoCodec;
use pinnace_protocol::rate::PictureShape;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;

use crate::capture::{Captured, Picture, Stage};
use crate::gpu::{Converter, Output};
use crate::units::Encoded;
use crate::{hardware, nvenc, onevpl, software};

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

    /// Fills this picture from one of its size in NV12: `rows` `pitch` bytes apart, the luma's and then the chroma's.
    pub fn copy_nv12(&mut self, rows: &[u8], pitch: usize) {
        let (width, height) = (self.width, self.height);
        let (luma, chroma) = self.data.split_at_mut(width * height);
        let copy = |to: &mut [u8], from: &[u8]| {
            to.chunks_exact_mut(width).zip(from.chunks(pitch)).for_each(|(to, from)| to.copy_from_slice(&from[..width]));
        };
        copy(luma, rows);
        let pairs = &rows[pitch * height..];
        if self.interleaved {
            return copy(chroma, pairs);
        }
        let (u, v) = chroma.split_at_mut(width * height / 4);
        let planes = u.chunks_exact_mut(width / 2).zip(v.chunks_exact_mut(width / 2));
        for ((u, v), pairs) in planes.zip(pairs.chunks(pitch)) {
            for ((u, v), pair) in u.iter_mut().zip(v).zip(pairs.chunks_exact(2)) {
                (*u, *v) = (pair[0], pair[1]);
            }
        }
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

/// What a session's video goes out in, and what encodes it.
pub struct Chosen {
    pub codec: VideoCodec,
    /// Whether the GPU has no encoder for it, so that OpenH264 encodes.
    pub software: bool,
    /// The encoder's name.
    pub encoder: String,
}

impl Chosen {
    /// The most pixels a display made for the session is to have: all that OpenH264 takes, as more would be drawn and
    /// copied only to be scaled away. The GPU scales more down in no time.
    pub fn most_pixels(&self) -> u64 {
        if self.software { software::MAX_PIXELS } else { u64::MAX }
    }
}

/// The codec a session's video goes out in: the first the phone offers that this PC encodes. HEVC only through the GPU;
/// H.264 through the GPU or else OpenH264, which `PINNACE_ENCODER=software` keeps to, as on a PC whose GPU has no
/// encoder. Opens each GPU encoder it tries, briefly, so it takes a moment; call it off the session's own task.
pub fn choose_codec(offered: &[VideoCodec]) -> Option<Chosen> {
    let _com = hardware::Com::new();
    let software_only = std::env::var("PINNACE_ENCODER").is_ok_and(|value| value.eq_ignore_ascii_case("software"));
    offered.iter().find_map(|&codec| {
        if !software_only {
            match hardware::probe(codec) {
                Ok(encoder) => return Some(Chosen { codec, software: false, encoder }),
                Err(error) => log::info!("The GPU doesn't encode {codec:?} here: {error}"),
            }
        }
        (codec == VideoCodec::H264).then(|| Chosen { codec, software: true, encoder: "OpenH264".into() })
    })
}

/// A GPU's encoder that takes its pictures as textures: a `Converter`'s, whose device it was opened on.
pub trait TextureEncoder {
    fn name(&self) -> &str;

    /// Encodes `picture`, as a keyframe when `keyframe`. `None` when the encoder skipped it.
    fn encode_texture(&mut self, picture: &ID3D11Texture2D, keyframe: bool) -> anyhow::Result<Option<Encoded>>;

    /// Changes the bitrate on the go, with no keyframe.
    fn set_bitrate(&mut self, bitrate: u32) -> anyhow::Result<()>;
}

/// What encodes. Each but the first with the newest picture in memory, as it takes it.
enum Engine {
    /// The GPU's encoder, which takes the converter's textures: the pictures never leave the GPU.
    Texture(Box<dyn TextureEncoder>),
    /// The GPU's encoder, fed from memory.
    Hardware(hardware::Encoder, Yuv420),
    Software(software::Encoder, Yuv420),
}

impl Engine {
    /// The picture in memory that it encodes next, if it takes them from there.
    fn picture(&mut self) -> Option<&mut Yuv420> {
        match self {
            Engine::Texture(_) => None,
            Engine::Hardware(_, picture) | Engine::Software(_, picture) => Some(picture),
        }
    }
}

/// One stream's encoder, the GPU's or OpenH264.
pub struct VideoEncoder {
    /// It may read the converter's textures, so it goes first.
    engine: Engine,
    /// Scales and converts the pictures on the GPU that draws the screen. Without one, the CPU does.
    converter: Option<Converter>,
    codec: VideoCodec,
    size: (usize, usize),
    /// Of the size the monitor would go out at whole.
    percent: u8,
    fps: u32,
    bitrate: u32,
}

/// What a stream asks of its encoder: the codec the session named, whether OpenH264 is to encode it, the monitor, the
/// most frames a second it will get, the bitrate to start at, and the pictures' size and chroma, which is 4:4:4 only in
/// HEVC and where the GPU can.
pub struct Wanted {
    pub codec: VideoCodec,
    pub software: bool,
    pub stage: Stage,
    pub max_fps: u32,
    pub bitrate: u32,
    pub shape: PictureShape,
}

/// A 4K monitor goes out whole when its pictures stay on the GPU.
const GPU_MAX_PIXELS: u64 = 3840 * 2160;
/// Through memory only a 2560 × 1600 one does, as every picture is copied there and back.
const HARDWARE_MAX_PIXELS: u64 = 2560 * 1600;

impl VideoEncoder {
    /// The GPU's encoder for `wanted.codec`, or for H.264 OpenH264 when the GPU's won't start. In 4:2:0 where 4:4:4 is
    /// wanted and the GPU can't.
    pub fn open(wanted: &Wanted) -> anyhow::Result<Self> {
        let Wanted { codec, max_fps: fps, bitrate, .. } = *wanted;
        if !wanted.software {
            if wanted.shape.full_chroma && codec == VideoCodec::Hevc {
                match Self::on_gpu(wanted, true) {
                    Ok(opened) => return Ok(opened),
                    Err(error) => log::info!("The pictures go out in 4:2:0, as 4:4:4 doesn't work here: {error}"),
                }
            }
            match Self::on_gpu(wanted, false) {
                Ok(opened) => return Ok(opened),
                Err(error) => log::info!("The pictures go through memory, as they can't stay on the GPU: {error}"),
            }
            let (width, height) = encoded_size(wanted.stage, HARDWARE_MAX_PIXELS, wanted.shape.percent);
            match hardware::Encoder::open(codec, width, height, bitrate, fps, None) {
                Ok(encoder) => {
                    let engine = Engine::Hardware(encoder, Yuv420::nv12(width, height));
                    return Ok(Self::through_memory(wanted, engine, (width, height), fps, bitrate));
                }
                Err(error) if codec == VideoCodec::H264 => {
                    log::warn!("The GPU's H.264 encoder won't start, so OpenH264 encodes: {error}");
                }
                Err(error) => return Err(error),
            }
        }
        anyhow::ensure!(codec == VideoCodec::H264, "OpenH264 encodes only H.264");
        let (width, height) = encoded_size(wanted.stage, software::MAX_PIXELS, wanted.shape.percent);
        let (fps, bitrate) = (fps.min(software::MAX_FPS), bitrate.min(software::MAX_BITRATE));
        let encoder = software::Encoder::open(width, height, bitrate, fps, software::slices())?;
        let engine = Engine::Software(encoder, Yuv420::i420(width, height));
        Ok(Self::through_memory(wanted, engine, (width, height), fps, bitrate))
    }

    /// The encoder of the GPU that draws the screen, which takes its pictures as they are converted there.
    fn on_gpu(wanted: &Wanted, full_chroma: bool) -> anyhow::Result<Self> {
        let Wanted { codec, stage, max_fps: fps, bitrate, shape: PictureShape { percent, .. }, .. } = *wanted;
        let size @ (width, height) = encoded_size(stage, GPU_MAX_PIXELS, percent);
        let converter = Converter::new(stage, size, fps, if full_chroma { Output::Ayuv } else { Output::Nv12 })?;
        let encoder: Box<dyn TextureEncoder> = match converter.vendor {
            _ if !full_chroma => Box::new(hardware::Encoder::open(codec, width, height, bitrate, fps, Some(&converter))?),
            onevpl::VENDOR => Box::new(onevpl::Encoder::open(&converter, bitrate)?),
            nvenc::VENDOR => Box::new(nvenc::Encoder::open(&converter, bitrate)?),
            vendor => anyhow::bail!("no encoder for it on GPUs of {vendor:#06x}"),
        };
        let (engine, converter) = (Engine::Texture(encoder), Some(converter));
        let mut opened = VideoEncoder { engine, converter, codec, size, percent, fps, bitrate };
        // A blank picture all the way through: a driver that can't do it must fail here, where another way can still
        // take over. One asked for 4:4:4 may go on with 4:2:0 and say nothing, so its own words count.
        opened.load_screenshot(vec![0; width * height * 4])?;
        let blank = opened.encode(true)?;
        anyhow::ensure!(
            !full_chroma || blank.is_some_and(|blank| blank.chroma_format() == Some(3)),
            "the encoder wrote something else"
        );
        Ok(opened)
    }

    /// `engine`, which takes its pictures from memory, with the screen's GPU to scale and convert them first if it can:
    /// what is read back then is a small part of the screen's own picture.
    fn through_memory(wanted: &Wanted, engine: Engine, size: (usize, usize), fps: u32, bitrate: u32) -> Self {
        let (codec, percent) = (wanted.codec, wanted.shape.percent);
        let mut opened = VideoEncoder { engine, converter: None, codec, size, percent, fps, bitrate };
        let converts = Converter::new(wanted.stage, size, fps, Output::Memory).and_then(|converter| {
            opened.converter = Some(converter);
            // As above, a blank picture all the way to memory.
            opened.load_screenshot(vec![0; size.0 * size.1 * 4])
        });
        if let Err(error) = converts {
            log::info!("The CPU converts the pictures, as the screen's GPU can't: {error}");
            opened.converter = None;
        }
        opened
    }

    /// The size pictures go out at.
    pub fn size(&self) -> (usize, usize) {
        self.size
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

    /// The most it sends at, however much the link carries.
    pub fn max_bitrate(&self) -> u32 {
        if self.is_hardware() { u32::MAX } else { software::MAX_BITRATE }
    }

    /// Whether the pictures go out in 4:4:4.
    pub fn full_chroma(&self) -> bool {
        self.converter.as_ref().is_some_and(|converter| converter.output == Output::Ayuv)
    }

    /// For the log: which encoder, the codec and the chroma, and what converts the pictures.
    pub fn describe(&self) -> String {
        let chroma = if self.full_chroma() { "4:4:4" } else { "4:2:0" };
        let converts = if self.converter.is_some() { "GPU" } else { "CPU" };
        let by = match &self.engine {
            Engine::Texture(encoder) => format!("on the GPU, start to end ({})", encoder.name()),
            Engine::Hardware(encoder, _) => format!("on the GPU ({}), converted on the {converts}", encoder.name()),
            Engine::Software(..) => format!("in software (OpenH264), converted on the {converts}"),
        };
        format!("{:?} {chroma} {by}", self.codec)
    }

    /// The converter, whose device the screen must be captured on.
    pub fn converter(&self) -> Option<&Converter> {
        self.converter.as_ref()
    }

    /// Takes the screen's picture as the newest.
    pub fn load(&mut self, captured: Captured<'_>) -> anyhow::Result<()> {
        match (&mut self.converter, self.engine.picture()) {
            (Some(converter), picture) => {
                converter.load(&captured)?;
                picture.map_or(Ok(()), |picture| converter.read(picture))
            }
            (None, Some(picture)) => captured.read(|read| picture.fill(&read)),
            (None, None) => anyhow::bail!("nothing converts the pictures"),
        }
    }

    /// Takes a screenshot as the newest picture: BGRA at the size pictures go out at, its rows side by side.
    pub fn load_screenshot(&mut self, bgra: Vec<u8>) -> anyhow::Result<()> {
        let (width, height) = self.size;
        match (&mut self.converter, self.engine.picture()) {
            (Some(converter), picture) => {
                converter.load_screenshot(bgra, width, height)?;
                picture.map_or(Ok(()), |picture| converter.read(picture))
            }
            (None, Some(picture)) => {
                picture.fill(&Picture { bgra: &bgra, pitch: width * 4, width, height });
                Ok(())
            }
            (None, None) => anyhow::bail!("nothing converts the pictures"),
        }
    }

    /// Encodes the newest picture, as a keyframe when `keyframe`. `None` when the encoder skipped it.
    pub fn encode(&mut self, keyframe: bool) -> anyhow::Result<Option<Encoded>> {
        match &mut self.engine {
            Engine::Texture(encoder) => {
                let newest = self.converter.as_ref().and_then(Converter::newest);
                encoder.encode_texture(newest.ok_or_else(|| anyhow::anyhow!("no picture yet"))?, keyframe)
            }
            Engine::Hardware(encoder, picture) => encoder.encode(picture, keyframe),
            Engine::Software(encoder, picture) => encoder.encode(picture, keyframe),
        }
    }

    pub fn is_hardware(&self) -> bool {
        !matches!(self.engine, Engine::Software(..))
    }

    /// Sends at `bitrate` from now on, with no keyframe.
    pub fn set_bitrate(&mut self, bitrate: u32) -> anyhow::Result<()> {
        let bitrate = bitrate.min(self.max_bitrate());
        match &mut self.engine {
            Engine::Texture(encoder) => encoder.set_bitrate(bitrate)?,
            Engine::Hardware(encoder, _) => encoder.set_bitrate(bitrate)?,
            Engine::Software(encoder, _) => encoder.set_bitrate(bitrate)?,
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
            let mut encoder = VideoEncoder::open(&Wanted { codec, software: false, stage, max_fps: 60, bitrate, shape }).unwrap();
            println!("{:?} at {bitrate} bps, {}", encoder.size(), encoder.describe());
            assert!(matches!(encoder.engine, Engine::Texture(_)), "the pictures stay on the GPU");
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
        // So does one that comes back from the GPU, whose rows are further apart.
        let pitch = width + 64;
        let rows: Vec<u8> = interleaved.bytes().chunks(width).flat_map(|row| [row, &[7; 64]].concat()).collect();
        for mut copied in [Yuv420::i420(width, height), Yuv420::nv12(width, height)] {
            copied.copy_nv12(&rows, pitch);
            assert_eq!(copied.bytes(), if copied.interleaved() { interleaved.bytes() } else { planar.bytes() });
        }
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
