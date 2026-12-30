//! Intel's encoder through oneVPL, whose runtime comes with the graphics driver: HEVC in 4:4:4 from AYUV textures,
//! which Media Foundation takes for 4:2:0. Each picture is encoded where it lies on the GPU, and waited for.

use std::ffi::c_void;
use std::path::Path;
use std::ptr::null_mut;
use std::time::Instant;

use pinnace_protocol::codec::VideoCodec;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::System::LibraryLoader::{LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};
use windows::core::{HSTRING, Interface};

use crate::encode::TextureEncoder;
use crate::gpu::{Converter, whole_blocks};
use crate::hardware::STALL;
use crate::system::registry_text;
use crate::units::{Encoded, Packer};

mod sys;

/// The PCI number of Intel's GPUs.
pub const VENDOR: u32 = 0x8086;

/// oneVPL counts bitrates and buffers in units of this many thousands, as 65535 thousand alone would be too few.
const UNIT: u32 = 4;

pub struct Encoder {
    library: sys::Library,
    session: sys::Session,
    size: (u32, u32),
    fps: u32,
    /// What the runtime works on. It keeps the address until the picture is done, so this stays put.
    job: Box<Job>,
    /// Where the runtime writes an encoded picture.
    output: Vec<u8>,
    packer: Packer,
}

struct Job {
    surface: sys::FrameSurface,
    control: sys::EncodeCtrl,
    bitstream: sys::Bitstream,
}

impl Encoder {
    /// For the pictures `converter` makes, on its GPU.
    pub fn open(converter: &Converter, bitrate: u32) -> anyhow::Result<Self> {
        let library = library()?;
        // SAFETY: plain calls into the runtime with parameters that live for them. The allocator is static, and the
        // converter with its device goes only after the encoder.
        unsafe {
            let mut session = null_mut();
            let d3d11 = sys::InitializationParam { acceleration_mode: sys::ACCEL_MODE_VIA_D3D11, ..std::mem::zeroed() };
            check("MFXInitialize", (library.initialize)(d3d11, &mut session))?;
            let mut encoder = Encoder {
                library,
                session,
                size: converter.size,
                fps: converter.fps,
                job: Box::new(std::mem::zeroed()),
                output: Vec::new(),
                packer: Packer::new(VideoCodec::Hevc),
            };
            let calls = &encoder.library;
            let device = converter.device.as_raw();
            check("MFXVideoCORE_SetHandle", (calls.set_handle)(session, sys::HANDLE_D3D11_DEVICE, device))?;
            check("MFXVideoCORE_SetFrameAllocator", (calls.set_frame_allocator)(session, &TEXTURES))?;
            encoder.configure(bitrate, false)?;
            Ok(encoder)
        }
    }

