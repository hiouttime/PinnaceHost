//! The GPU's own video encoder, through Media Foundation: NVENC, Quick Sync or AMF behind a hardware MFT, fed NV12 from
//! the GPU itself (`gpu`) or from memory, writing H.264 or HEVC in Annex B, which this turns into the length-prefixed
//! units of a video packet with a keyframe's parameter sets first (section 7).
//!
//! Hardware MFTs are asynchronous: each asks for a picture (`METransformNeedInput`) and says when one is encoded
//! (`METransformHaveOutput`) through its events. The stream encodes one picture at a time, so `encode` hands one over
//! and waits for what comes out of it; with low latency on and no B-frames each picture comes out on its own.

use std::sync::Once;
use std::time::{Duration, Instant};

use pinnace_protocol::codec::VideoCodec;
use windows::Win32::Foundation::{LUID, VARIANT_TRUE};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonRateControlMode, CODECAPI_AVEncMPVDefaultBPictureCount,
    CODECAPI_AVEncMPVGOPSize, CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVEncVideoInputColorNominalRange,
    CODECAPI_AVEncVideoInputColorPrimaries, CODECAPI_AVEncVideoInputColorTransferFunction,
    CODECAPI_AVEncVideoInputColorTransferMatrix, CODECAPI_AVEncVideoOutputColorNominalRange,
    CODECAPI_AVEncVideoOutputColorPrimaries, CODECAPI_AVEncVideoOutputColorTransferFunction,
    CODECAPI_AVEncVideoOutputColorTransferMatrix, CODECAPI_AVLowLatencyMode, ICodecAPI, IMFActivate, IMFAttributes,
    IMFMediaBuffer, IMFMediaEventGenerator, IMFMediaType, IMFTransform, METransformHaveOutput, METransformNeedInput,
    MF_E_NO_EVENTS_AVAILABLE, MF_E_TRANSFORM_STREAM_CHANGE, MF_EVENT_FLAG_NO_WAIT, MF_LOW_LATENCY, MF_MT_AVG_BITRATE,
    MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG_SEQUENCE_HEADER,
    MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE,
    MF_MT_VIDEO_PRIMARIES, MF_MT_YUV_MATRIX, MF_SA_D3D11_AWARE, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION,
    MFCreateAttributes, MFCreateDXGISurfaceBuffer, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFMediaType_Video, MFNominalRange_16_235, MFSTARTUP_LITE, MFSampleExtension_CleanPoint, MFStartup,
    MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_ADAPTER_LUID, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_ENUM_HARDWARE_VENDOR_ID_Attribute, MFT_FRIENDLY_NAME_Attribute, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_END_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MFTEnum2, MFVideoFormat_H264, MFVideoFormat_HEVC,
    MFVideoFormat_NV12, MFVideoInterlace_Progressive, MFVideoPrimaries_BT709, MFVideoTransFunc_709,
    MFVideoTransferMatrix_BT709, eAVEncCommonRateControlMode_CBR, eAVEncCommonRateControlMode_LowDelayVBR,
    eAVEncH264VProfile_High, eAVEncH265VProfile_Main_420_8, eAVEncVideoColorPrimaries_BT709,
    eAVEncVideoColorTransferFunction_22, eAVEncVideoColorTransferMatrix_BT709,
};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::Variant::{VARIANT, VARIANT_0_0, VT_BOOL, VT_UI4};
use windows::core::{GUID, Interface, PWSTR};

use crate::encode::{Encoded, Yuv420};
use crate::gpu::Converter;

/// How long a picture may take to come out of the encoder before the encoder counts as stuck.
const STALL: Duration = Duration::from_secs(2);

/// COM on this thread, for as long as it lives: undone on drop only if this one did it.
pub struct Com(bool);

