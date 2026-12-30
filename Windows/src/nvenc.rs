//! NVIDIA's encoder through NVENC, which comes with the graphics driver: HEVC in 4:4:4 from AYUV textures, which Media
//! Foundation takes for 4:2:0. Each picture is encoded where it lies on the GPU, and waited for.

use std::ffi::CStr;
use std::mem::{MaybeUninit, zeroed};
use std::ptr::null_mut;

use pinnace_protocol::codec::VideoCodec;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BOX, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_AYUV;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::core::{Interface, s, w};

use crate::encode::TextureEncoder;
use crate::gpu::Converter;
use crate::units::{Encoded, Packer};

mod sys;

/// The PCI number of NVIDIA's GPUs.
pub const VENDOR: u32 = 0x10DE;

pub struct Encoder {
    calls: sys::FunctionList,
    session: sys::Handle,
    context: ID3D11DeviceContext,
    /// Each picture is copied here, as the converter's textures are larger than it.
    input: ID3D11Texture2D,
    /// `input`, as the encoder knows it.
    registered: sys::Handle,
    /// Where the encoder writes a picture.
    output: sys::Handle,
    size: (u32, u32),
    fps: u32,
    config: sys::Config,
    /// How many pictures it was given, which are their times too.
    pictures: u32,
    packer: Packer,
}

impl Encoder {
    /// For the pictures `converter` makes, on its GPU.
    pub fn open(converter: &Converter, bitrate: u32) -> anyhow::Result<Self> {
        let calls = functions()?;
        let size = converter.size;
        let input = converter.texture(size, DXGI_FORMAT_AYUV, D3D11_BIND_RENDER_TARGET.0)?;
        // SAFETY: plain calls into the driver with parameters that live for them, zeros being what it reads as "not
        // set". The encoder holds the device through its context and texture.
        unsafe {
            let mut encoder = Encoder {
                calls,
                session: null_mut(),
                context: converter.context.clone(),
                input,
                registered: null_mut(),
                output: null_mut(),
                size,
                fps: converter.fps,
                config: zeroed(),
                pictures: 0,
                packer: Packer::new(VideoCodec::Hevc),
            };
            let mut opening = sys::OpenSessionParams {
                version: sys::OPEN_SESSION_VERSION,
                device_type: sys::DEVICE_TYPE_DIRECTX,
                device: converter.device.as_raw(),
                api_version: sys::API_VERSION,
                ..zeroed()
            };
            let status = (encoder.calls.open_encode_session_ex)(&mut opening, &mut encoder.session);
            encoder.check("NvEncOpenEncodeSessionEx", status)?;

            let mut asked = sys::CapsParam {
                version: sys::CAPS_VERSION,
                caps_to_query: sys::CAPS_SUPPORT_YUV444_ENCODE,
                ..zeroed()
            };
            let mut can = 0;
            let status = (encoder.calls.get_encode_caps)(encoder.session, sys::CODEC_HEVC, &mut asked, &mut can);
            encoder.check("NvEncGetEncodeCaps", status)?;
            anyhow::ensure!(can != 0, "this GPU encodes no HEVC in 4:4:4");

            let mut preset: sys::PresetConfig = zeroed();
            preset.version = sys::PRESET_CONFIG_VERSION;
            preset.config.version = sys::CONFIG_VERSION;
            let status = (encoder.calls.get_encode_preset_config_ex)(
                encoder.session,
                sys::CODEC_HEVC,
                sys::PRESET_P1,
                sys::TUNING_ULTRA_LOW_LATENCY,
                &mut preset,
            );
            encoder.check("NvEncGetEncodePresetConfigEx", status)?;
            encoder.config = preset.config;
            let config = &mut encoder.config;
            config.version = sys::CONFIG_VERSION;
            config.profile = sys::PROFILE_HEVC_FREXT;
            // A keyframe only when asked for one.
            config.gop_length = sys::INFINITE_GOP;
            config.frame_interval_p = 1;
            config.hevc.idr_period = sys::INFINITE_GOP;
            config.hevc.flags |= sys::HEVC_REPEAT_SPSPPS | sys::HEVC_CHROMA_FORMAT_IDC;
            // BT.709, limited range.
            config.hevc.vui.video_signal_type_present = 1;
            config.hevc.vui.video_format = 5;
            config.hevc.vui.video_full_range = 0;
            config.hevc.vui.colour_description_present = 1;
            config.hevc.vui.colour_primaries = 1;
            config.hevc.vui.transfer_characteristics = 1;
            config.hevc.vui.colour_matrix = 1;
            let mut parameters = encoder.parameters(bitrate);
            let status = (encoder.calls.initialize_encoder)(encoder.session, &mut parameters);
            encoder.check("NvEncInitializeEncoder", status)?;

            let mut buffer = sys::CreateBitstreamBuffer { version: sys::BITSTREAM_BUFFER_VERSION, ..zeroed() };
            let status = (encoder.calls.create_bitstream_buffer)(encoder.session, &mut buffer);
            encoder.check("NvEncCreateBitstreamBuffer", status)?;
            encoder.output = buffer.buffer;

            let mut resource = sys::RegisterResource {
                version: sys::REGISTER_RESOURCE_VERSION,
                resource_type: sys::RESOURCE_TYPE_DIRECTX,
                width: size.0,
                height: size.1,
                resource: encoder.input.as_raw(),
                buffer_format: sys::BUFFER_FORMAT_AYUV,
                ..zeroed()
            };
            let status = (encoder.calls.register_resource)(encoder.session, &mut resource);
            encoder.check("NvEncRegisterResource", status)?;
            encoder.registered = resource.registered;
            Ok(encoder)
        }
    }