    /// Starts the encoder at `bitrate`, or changes a `running` one to it with no keyframe.
    fn configure(&mut self, bitrate: u32, running: bool) -> anyhow::Result<()> {
        let units = (bitrate / 1000 / UNIT) as u16;
        // SAFETY: zeros are what the runtime reads as "not set" everywhere, and valid in each of these structures.
        // Everything the parameters point to lives until this returns, and the runtime keeps none of it.
        unsafe {
            // BT.709, limited range.
            let mut signal = sys::VideoSignalInfo {
                header: sys::ExtBuffer::of::<sys::VideoSignalInfo>(b"VSIN"),
                video_format: 5,
                video_full_range: 0,
                colour_description_present: 1,
                colour_primaries: 1,
                transfer_characteristics: 1,
                matrix_coefficients: 1,
            };
            // Nothing in the stream but the pictures and what decoding them takes.
            let mut plain = sys::CodingOption {
                header: sys::ExtBuffer::of::<sys::CodingOption>(b"CDOP"),
                nal_hrd_conformance: sys::CODINGOPTION_OFF,
                vui_vcl_hrd_parameters: sys::CODINGOPTION_OFF,
                au_delimiter: sys::CODINGOPTION_OFF,
                pic_timing_sei: sys::CODINGOPTION_OFF,
                vui_nal_hrd_parameters: sys::CODINGOPTION_OFF,
                ..std::mem::zeroed()
            };
            let mut go_on = sys::EncoderResetOption {
                header: sys::ExtBuffer::of::<sys::EncoderResetOption>(b"ENRO"),
                start_new_sequence: sys::CODINGOPTION_OFF,
                ..std::mem::zeroed()
            };
            // The last one is only for a running encoder.
            let mut extensions = [&mut signal.header, &mut plain.header, &mut go_on.header]
                .map(|header| header as *mut sys::ExtBuffer);
            let (width, height) = whole_blocks(self.size);
            let mut parameters = sys::VideoParam {
                async_depth: 1,
                mfx: sys::InfoMfx {
                    low_power: sys::CODINGOPTION_ON,
                    brc_param_multiplier: UNIT as u16,
                    frame_info: sys::FrameInfo {
                        bit_depth_luma: 8,
                        bit_depth_chroma: 8,
                        four_cc: sys::FOURCC_AYUV,
                        width: width as u16,
                        height: height as u16,
                        crop_w: self.size.0 as u16,
                        crop_h: self.size.1 as u16,
                        frame_rate_n: self.fps,
                        frame_rate_d: 1,
                        aspect_ratio_w: 1,
                        aspect_ratio_h: 1,
                        pic_struct: sys::PICSTRUCT_PROGRESSIVE,
                        chroma_format: sys::CHROMAFORMAT_YUV444,
                        ..std::mem::zeroed()
                    },
                    codec_id: sys::CODEC_HEVC,
                    codec_profile: sys::PROFILE_HEVC_REXT,
                    // Room for 4K at 60 fps and 160 Mbps. Left to choose, the runtime takes the lowest level that the
                    // first bitrate fits in, and refuses every later one that doesn't.
                    codec_level: sys::LEVEL_HEVC_51_HIGH,
                    target_usage: sys::TARGETUSAGE_BEST_SPEED,
                    gop_pic_size: (self.fps * 60) as u16,
                    gop_ref_dist: 1,
                    idr_interval: 1,
                    // Neither QVBR, which stays at its bitrate through a reset, nor LowDelayBRC, which holds a
                    // keyframe or a new window to one picture's share and leaves it blurred on a still screen.
                    rate_control_method: sys::RATECONTROL_VBR,
                    target_kbps: units,
                    max_kbps: units,
                    num_ref_frame: 1,
                    ..std::mem::zeroed()
                },
                io_pattern: sys::IOPATTERN_IN_VIDEO_MEMORY,
                ext_param: extensions.as_mut_ptr(),
                num_ext_param: if running { 3 } else { 2 },
                ..std::mem::zeroed()
            };
            self.job.surface.info = parameters.mfx.frame_info;
            if running {
                check("MFXVideoENCODE_Reset", (self.library.encode_reset)(self.session, &mut parameters))?;
            } else {
                check("MFXVideoENCODE_Init", (self.library.encode_init)(self.session, &mut parameters))?;
            }
            let mut chosen: sys::VideoParam = std::mem::zeroed();
            check(
                "MFXVideoENCODE_GetVideoParam",
                (self.library.encode_get_video_param)(self.session, &mut chosen),
            )?;
            let multiplier = usize::from(chosen.mfx.brc_param_multiplier.max(1));
            self.output.resize(usize::from(chosen.mfx.buffer_size_in_kb) * multiplier * 1000, 0);
        }
        Ok(())
    }
}

impl TextureEncoder for Encoder {
    fn name(&self) -> &str {
        "Intel oneVPL"
    }

