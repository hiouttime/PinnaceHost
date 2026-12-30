//! The part of oneVPL's C interface that `onevpl` calls, laid out as in the headers of intel/libvpl (`mfxsession.h`,
//! `mfxvideo.h`, `mfxstructures.h`), with the headers' own names beside these.
//!
//! Those headers are Copyright Intel Corporation. SPDX-License-Identifier: MIT

use std::ffi::c_void;

use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::LibraryLoader::GetProcAddress;
use windows::core::s;

/// `mfxStatus`: errors are below zero, warnings above it.
pub type Status = i32;
pub type Session = *mut c_void;
pub type SyncPoint = *mut c_void;

pub const ERR_UNSUPPORTED: Status = -3;
pub const ERR_MORE_DATA: Status = -10;
pub const WRN_IN_EXECUTION: Status = 1;
pub const WRN_DEVICE_BUSY: Status = 2;

pub const ACCEL_MODE_VIA_D3D11: u32 = 0x0300;
pub const HANDLE_D3D11_DEVICE: u32 = 3;
pub const CODEC_HEVC: u32 = u32::from_le_bytes(*b"HEVC");
pub const PROFILE_HEVC_REXT: u16 = 4;
/// `MFX_LEVEL_HEVC_51` in `MFX_TIER_HEVC_HIGH`.
pub const LEVEL_HEVC_51_HIGH: u16 = 51 | 0x100;
pub const FOURCC_AYUV: u32 = u32::from_le_bytes(*b"AYUV");
pub const CHROMAFORMAT_YUV444: u16 = 3;
pub const PICSTRUCT_PROGRESSIVE: u16 = 1;
pub const IOPATTERN_IN_VIDEO_MEMORY: u16 = 1;
pub const TARGETUSAGE_BEST_SPEED: u16 = 7;
pub const RATECONTROL_VBR: u16 = 2;
pub const CODINGOPTION_ON: u16 = 0x10;
pub const CODINGOPTION_OFF: u16 = 0x20;
pub const FRAMETYPE_I: u16 = 0x01;
pub const FRAMETYPE_REF: u16 = 0x40;
pub const FRAMETYPE_IDR: u16 = 0x80;

macro_rules! library {
    ($($field:ident = $name:literal($($argument:ty),*);)*) => {
        /// The driver's functions.
        pub struct Library {
            $(pub $field: unsafe extern "C" fn($($argument),*) -> Status,)*
        }

        impl Library {
            /// `None` when `module` lacks one of them.
            ///
            /// # Safety
            /// `module` must be oneVPL's runtime, and stay loaded.
            pub unsafe fn of(module: HMODULE) -> Option<Self> {
                // SAFETY: each is declared as the runtime's header declares it.
                unsafe { Some(Library { $($field: std::mem::transmute(GetProcAddress(module, s!($name))?),)* }) }
            }
        }
    };
}

library! {
    initialize = "MFXInitialize"(InitializationParam, *mut Session);
    close = "MFXClose"(Session);
    set_handle = "MFXVideoCORE_SetHandle"(Session, u32, *mut c_void);
    set_frame_allocator = "MFXVideoCORE_SetFrameAllocator"(Session, *const FrameAllocator);
    sync_operation = "MFXVideoCORE_SyncOperation"(Session, SyncPoint, u32);
    encode_init = "MFXVideoENCODE_Init"(Session, *mut VideoParam);
    encode_reset = "MFXVideoENCODE_Reset"(Session, *mut VideoParam);
    encode_get_video_param = "MFXVideoENCODE_GetVideoParam"(Session, *mut VideoParam);
    encode_frame_async = "MFXVideoENCODE_EncodeFrameAsync"(
        Session, *mut EncodeCtrl, *mut FrameSurface, *mut Bitstream, *mut SyncPoint
    );
    encode_close = "MFXVideoENCODE_Close"(Session);
}