impl Com {
    pub fn new() -> Self {
        // SAFETY: undone in drop, on the same thread (`Com` isn't Send). A thread already in a single-threaded
        // apartment keeps it; Media Foundation's objects work from either.
        Com(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }

    /// In an apartment of this thread's own, for UI Automation and the shell.
    pub fn single_threaded() -> Self {
        // SAFETY: as in `new`.
        Com(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: matches the CoInitializeEx that made this.
            unsafe { CoUninitialize() };
        }
    }
}

pub fn start_media_foundation() -> windows::core::Result<()> {
    static START: Once = Once::new();
    static mut RESULT: Option<windows::core::HRESULT> = None;
    // SAFETY: MFStartup runs once for the process and is never shut down, as the host streams until it ends; RESULT
    // is written only inside the Once and read after it.
    unsafe {
        START.call_once(|| {
            RESULT = Some(match MFStartup(MF_VERSION, MFSTARTUP_LITE) {
                Ok(()) => windows::core::HRESULT(0),
                Err(error) => error.code(),
            });
        });
        #[allow(static_mut_refs)]
        RESULT.unwrap_or_default().ok()
    }
}

fn subtype(codec: VideoCodec) -> GUID {
    match codec {
        VideoCodec::Hevc => MFVideoFormat_HEVC,
        VideoCodec::H264 => MFVideoFormat_H264,
    }
}

/// The PCI vendor of the GPU that drives the primary monitor, the one a session streams.
fn primary_vendor() -> Option<u32> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
    // SAFETY: plain DXGI calls; every interface is released on drop.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut adapter_index = 0;
        while let Ok(adapter) = factory.EnumAdapters1(adapter_index) {
            adapter_index += 1;
            let mut output_index = 0;
            while let Ok(output) = adapter.EnumOutputs(output_index) {
                output_index += 1;
                let Ok(description) = output.GetDesc() else { continue };
                let origin = description.DesktopCoordinates;
                if description.AttachedToDesktop.as_bool() && origin.left == 0 && origin.top == 0 {
                    return adapter.GetDesc1().ok().map(|description| description.VendorId);
                }
            }
        }
        None
    }
}

fn vendor_of(activate: &IMFActivate) -> Option<u32> {
    let mut text = PWSTR::null();
    let mut length = 0u32;
    // SAFETY: the string is allocated by Media Foundation, read once and freed.
    let vendor = unsafe {
        activate.GetAllocatedString(&MFT_ENUM_HARDWARE_VENDOR_ID_Attribute, &mut text, &mut length).ok()?;
        let vendor = text.to_string().ok();
        CoTaskMemFree(Some(text.0 as *const _));
        vendor?
    };
    // "VEN_10DE".
    u32::from_str_radix(vendor.strip_prefix("VEN_")?, 16).ok()
}

/// The hardware encoders for `codec` that take NV12, best first, each with its name. Pictures on a GPU take that one's:
/// `adapter`. Through memory any GPU's does, so then they are those of the GPU that drives the primary monitor, and the
/// rest in Media Foundation's order: on a PC with two (a laptop's own and its discrete one) it may well put the lesser
/// first.
fn hardware_encoders(codec: VideoCodec, adapter: Option<LUID>) -> windows::core::Result<Vec<(IMFActivate, String)>> {
    start_media_foundation()?;
    let mut attributes: Option<IMFAttributes> = None;
    if let Some(luid) = adapter {
        // SAFETY: COM calls with an out-parameter that lives for them.
        unsafe { MFCreateAttributes(&mut attributes, 1)? };
        if let Some(attributes) = &attributes {
            let mut bytes = [0u8; 8];
            bytes[..4].copy_from_slice(&luid.LowPart.to_ne_bytes());
            bytes[4..].copy_from_slice(&luid.HighPart.to_ne_bytes());
            // SAFETY: a COM call on a live interface.
            unsafe { attributes.SetBlob(&MFT_ENUM_ADAPTER_LUID, &bytes)? };
        }
    }
    let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
    let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: subtype(codec) };
    let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    // SAFETY: MFTEnum2 hands back an array of `count` activates allocated with CoTaskMemAlloc; each is taken out of
    // it (and so released once dropped) before the array itself is freed.
    unsafe {
        MFTEnum2(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            Some(&output),
            attributes.as_ref(),
            &mut activates,
            &mut count,
        )?;
        let mut found = Vec::new();
        for index in 0..count as usize {
            if let Some(activate) = (*activates.add(index)).take() {
                let name = friendly_name(&activate).unwrap_or_else(|| "a hardware encoder".into());
                found.push((activate, name));
            }
        }
        if !activates.is_null() {
            CoTaskMemFree(Some(activates as *const _));
        }
        if adapter.is_none() && let Some(primary) = primary_vendor() {
            // A stable sort: the order otherwise stays.
            found.sort_by_key(|(activate, _)| vendor_of(activate) != Some(primary));
        }
        Ok(found)
    }
}