    /// What the encoder starts with, or goes on with, at `bitrate`. They point into it, so they are for one call.
    fn parameters(&mut self, bitrate: u32) -> sys::InitializeParams {
        let rate = &mut self.config.rate;
        rate.mode = sys::RC_CBR;
        (rate.average_bitrate, rate.max_bitrate) = (bitrate, bitrate);
        // The driver's own buffer: one picture's share would leave a keyframe or a new window blurred on a still
        // screen.
        (rate.vbv_buffer_size, rate.vbv_initial_delay) = (0, 0);
        sys::InitializeParams {
            version: sys::INITIALIZE_VERSION,
            encode: sys::CODEC_HEVC,
            preset: sys::PRESET_P1,
            width: self.size.0,
            height: self.size.1,
            aspect_width: self.size.0,
            aspect_height: self.size.1,
            frame_rate_n: self.fps,
            frame_rate_d: 1,
            enable_ptd: 1,
            config: &mut self.config,
            tuning_info: sys::TUNING_ULTRA_LOW_LATENCY,
            // SAFETY: plain numbers and pointers, for which zero is "not set".
            ..unsafe { zeroed() }
        }
    }

    /// Waits for the picture just given to the encoder.
    fn read(&mut self, keyframe: bool) -> anyhow::Result<Option<Encoded>> {
        // SAFETY: plain calls into the driver; what it wrote is read only while the buffer is locked.
        unsafe {
            let mut lock =
                sys::LockBitstream { version: sys::LOCK_BITSTREAM_VERSION, output: self.output, ..zeroed() };
            self.check("NvEncLockBitstream", (self.calls.lock_bitstream)(self.session, &mut lock))?;
            let written = std::slice::from_raw_parts(lock.data, lock.size as usize);
            let encoded = self.packer.pack(written, keyframe);
            self.check("NvEncUnlockBitstream", (self.calls.unlock_bitstream)(self.session, self.output))?;
            Ok(encoded)
        }
    }

    fn check(&self, call: &str, status: sys::Status) -> anyhow::Result<()> {
        if status == sys::SUCCESS {
            return Ok(());
        }
        // SAFETY: the driver's own text, which lives until the next call into it. There is none without a session.
        let detail = unsafe {
            let last = self.calls.get_last_error_string;
            let text = if self.session.is_null() { c"".as_ptr() } else { last(self.session) };
            if text.is_null() { c"" } else { CStr::from_ptr(text) }
        };
        anyhow::bail!("{call} failed: {status} {}", detail.to_string_lossy())
    }
}

impl TextureEncoder for Encoder {
    fn name(&self) -> &str {
        "NVIDIA NVENC"
    }