/// `mfxInitializationParam`.
#[repr(C)]
pub struct InitializationParam {
    pub acceleration_mode: u32,
    pub reserved: [u16; 3],
    pub num_ext_param: u16,
    pub ext_param: *mut *mut ExtBuffer,
    pub vendor_impl_id: u32,
    pub reserved2: [u32; 3],
}

/// `mfxFrameInfo`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FrameInfo {
    pub reserved: [u32; 4],
    pub channel_id: u16,
    pub bit_depth_luma: u16,
    pub bit_depth_chroma: u16,
    pub shift: u16,
    pub frame_id: [u16; 4],
    pub four_cc: u32,
    pub width: u16,
    pub height: u16,
    pub crop_x: u16,
    pub crop_y: u16,
    pub crop_w: u16,
    pub crop_h: u16,
    pub frame_rate_n: u32,
    pub frame_rate_d: u32,
    pub reserved3: u16,
    pub aspect_ratio_w: u16,
    pub aspect_ratio_h: u16,
    pub pic_struct: u16,
    pub chroma_format: u16,
    pub reserved2: u16,
}

/// `mfxInfoMFX`, with the members an encoder uses.
#[repr(C)]
pub struct InfoMfx {
    pub reserved: [u32; 7],
    pub low_power: u16,
    pub brc_param_multiplier: u16,
    pub frame_info: FrameInfo,
    pub codec_id: u32,
    pub codec_profile: u16,
    pub codec_level: u16,
    pub num_thread: u16,
    pub target_usage: u16,
    pub gop_pic_size: u16,
    pub gop_ref_dist: u16,
    pub gop_opt_flag: u16,
    pub idr_interval: u16,
    pub rate_control_method: u16,
    pub initial_delay_in_kb: u16,
    pub buffer_size_in_kb: u16,
    pub target_kbps: u16,
    pub max_kbps: u16,
    pub num_slice: u16,
    pub num_ref_frame: u16,
    pub encoded_order: u16,
}

/// `mfxVideoParam`.
#[repr(C)]
pub struct VideoParam {
    pub alloc_id: u32,
    pub reserved: [u32; 2],
    pub reserved3: u16,
    pub async_depth: u16,
    pub mfx: InfoMfx,
    /// The rest of a union with the larger `mfxInfoVPP`.
    pub union_rest: [u32; 8],
    pub protected: u16,
    pub io_pattern: u16,
    pub ext_param: *mut *mut ExtBuffer,
    pub num_ext_param: u16,
    pub reserved2: u16,
}

/// `mfxFrameData`.
#[repr(C)]
pub struct FrameData {
    pub ext_param: *mut *mut ExtBuffer,
    pub num_ext_param: u16,
    pub reserved: [u16; 9],
    pub mem_type: u16,
    pub pitch_high: u16,
    pub time_stamp: u64,
    pub frame_order: u32,
    pub locked: u16,
    pub pitch: u16,
    pub planes: [*mut u8; 4],
    pub mem_id: *mut c_void,
    pub corrupted: u16,
    pub data_flag: u16,
}

/// `mfxFrameSurface1`.
#[repr(C)]
pub struct FrameSurface {
    pub frame_interface: *mut c_void,
    pub version: u16,
    pub reserved1: [u16; 3],
    pub info: FrameInfo,
    pub data: FrameData,
}

/// `mfxBitstream`.
#[repr(C)]
pub struct Bitstream {
    pub encrypted_data: *mut c_void,
    pub ext_param: *mut *mut ExtBuffer,
    pub num_ext_param: u16,
    pub reserved1: u16,
    pub codec_id: u32,
    pub decode_time_stamp: i64,
    pub time_stamp: u64,
    pub data: *mut u8,
    pub data_offset: u32,
    pub data_length: u32,
    pub max_length: u32,
    pub pic_struct: u16,
    pub frame_type: u16,
    pub data_flag: u16,
    pub reserved2: u16,
}