fn friendly_name(activate: &IMFActivate) -> Option<String> {
    let mut name = PWSTR::null();
    let mut length = 0u32;
    // SAFETY: the string is allocated by Media Foundation, read once and freed.
    unsafe {
        activate.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut name, &mut length).ok()?;
        let text = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const _));
        text
    }
}

fn pack(high: u32, low: u32) -> u64 {
    (u64::from(high) << 32) | u64::from(low)
}

fn variant_u32(value: u32) -> VARIANT {
    let mut variant = VARIANT::default();
    variant.Anonymous.Anonymous = std::mem::ManuallyDrop::new(VARIANT_0_0 { vt: VT_UI4, ..Default::default() });
    // SAFETY: the union's integer member that VT_UI4 names.
    unsafe { (*variant.Anonymous.Anonymous).Anonymous.ulVal = value };
    variant
}

fn variant_bool(value: bool) -> VARIANT {
    let mut variant = VARIANT::default();
    variant.Anonymous.Anonymous = std::mem::ManuallyDrop::new(VARIANT_0_0 { vt: VT_BOOL, ..Default::default() });
    // SAFETY: the union's member that VT_BOOL names.
    unsafe {
        (*variant.Anonymous.Anonymous).Anonymous.boolVal =
            if value { VARIANT_TRUE } else { windows::Win32::Foundation::VARIANT_FALSE };
    }
    variant
}

/// BT.709, limited range, as the pictures are converted (see `encode::luma_709`) and as the stream's VUI says.
fn describe_colour(media_type: &IMFMediaType) -> windows::core::Result<()> {
    // SAFETY: attribute setters on a live media type.
    unsafe {
        media_type.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        media_type.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        media_type.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        media_type.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
    }
    Ok(())
}

/// BT.709, limited range, in and out, so that the VUI says so: the media types' colour alone doesn't make every encoder
/// write it. An encoder that won't take it is left as it is.
fn set_colour(codec_api: &ICodecAPI) {
    // SAFETY: COM calls on a live interface, each variant living for its call.
    unsafe {
        for (input, output, value) in [
            (
                CODECAPI_AVEncVideoInputColorPrimaries,
                CODECAPI_AVEncVideoOutputColorPrimaries,
                eAVEncVideoColorPrimaries_BT709.0,
            ),
            (
                CODECAPI_AVEncVideoInputColorTransferFunction,
                CODECAPI_AVEncVideoOutputColorTransferFunction,
                eAVEncVideoColorTransferFunction_22.0,
            ),
            (
                CODECAPI_AVEncVideoInputColorTransferMatrix,
                CODECAPI_AVEncVideoOutputColorTransferMatrix,
                eAVEncVideoColorTransferMatrix_BT709.0,
            ),
            // eAVEncVideoNominalRange_16_235, which the bindings leave out.
            (CODECAPI_AVEncVideoInputColorNominalRange, CODECAPI_AVEncVideoOutputColorNominalRange, 2),
        ] {
            let _ = codec_api.SetValue(&input, &variant_u32(value as u32));
            let _ = codec_api.SetValue(&output, &variant_u32(value as u32));
        }
    }
}

pub struct Encoder {
    transform: IMFTransform,
    events: IMFMediaEventGenerator,
    codec_api: ICodecAPI,
    codec: VideoCodec,
    name: String,
    width: usize,
    height: usize,
    /// `METransformNeedInput`s not yet answered with a picture.
    need_input: u32,
    /// The parameter sets the encoder last wrote, for a keyframe that comes without them.
    parameter_sets: Vec<Vec<u8>>,
    started: Instant,
    frame_duration: i64,
    _com: Com,
}