    fn encode_texture(&mut self, picture: &ID3D11Texture2D, keyframe: bool) -> anyhow::Result<Option<Encoded>> {
        let whole = D3D11_BOX { left: 0, top: 0, front: 0, right: self.size.0, bottom: self.size.1, back: 1 };
        // SAFETY: plain calls with parameters that live for them, on textures of one device and format. The input stays
        // mapped until the picture is encoded, which `read` waits for.
        unsafe {
            self.context.CopySubresourceRegion(&self.input, 0, 0, 0, 0, picture, 0, Some(&whole));
            let mut map =
                sys::MapInputResource { version: sys::MAP_INPUT_VERSION, registered: self.registered, ..zeroed() };
            self.check("NvEncMapInputResource", (self.calls.map_input_resource)(self.session, &mut map))?;
            let mut parameters = sys::PicParams {
                version: sys::PIC_PARAMS_VERSION,
                width: self.size.0,
                height: self.size.1,
                flags: if keyframe { sys::PIC_FLAG_FORCEIDR | sys::PIC_FLAG_OUTPUT_SPSPPS } else { 0 },
                frame_index: self.pictures,
                time_stamp: self.pictures.into(),
                input: map.mapped,
                output: self.output,
                buffer_format: map.buffer_format,
                picture_struct: sys::PIC_STRUCT_FRAME,
                ..zeroed()
            };
            self.pictures = self.pictures.wrapping_add(1);
            let encoded = match (self.calls.encode_picture)(self.session, &mut parameters) {
                sys::ERR_NEED_MORE_INPUT => Ok(None),
                status => self.check("NvEncEncodePicture", status).and_then(|()| self.read(keyframe)),
            };
            self.check("NvEncUnmapInputResource", (self.calls.unmap_input_resource)(self.session, map.mapped))?;
            encoded
        }
    }

    fn set_bitrate(&mut self, bitrate: u32) -> anyhow::Result<()> {
        let mut parameters = sys::ReconfigureParams {
            version: sys::RECONFIGURE_VERSION,
            initialize: self.parameters(bitrate),
            flags: 0,
            reserved: 0,
        };
        // SAFETY: a plain call into the driver, the parameters living for it.
        let status = unsafe { (self.calls.reconfigure_encoder)(self.session, &mut parameters) };
        self.check("NvEncReconfigureEncoder", status)
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        if self.session.is_null() {
            return;
        }
        // SAFETY: the session is open, and nothing uses it or what belongs to it after this.
        unsafe {
            if !self.registered.is_null() {
                (self.calls.unregister_resource)(self.session, self.registered);
            }
            if !self.output.is_null() {
                (self.calls.destroy_bitstream_buffer)(self.session, self.output);
            }
            (self.calls.destroy_encoder)(self.session);
        }
    }
}

/// The driver's functions.
fn functions() -> anyhow::Result<sys::FunctionList> {
    // SAFETY: the driver's own library, from the system folder; it is never unloaded. Its two functions are declared as
    // its header declares them, and a driver that knows this version fills in every function of the list.
    unsafe {
        let module = LoadLibraryExW(w!("nvEncodeAPI64.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)?;
        let find = |name| GetProcAddress(module, name).ok_or_else(|| anyhow::anyhow!("the driver has no NVENC"));
        let newest: sys::GetMaxSupportedVersion = std::mem::transmute(find(s!("NvEncodeAPIGetMaxSupportedVersion"))?);
        let create: sys::CreateInstance = std::mem::transmute(find(s!("NvEncodeAPICreateInstance"))?);
        let mut version = 0;
        let status = newest(&mut version);
        anyhow::ensure!(
            status == sys::SUCCESS && version >= sys::API_VERSION_SUPPORTED,
            "the graphics driver's NVENC is too old: {version:#x}"
        );
        let mut functions = MaybeUninit::<sys::FunctionList>::zeroed();
        (&raw mut (*functions.as_mut_ptr()).version).write(sys::FUNCTION_LIST_VERSION);
        let status = create(functions.as_mut_ptr());
        anyhow::ensure!(status == sys::SUCCESS, "NvEncodeAPICreateInstance failed: {status}");
        Ok(functions.assume_init())
    }
}