/// `mfxEncodeCtrl`.
#[repr(C)]
pub struct EncodeCtrl {
    pub header: ExtBuffer,
    pub reserved: [u32; 4],
    pub reserved1: u16,
    pub mfx_nal_unit_type: u16,
    pub skip_frame: u16,
    pub qp: u16,
    pub frame_type: u16,
    pub num_ext_param: u16,
    pub num_payload: u16,
    pub reserved2: u16,
    pub ext_param: *mut *mut ExtBuffer,
    pub payload: *mut *mut c_void,
}

/// `mfxFrameAllocator`. A request and its response are never looked into here.
#[repr(C)]
pub struct FrameAllocator {
    pub reserved: [u32; 4],
    pub this: *mut c_void,
    pub alloc: unsafe extern "C" fn(this: *mut c_void, request: *mut c_void, response: *mut c_void) -> Status,
    pub lock: unsafe extern "C" fn(this: *mut c_void, id: *mut c_void, data: *mut FrameData) -> Status,
    pub unlock: unsafe extern "C" fn(this: *mut c_void, id: *mut c_void, data: *mut FrameData) -> Status,
    pub get_handle: unsafe extern "C" fn(this: *mut c_void, id: *mut c_void, handle: *mut HandlePair) -> Status,
    pub free: unsafe extern "C" fn(this: *mut c_void, response: *mut c_void) -> Status,
}

// SAFETY: only its functions make use of `this`, and nothing here changes one once it is made.
unsafe impl Sync for FrameAllocator {}

/// `mfxHDLPair`: for Direct3D 11, a texture and its subresource's number.
#[repr(C)]
pub struct HandlePair {
    pub first: *mut c_void,
    pub second: *mut c_void,
}

/// `mfxExtBuffer`, which each of those below starts with.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ExtBuffer {
    pub buffer_id: u32,
    pub buffer_size: u32,
}

impl ExtBuffer {
    /// The header of a `T`, which goes by `id`.
    pub const fn of<T>(id: &[u8; 4]) -> Self {
        ExtBuffer { buffer_id: u32::from_le_bytes(*id), buffer_size: size_of::<T>() as u32 }
    }
}

/// `mfxExtVideoSignalInfo`, "VSIN".
#[repr(C)]
pub struct VideoSignalInfo {
    pub header: ExtBuffer,
    pub video_format: u16,
    pub video_full_range: u16,
    pub colour_description_present: u16,
    pub colour_primaries: u16,
    pub transfer_characteristics: u16,
    pub matrix_coefficients: u16,
}

/// `mfxExtCodingOption`, "CDOP".
#[repr(C)]
pub struct CodingOption {
    pub header: ExtBuffer,
    pub others: [u16; 13],
    pub nal_hrd_conformance: u16,
    pub others2: u16,
    pub vui_vcl_hrd_parameters: u16,
    pub others3: [u16; 8],
    pub au_delimiter: u16,
    pub others4: u16,
    pub pic_timing_sei: u16,
    pub vui_nal_hrd_parameters: u16,
}

/// `mfxExtEncoderResetOption`, "ENRO".
#[repr(C)]
pub struct EncoderResetOption {
    pub header: ExtBuffer,
    pub start_new_sequence: u16,
    pub reserved: [u16; 11],
}

const _: () = {
    assert!(size_of::<InitializationParam>() == 40);
    assert!(size_of::<FrameInfo>() == 68);
    assert!(size_of::<InfoMfx>() == 136);
    assert!(size_of::<VideoParam>() == 208);
    assert!(size_of::<FrameData>() == 96);
    assert!(size_of::<FrameSurface>() == 184);
    assert!(size_of::<Bitstream>() == 72);
    assert!(size_of::<EncodeCtrl>() == 56);
    assert!(size_of::<FrameAllocator>() == 64);
    assert!(size_of::<VideoSignalInfo>() == 20);
    assert!(size_of::<CodingOption>() == 64);
    assert!(size_of::<EncoderResetOption>() == 32);
};