impl Encoder {
    /// The first of the GPU's encoders for `codec` that starts, for `width` × `height` NV12 pictures: `gpu`'s, on its
    /// device, or else from memory.
    pub fn open(
        codec: VideoCodec,
        width: usize,
        height: usize,
        bitrate: u32,
        fps: u32,
        gpu: Option<&Converter>,
    ) -> anyhow::Result<Self> {
        let com = Com::new();
        let candidates = hardware_encoders(codec, gpu.map(Converter::adapter))?;
        if candidates.is_empty() {
            anyhow::bail!("no hardware {codec:?} encoder");
        }
        let mut failures = Vec::new();
        for (activate, name) in candidates {
            match Self::start(&activate, codec, width, height, bitrate, fps, gpu) {
                Ok((transform, events, codec_api)) => {
                    return Ok(Encoder {
                        transform,
                        events,
                        codec_api,
                        codec,
                        name,
                        width,
                        height,
                        need_input: 0,
                        parameter_sets: Vec::new(),
                        started: Instant::now(),
                        frame_duration: 10_000_000 / i64::from(fps.max(1)),
                        _com: com,
                    });
                }
                Err(error) => {
                    // SAFETY: lets go of what activating it made.
                    let _ = unsafe { activate.ShutdownObject() };
                    failures.push(format!("{name}: {error}"));
                }
            }
        }
        anyhow::bail!("no hardware {codec:?} encoder starts ({})", failures.join("; "))
    }