    fn encode_texture(&mut self, picture: &ID3D11Texture2D, keyframe: bool) -> anyhow::Result<Option<Encoded>> {
        let job = &mut *self.job;
        anyhow::ensure!(job.surface.data.locked == 0, "the encoder still reads the last picture");
        job.surface.data.mem_id = picture.as_raw();
        job.control.frame_type = sys::FRAMETYPE_I | sys::FRAMETYPE_REF | sys::FRAMETYPE_IDR;
        job.bitstream.data = self.output.as_mut_ptr();
        job.bitstream.data_offset = 0;
        job.bitstream.data_length = 0;
        job.bitstream.max_length = self.output.len() as u32;
        let control = if keyframe { &raw mut job.control } else { null_mut() };
        let mut done = null_mut();
        let deadline = Instant::now() + STALL;
        loop {
            // SAFETY: the job and the output stay where they are until the encoder is closed, and the picture lives
            // until it is encoded, which this waits for.
            let status = unsafe {
                let encode = self.library.encode_frame_async;
                encode(self.session, control, &mut job.surface, &mut job.bitstream, &mut done)
            };
            match status {
                sys::WRN_DEVICE_BUSY if Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_micros(500));
                }
                sys::WRN_DEVICE_BUSY => anyhow::bail!("the encoder stalled"),
                sys::ERR_MORE_DATA => return Ok(None),
                status => break check("MFXVideoENCODE_EncodeFrameAsync", status)?,
            }
        }
        // SAFETY: as above.
        let status = unsafe { (self.library.sync_operation)(self.session, done, STALL.as_millis() as u32) };
        anyhow::ensure!(status != sys::WRN_IN_EXECUTION, "the encoder stalled");
        check("MFXVideoCORE_SyncOperation", status)?;
        let start = job.bitstream.data_offset as usize;
        let written = &self.output[start..start + job.bitstream.data_length as usize];
        Ok(self.packer.pack(written, keyframe))
    }

    fn set_bitrate(&mut self, bitrate: u32) -> anyhow::Result<()> {
        self.configure(bitrate, true)
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: the session is open, and nothing uses it after this. Closing waits for a picture still being encoded.
        unsafe {
            (self.library.encode_close)(self.session);
            (self.library.close)(self.session);
        }
    }
}

fn check(call: &str, status: sys::Status) -> anyhow::Result<()> {
    anyhow::ensure!(status >= 0, "{call} failed: {status}");
    Ok(())
}

/// The runtime beside Intel's display driver, whose folder the driver notes under its adapter.
fn library() -> anyhow::Result<sys::Library> {
    let adapters = r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";
    let folder = (0..100)
        .filter_map(|index| registry_text(&format!(r"{adapters}\{index:04}"), "DriverStorePathForVPL"))
        .find(|folder| !folder.is_empty())
        .ok_or_else(|| anyhow::anyhow!("the graphics driver has no oneVPL"))?;
    let file = HSTRING::from(Path::new(&folder).join("libmfx64-gen.dll").as_path());
    // SAFETY: the driver's own library, from the protected folder it was installed to; it is never unloaded.
    unsafe {
        let module = LoadLibraryExW(&file, None, LOAD_WITH_ALTERED_SEARCH_PATH)?;
        sys::Library::of(module).ok_or_else(|| anyhow::anyhow!("the graphics driver's oneVPL is too old"))
    }
}

/// Tells the runtime which texture a picture's `mem_id` is: that number is the texture itself. It allocates nothing, as
/// the converter owns the textures.
static TEXTURES: sys::FrameAllocator = {
    unsafe extern "C" fn alloc(_: *mut c_void, _: *mut c_void, _: *mut c_void) -> sys::Status {
        sys::ERR_UNSUPPORTED
    }
    unsafe extern "C" fn lock(_: *mut c_void, _: *mut c_void, _: *mut sys::FrameData) -> sys::Status {
        sys::ERR_UNSUPPORTED
    }
    unsafe extern "C" fn get_handle(_: *mut c_void, id: *mut c_void, handle: *mut sys::HandlePair) -> sys::Status {
        // SAFETY: the runtime passes room for one.
        unsafe { handle.write(sys::HandlePair { first: id, second: null_mut() }) };
        0
    }
    unsafe extern "C" fn free(_: *mut c_void, _: *mut c_void) -> sys::Status {
        0
    }
    sys::FrameAllocator { reserved: [0; 4], this: null_mut(), alloc, lock, unlock: lock, get_handle, free }
};