    fn start(
        activate: &IMFActivate,
        codec: VideoCodec,
        width: usize,
        height: usize,
        bitrate: u32,
        fps: u32,
        gpu: Option<&Converter>,
    ) -> anyhow::Result<(IMFTransform, IMFMediaEventGenerator, ICodecAPI)> {
        // SAFETY: COM calls on interfaces that live for them.
        unsafe {
            let transform: IMFTransform = activate.ActivateObject()?;
            let attributes = transform.GetAttributes()?;
            // A hardware MFT is asynchronous, and stays locked until its caller says it knows.
            attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            let _ = attributes.SetUINT32(&MF_LOW_LATENCY, 1);
            if let Some(gpu) = gpu {
                anyhow::ensure!(attributes.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) != 0, "takes no Direct3D textures");
                transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, gpu.manager().as_raw() as usize)?;
            }
            let codec_api: ICodecAPI = transform.cast()?;
            // Low delay first; an encoder without it gets constant bitrate. Neither is required: the bitrate still
            // holds on average.
            if codec_api
                .SetValue(&CODECAPI_AVEncCommonRateControlMode, &variant_u32(eAVEncCommonRateControlMode_LowDelayVBR.0 as u32))
                .is_err()
            {
                let _ = codec_api
                    .SetValue(&CODECAPI_AVEncCommonRateControlMode, &variant_u32(eAVEncCommonRateControlMode_CBR.0 as u32));
            }
            let _ = codec_api.SetValue(&CODECAPI_AVLowLatencyMode, &variant_bool(true));
            let _ = codec_api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &variant_u32(bitrate));
            let _ = codec_api.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &variant_u32(0));
            // Keyframes when the phone asks, and otherwise about once a minute.
            let _ = codec_api.SetValue(&CODECAPI_AVEncMPVGOPSize, &variant_u32(fps.max(1) * 60));
            set_colour(&codec_api);

            // An encoder's output type goes first, then its input's.
            let output = MFCreateMediaType()?;
            output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            output.SetGUID(&MF_MT_SUBTYPE, &subtype(codec))?;
            output.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
            output.SetUINT64(&MF_MT_FRAME_SIZE, pack(width as u32, height as u32))?;
            output.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
            output.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
            output.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            let profile = match codec {
                VideoCodec::Hevc => eAVEncH265VProfile_Main_420_8.0,
                VideoCodec::H264 => eAVEncH264VProfile_High.0,
            };
            output.SetUINT32(&MF_MT_MPEG2_PROFILE, profile as u32)?;
            describe_colour(&output)?;
            transform.SetOutputType(0, &output, 0)?;

            let input = MFCreateMediaType()?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            input.SetUINT64(&MF_MT_FRAME_SIZE, pack(width as u32, height as u32))?;
            input.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
            input.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
            input.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            describe_colour(&input)?;
            transform.SetInputType(0, &input, 0)?;
            // Again now that the types are set: some encoders (Intel's) take them only then.
            set_colour(&codec_api);

            let events: IMFMediaEventGenerator = transform.cast()?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok((transform, events, codec_api))
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn codec(&self) -> VideoCodec {
        self.codec
    }

    /// Changes the bitrate on the go, with no keyframe. `false` when the encoder won't.
    pub fn set_bitrate(&mut self, bitrate: u32) -> bool {
        // SAFETY: a COM call on a live interface, the variant living for it.
        unsafe { self.codec_api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &variant_u32(bitrate)) }.is_ok()
    }

    /// Waits until `deadline` for the encoder's next event; `true` if it was `METransformHaveOutput`.
    fn next_event(&mut self, deadline: Instant) -> anyhow::Result<bool> {
        loop {
            // SAFETY: a COM call on a live interface.
            match unsafe { self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(event) => {
                    // SAFETY: as above.
                    let (kind, status) = unsafe { (event.GetType()?, event.GetStatus()?) };
                    status.ok().map_err(|error| anyhow::anyhow!("the encoder failed: {error}"))?;
                    if kind == METransformNeedInput.0 as u32 {
                        self.need_input += 1;
                        return Ok(false);
                    }
                    if kind == METransformHaveOutput.0 as u32 {
                        return Ok(true);
                    }
                    // Anything else, as a drain's end or a marker, matters not here.
                }
                Err(error) if error.code() == MF_E_NO_EVENTS_AVAILABLE => {
                    if Instant::now() >= deadline {
                        anyhow::bail!("the encoder stalled");
                    }
                    std::thread::sleep(Duration::from_micros(500));
                }
                Err(error) => return Err(error.into()),
            }
        }
    }

    /// Encodes `picture`, which must be NV12 at the encoder's size, as a keyframe when `keyframe`.
    pub fn encode(&mut self, picture: &Yuv420, keyframe: bool) -> anyhow::Result<Option<Encoded>> {
        anyhow::ensure!(
            picture.interleaved() && picture.size() == (self.width, self.height),
            "the hardware encoder takes NV12 at {}x{}",
            self.width,
            self.height
        );
        let bytes = picture.bytes();
        // SAFETY: the buffer is locked while written and holds `bytes.len()` bytes.
        let buffer = unsafe {
            let buffer = MFCreateMemoryBuffer(bytes.len() as u32)?;
            let mut data = std::ptr::null_mut();
            buffer.Lock(&mut data, None, None)?;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(bytes.len() as u32)?;
            buffer
        };
        self.encode_buffer(&buffer, keyframe)
    }

    /// Encodes `picture`, an NV12 texture of the encoder's size on the device it was opened with, as a keyframe when
    /// `keyframe`.
    pub fn encode_texture(&mut self, picture: &ID3D11Texture2D, keyframe: bool) -> anyhow::Result<Option<Encoded>> {
        // SAFETY: COM calls on live interfaces; the buffer holds the texture for as long as it lives.
        let buffer = unsafe {
            let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, picture, 0, false)?;
            // It starts out as empty, whatever the texture holds.
            buffer.SetCurrentLength(buffer.GetMaxLength()?)?;
            buffer
        };
        self.encode_buffer(&buffer, keyframe)
    }

    fn encode_buffer(&mut self, buffer: &IMFMediaBuffer, keyframe: bool) -> anyhow::Result<Option<Encoded>> {
        let deadline = Instant::now() + STALL;
        while self.need_input == 0 {
            if self.next_event(deadline)? {
                // Output from an earlier picture, which an encoder that holds pictures back would give only now;
                // the stream has gone on, so it isn't sent.
                let _ = self.collect()?;
            }
        }
        // SAFETY: COM calls on live interfaces.
        let sample = unsafe {
            let sample = MFCreateSample()?;
            sample.AddBuffer(buffer)?;
            sample.SetSampleTime(self.started.elapsed().as_nanos() as i64 / 100)?;
            sample.SetSampleDuration(self.frame_duration)?;
            sample
        };
        if keyframe {
            // SAFETY: a COM call on a live interface, the variant living for it.
            unsafe { self.codec_api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &variant_u32(1))? };
        }
        // SAFETY: as above.
        unsafe { self.transform.ProcessInput(0, &sample, 0)? };
        self.need_input -= 1;
        let deadline = Instant::now() + STALL;
        loop {
            if self.next_event(deadline)? {
                if let Some(encoded) = self.collect()? {
                    return Ok(Some(encoded));
                }
            }
        }
    }

    /// Takes what the encoder has, as length-prefixed units with a keyframe's parameter sets first. `None` when it
    /// had nothing after all, as when its output's type changed.
    fn collect(&mut self) -> anyhow::Result<Option<Encoded>> {
        // SAFETY: COM calls on live interfaces; the output sample, ours or the encoder's, is taken back out of the
        // buffer struct so that it is released, and so are any events it carries.
        let sample = unsafe {
            let info = self.transform.GetOutputStreamInfo(0)?;
            let provides = info.dwFlags
                & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32)
                != 0;
            let ours = if provides {
                None
            } else {
                let sample = MFCreateSample()?;
                sample.AddBuffer(&MFCreateMemoryBuffer(info.cbSize.max(1 << 20))?)?;
                Some(sample)
            };
            let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: std::mem::ManuallyDrop::new(ours),
                dwStatus: 0,
                pEvents: std::mem::ManuallyDrop::new(None),
            }];
            let mut status = 0u32;
            let result = self.transform.ProcessOutput(0, &mut buffers, &mut status);
            let sample = std::mem::ManuallyDrop::take(&mut buffers[0].pSample);
            drop(std::mem::ManuallyDrop::take(&mut buffers[0].pEvents));
            match result {
                Ok(()) => sample,
                Err(error) if error.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    let available = self.transform.GetOutputAvailableType(0, 0)?;
                    self.transform.SetOutputType(0, &available, 0)?;
                    return Ok(None);
                }
                Err(error) => return Err(error.into()),
            }
        };
        let Some(sample) = sample else { return Ok(None) };
        // SAFETY: the buffer is read only while locked.
        let (annex_b, clean_point) = unsafe {
            let buffer = sample.ConvertToContiguousBuffer()?;
            let mut data = std::ptr::null_mut();
            let mut length = 0u32;
            buffer.Lock(&mut data, None, Some(&mut length))?;
            let bytes = std::slice::from_raw_parts(data, length as usize).to_vec();
            buffer.Unlock()?;
            (bytes, sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0)
        };
        if self.parameter_sets.is_empty() {
            self.parameter_sets = self.sequence_header();
        }
        Ok(packetize(self.codec, &annex_b, clean_point, &mut self.parameter_sets))
    }

    /// The parameter sets the output type carries, if it does.
    fn sequence_header(&self) -> Vec<Vec<u8>> {
        // SAFETY: COM calls on a live interface; the blob is read into memory of its size.
        unsafe {
            let Ok(output) = self.transform.GetOutputCurrentType(0) else { return Vec::new() };
            let Ok(size) = output.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) else { return Vec::new() };
            let mut header = vec![0u8; size as usize];
            if output.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut header, None).is_err() {
                return Vec::new();
            }
            annex_b_units(&header)
                .into_iter()
                .filter(|unit| is_parameter_set(self.codec, unit))
                .map(<[u8]>::to_vec)
                .collect()
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: COM calls on live interfaces, before they are released.
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if let Ok(shutdown) = self.transform.cast::<windows::Win32::Media::MediaFoundation::IMFShutdown>() {
                let _ = shutdown.Shutdown();
            }
        }
    }
}

/// The units of an Annex B stream, past their start codes, without the zeros that may trail them.
pub fn annex_b_units(stream: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut index = 0;
    while index + 3 <= stream.len() {
        if stream[index] == 0 && stream[index + 1] == 0 && stream[index + 2] == 1 {
            starts.push(index + 3);
            index += 3;
        } else {
            index += 1;
        }
    }
    let mut units = Vec::new();
    for (position, &start) in starts.iter().enumerate() {
        let end = starts.get(position + 1).map_or(stream.len(), |next| next - 3);
        let mut unit = &stream[start..end.max(start)];
        while let Some((&0, rest)) = unit.split_last() {
            unit = rest;
        }
        if !unit.is_empty() {
            units.push(unit);
        }
    }
    units
}

fn unit_type(codec: VideoCodec, unit: &[u8]) -> u8 {
    match codec {
        VideoCodec::Hevc => (unit[0] >> 1) & 0x3f,
        VideoCodec::H264 => unit[0] & 0x1f,
    }
}

/// VPS, SPS or PPS.
fn is_parameter_set(codec: VideoCodec, unit: &[u8]) -> bool {
    match codec {
        VideoCodec::Hevc => matches!(unit_type(codec, unit), 32..=34),
        VideoCodec::H264 => matches!(unit_type(codec, unit), 7 | 8),
    }
}

/// A picture a decoder can start from: IDR (H.264); BLA, IDR or CRA (HEVC).
fn is_random_access(codec: VideoCodec, unit: &[u8]) -> bool {
    match codec {
        VideoCodec::Hevc => matches!(unit_type(codec, unit), 16..=21),
        VideoCodec::H264 => unit_type(codec, unit) == 5,
    }
}

fn is_delimiter(codec: VideoCodec, unit: &[u8]) -> bool {
    match codec {
        VideoCodec::Hevc => unit_type(codec, unit) == 35,
        VideoCodec::H264 => unit_type(codec, unit) == 9,
    }
}

/// One encoded picture in Annex B to a video packet's units: access unit delimiters left out, and a keyframe's
/// parameter sets first, in VPS, SPS, PPS order, from `known` when the picture came without them. `known` keeps the
/// newest the encoder wrote.
pub fn packetize(
    codec: VideoCodec,
    annex_b: &[u8],
    clean_point: bool,
    known: &mut Vec<Vec<u8>>,
) -> Option<Encoded> {
    let units: Vec<&[u8]> = annex_b_units(annex_b).into_iter().filter(|unit| !is_delimiter(codec, unit)).collect();
    let keyframe = clean_point || units.iter().any(|unit| is_random_access(codec, unit));
    let mut written: Vec<&[u8]> = units.iter().copied().filter(|unit| is_parameter_set(codec, unit)).collect();
    if !written.is_empty() {
        *known = written.iter().map(|unit| unit.to_vec()).collect();
    }
    let picture: Vec<&[u8]> = units.iter().copied().filter(|unit| !is_parameter_set(codec, unit)).collect();
    if picture.is_empty() {
        return None;
    }
    let mut ordered: Vec<&[u8]> = Vec::new();
    if keyframe {
        if written.is_empty() {
            written = known.iter().map(Vec::as_slice).collect();
        }
        written.sort_by_key(|unit| unit_type(codec, unit));
        ordered.extend(written);
    }
    ordered.extend(picture);
    let mut packed = Vec::with_capacity(ordered.iter().map(|unit| 4 + unit.len()).sum());
    for unit in ordered {
        packed.extend_from_slice(&(unit.len() as u32).to_be_bytes());
        packed.extend_from_slice(unit);
    }
    Some(Encoded { units: packed, keyframe })
}

/// Opens the GPU's encoder for `codec` at a small size and encodes one picture through it, to learn before a session
/// names its codec whether the encoder really works here. The encoder's name when it does.
pub fn probe(codec: VideoCodec) -> anyhow::Result<String> {
    let (width, height) = (640, 360);
    let mut encoder = Encoder::open(codec, width, height, 2_000_000, 30, None)?;
    let picture = Yuv420::nv12(width, height);
    let encoded = encoder.encode(&picture, true)?.ok_or_else(|| anyhow::anyhow!("the test picture didn't come out"))?;
    let units = crate::encode::units(&encoded.units).ok_or_else(|| anyhow::anyhow!("the test picture doesn't parse"))?;
    anyhow::ensure!(
        encoded.keyframe && is_parameter_set(codec, units[0]),
        "the test keyframe doesn't start with its parameter sets"
    );
    Ok(encoder.name().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(codec: VideoCodec, encoded: &Encoded) -> Vec<u8> {
        crate::encode::units(&encoded.units).unwrap().iter().map(|unit| unit_type(codec, unit)).collect()
    }

    #[test]
    fn annex_b_splits_on_both_start_codes() {
        let stream = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 0, 1, 0x65, 4, 5, 0];
        assert_eq!(annex_b_units(&stream), vec![&[0x67, 1, 2][..], &[0x68, 3][..], &[0x65, 4, 5][..]]);
        assert!(annex_b_units(&[1, 2, 3]).is_empty());
    }

    #[test]
    fn a_keyframe_gets_its_parameter_sets_first_even_when_the_encoder_left_them_out() {
        let mut known = Vec::new();
        // AUD, SPS, PPS, IDR, as an encoder may write them: the AUD goes, the rest stays in order.
        let first = [0, 0, 0, 1, 0x09, 0xf0, 0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 2, 0, 0, 0, 1, 0x65, 3];
        let encoded = packetize(VideoCodec::H264, &first, false, &mut known).unwrap();
        assert!(encoded.keyframe);
        assert_eq!(kinds(VideoCodec::H264, &encoded), [7, 8, 5]);
        // A later IDR alone comes with the ones written before.
        let later = [0, 0, 0, 1, 0x65, 4];
        let encoded = packetize(VideoCodec::H264, &later, false, &mut known).unwrap();
        assert_eq!(kinds(VideoCodec::H264, &encoded), [7, 8, 5]);
        // A P picture stays on its own.
        let p = [0, 0, 1, 0x41, 5];
        let encoded = packetize(VideoCodec::H264, &p, false, &mut known).unwrap();
        assert!(!encoded.keyframe);
        assert_eq!(kinds(VideoCodec::H264, &encoded), [1]);
    }

    #[test]
    fn hevc_parameter_sets_go_vps_sps_pps() {
        let mut known = Vec::new();
        // SEI, SPS, VPS, PPS, IDR_W_RADL, out of order on purpose.
        let stream = [
            0, 0, 0, 1, 0x4e, 1, 9, 0, 0, 0, 1, 0x42, 1, 7, 0, 0, 0, 1, 0x40, 1, 6, 0, 0, 0, 1, 0x44, 1, 8, 0, 0, 0, 1,
            0x26, 1, 5,
        ];
        let encoded = packetize(VideoCodec::Hevc, &stream, false, &mut known).unwrap();
        assert!(encoded.keyframe);
        assert_eq!(kinds(VideoCodec::Hevc, &encoded), [32, 33, 34, 39, 19]);
        // TRAIL_R is no keyframe.
        let encoded = packetize(VideoCodec::Hevc, &[0, 0, 1, 0x02, 1, 4], false, &mut known).unwrap();
        assert!(!encoded.keyframe);
    }

    /// The GPU's encoders, on a PC that has them: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn the_gpu_encodes_both_codecs() {
        let _com = Com::new();
        for codec in [VideoCodec::Hevc, VideoCodec::H264] {
            let name = probe(codec).unwrap();
            println!("{codec:?}: {name}");
            let (width, height) = (1920, 1080);
            let mut encoder = Encoder::open(codec, width, height, 8_000_000, 60, None).unwrap();
            let mut picture = Yuv420::nv12(width, height);
            let bgra: Vec<u8> = (0..width * height).flat_map(|i| [(i % 251) as u8, (i % 241) as u8, 90, 255]).collect();
            picture.fill(&crate::capture::Picture { bgra: &bgra, pitch: width * 4, width, height });
            let started = Instant::now();
            let mut keyframes = 0;
            for index in 0..60 {
                let keyframe = index == 0 || index == 30;
                let encoded = encoder.encode(&picture, keyframe).unwrap().expect("each picture comes out");
                let units = crate::encode::units(&encoded.units).unwrap();
                if keyframe {
                    assert!(encoded.keyframe, "picture {index} is a keyframe");
                    assert!(is_parameter_set(codec, units[0]), "led by its parameter sets");
                    keyframes += 1;
                }
                if encoded.keyframe && !keyframe {
                    keyframes += 1;
                }
            }
            assert!(encoder.set_bitrate(4_000_000), "the bitrate changes on the go");
            println!("{codec:?}: 60 pictures in {:?}, {keyframes} keyframes", started.elapsed());
            if let Some(path) = std::env::var_os("PINNACE_GPU_DUMP") {
                // One keyframe in Annex B, for ffprobe to read its VUI.
                let encoded = encoder.encode(&picture, true).unwrap().unwrap();
                let mut annex_b = Vec::new();
                for unit in crate::encode::units(&encoded.units).unwrap() {
                    annex_b.extend_from_slice(&[0, 0, 0, 1]);
                    annex_b.extend_from_slice(unit);
                }
                let mut path = std::path::PathBuf::from(path);
                path.push(format!("gpu-{codec:?}.bin"));
                std::fs::write(path, annex_b).unwrap();
            }
        }
    }
}
