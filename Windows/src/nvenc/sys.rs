//! The part of NVENC's C interface that `nvenc` calls, laid out as in `nvEncodeAPI.h` of the Video Codec SDK 12.0, with
//! that header's own names beside these. The end of a structure that this host leaves at zero is one `rest`.
//!
//! That header is Copyright (c) 2010-2022 NVIDIA Corporation. SPDX-License-Identifier: MIT

use std::ffi::{c_char, c_void};

use windows::core::GUID;

/// `NVENCSTATUS`.
pub type Status = i32;
/// The encoder, and the textures and buffers it knows.
pub type Handle = *mut c_void;

pub const SUCCESS: Status = 0;
pub const ERR_NEED_MORE_INPUT: Status = 17;

/// `NVENCAPI_VERSION`, 12.0.
pub const API_VERSION: u32 = 12;
/// The same as `NvEncodeAPIGetMaxSupportedVersion` counts.
pub const API_VERSION_SUPPORTED: u32 = 12 << 4;

/// `NVENCAPI_STRUCT_VERSION`.
const fn version(structure: u32) -> u32 {
    API_VERSION | structure << 16 | 0x7 << 28
}

pub const FUNCTION_LIST_VERSION: u32 = version(2);
pub const OPEN_SESSION_VERSION: u32 = version(1);
pub const CAPS_VERSION: u32 = version(1);
pub const PRESET_CONFIG_VERSION: u32 = version(4) | 1 << 31;
pub const CONFIG_VERSION: u32 = version(8) | 1 << 31;
pub const INITIALIZE_VERSION: u32 = version(5) | 1 << 31;
pub const RECONFIGURE_VERSION: u32 = version(1) | 1 << 31;
pub const BITSTREAM_BUFFER_VERSION: u32 = version(1);
pub const REGISTER_RESOURCE_VERSION: u32 = version(4);
pub const MAP_INPUT_VERSION: u32 = version(4);
pub const PIC_PARAMS_VERSION: u32 = version(6) | 1 << 31;
pub const LOCK_BITSTREAM_VERSION: u32 = version(2);

pub const CODEC_HEVC: GUID = GUID::from_u128(0x790cdc88_4522_4d7b_9425_bda9975f7603);
pub const PROFILE_HEVC_FREXT: GUID = GUID::from_u128(0x51ec32b5_1b4c_453c_9cbd_b616bd621341);
/// The fastest.
pub const PRESET_P1: GUID = GUID::from_u128(0xfc0a8d3e_45f8_4cf8_80c7_298871590ebf);

pub const DEVICE_TYPE_DIRECTX: u32 = 0;
pub const CAPS_SUPPORT_YUV444_ENCODE: u32 = 33;
/// `NVENC_INFINITE_GOPLENGTH`.
pub const INFINITE_GOP: u32 = 0xffff_ffff;
pub const TUNING_ULTRA_LOW_LATENCY: u32 = 3;
pub const RC_CBR: u32 = 2;
pub const RESOURCE_TYPE_DIRECTX: u32 = 0;
pub const BUFFER_FORMAT_AYUV: u32 = 0x0400_0000;
pub const PIC_STRUCT_FRAME: u32 = 1;
pub const PIC_FLAG_FORCEIDR: u32 = 2;
pub const PIC_FLAG_OUTPUT_SPSPPS: u32 = 4;

/// Bits of `ConfigHevc::flags`.
pub const HEVC_REPEAT_SPSPPS: u32 = 1 << 7;
pub const HEVC_CHROMA_FORMAT_IDC: u32 = 3 << 9;

/// The two functions the driver's library exports.
pub type GetMaxSupportedVersion = unsafe extern "system" fn(*mut u32) -> Status;
pub type CreateInstance = unsafe extern "system" fn(*mut FunctionList) -> Status;

/// `NV_ENCODE_API_FUNCTION_LIST`. The driver fills in every function of the version asked for.
#[repr(C)]
pub struct FunctionList {
    pub version: u32,
    pub reserved: u32,
    pub others: [usize; 7],
    pub get_encode_caps: unsafe extern "system" fn(Handle, GUID, *mut CapsParam, *mut i32) -> Status,
    pub others2: [usize; 3],
    pub initialize_encoder: unsafe extern "system" fn(Handle, *mut InitializeParams) -> Status,
    pub others3: [usize; 2],
    pub create_bitstream_buffer: unsafe extern "system" fn(Handle, *mut CreateBitstreamBuffer) -> Status,
    pub destroy_bitstream_buffer: unsafe extern "system" fn(Handle, Handle) -> Status,
    pub encode_picture: unsafe extern "system" fn(Handle, *mut PicParams) -> Status,
    pub lock_bitstream: unsafe extern "system" fn(Handle, *mut LockBitstream) -> Status,
    pub unlock_bitstream: unsafe extern "system" fn(Handle, Handle) -> Status,
    pub others4: [usize; 6],
    pub map_input_resource: unsafe extern "system" fn(Handle, *mut MapInputResource) -> Status,
    pub unmap_input_resource: unsafe extern "system" fn(Handle, Handle) -> Status,
    pub destroy_encoder: unsafe extern "system" fn(Handle) -> Status,
    pub others5: [usize; 1],
    pub open_encode_session_ex: unsafe extern "system" fn(*mut OpenSessionParams, *mut Handle) -> Status,
    pub register_resource: unsafe extern "system" fn(Handle, *mut RegisterResource) -> Status,
    pub unregister_resource: unsafe extern "system" fn(Handle, Handle) -> Status,
    pub reconfigure_encoder: unsafe extern "system" fn(Handle, *mut ReconfigureParams) -> Status,
    pub others6: [usize; 4],
    pub get_last_error_string: unsafe extern "system" fn(Handle) -> *const c_char,
    pub others7: [usize; 1],
    pub get_encode_preset_config_ex: unsafe extern "system" fn(Handle, GUID, GUID, u32, *mut PresetConfig) -> Status,
    pub rest: [usize; 278],
}

/// `NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS`.
#[repr(C)]
pub struct OpenSessionParams {
    pub version: u32,
    pub device_type: u32,
    pub device: *mut c_void,
    pub reserved: *mut c_void,
    pub api_version: u32,
    pub rest: [u32; 381],
}

/// `NV_ENC_CAPS_PARAM`.
#[repr(C)]
pub struct CapsParam {
    pub version: u32,
    pub caps_to_query: u32,
    pub rest: [u32; 62],
}

/// `NV_ENC_PRESET_CONFIG`.
#[repr(C)]
pub struct PresetConfig {
    pub version: u32,
    pub config: Config,
    pub rest: [u64; 192],
}

/// `NV_ENC_CONFIG`, with HEVC's of the codecs' settings.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Config {
    pub version: u32,
    pub profile: GUID,
    pub gop_length: u32,
    pub frame_interval_p: i32,
    pub mono_chrome_encoding: u32,
    pub frame_field_mode: u32,
    pub mv_precision: u32,
    pub rate: RateParams,
    pub hevc: ConfigHevc,
    pub rest: [u64; 232],
}

/// `NV_ENC_RC_PARAMS`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RateParams {
    pub version: u32,
    pub mode: u32,
    pub const_qp: [u32; 3],
    pub average_bitrate: u32,
    pub max_bitrate: u32,
    pub vbv_buffer_size: u32,
    pub vbv_initial_delay: u32,
    pub rest: [u32; 23],
}

/// `NV_ENC_CONFIG_HEVC`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ConfigHevc {
    pub level: u32,
    pub tier: u32,
    pub min_cu_size: u32,
    pub max_cu_size: u32,
    pub flags: u32,
    pub idr_period: u32,
    pub others: [u32; 10],
    pub vui: Vui,
    pub rest: [u64; 173],
}

/// `NV_ENC_CONFIG_HEVC_VUI_PARAMETERS`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Vui {
    pub overscan_info_present: u32,
    pub overscan_info: u32,
    pub video_signal_type_present: u32,
    pub video_format: u32,
    pub video_full_range: u32,
    pub colour_description_present: u32,
    pub colour_primaries: u32,
    pub transfer_characteristics: u32,
    pub colour_matrix: u32,
    pub rest: [u32; 19],
}

/// `NV_ENC_INITIALIZE_PARAMS`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct InitializeParams {
    pub version: u32,
    pub encode: GUID,
    pub preset: GUID,
    pub width: u32,
    pub height: u32,
    pub aspect_width: u32,
    pub aspect_height: u32,
    pub frame_rate_n: u32,
    pub frame_rate_d: u32,
    pub enable_encode_async: u32,
    pub enable_ptd: u32,
    pub flags: u32,
    pub private_data_size: u32,
    pub private_data: *mut c_void,
    pub config: *mut Config,
    pub max_width: u32,
    pub max_height: u32,
    pub max_me_hint_counts: [u32; 8],
    pub tuning_info: u32,
    pub rest: [u32; 417],
}

/// `NV_ENC_RECONFIGURE_PARAMS`.
#[repr(C)]
pub struct ReconfigureParams {
    pub version: u32,
    pub initialize: InitializeParams,
    pub flags: u32,
    pub reserved: u32,
}

/// `NV_ENC_CREATE_BITSTREAM_BUFFER`.
#[repr(C)]
pub struct CreateBitstreamBuffer {
    pub version: u32,
    pub size: u32,
    pub memory_heap: u32,
    pub reserved: u32,
    pub buffer: Handle,
    pub rest: [u64; 94],
}

/// `NV_ENC_REGISTER_RESOURCE`.
#[repr(C)]
pub struct RegisterResource {
    pub version: u32,
    pub resource_type: u32,
    pub width: u32,
    pub height: u32,
    pub pitch: u32,
    pub sub_resource_index: u32,
    pub resource: *mut c_void,
    pub registered: Handle,
    pub buffer_format: u32,
    pub buffer_usage: u32,
    pub rest: [u64; 186],
}

/// `NV_ENC_MAP_INPUT_RESOURCE`.
#[repr(C)]
pub struct MapInputResource {
    pub version: u32,
    pub sub_resource_index: u32,
    pub input_resource: *mut c_void,
    pub registered: Handle,
    pub mapped: Handle,
    pub buffer_format: u32,
    pub rest: [u32; 377],
}

/// `NV_ENC_PIC_PARAMS`.
#[repr(C)]
pub struct PicParams {
    pub version: u32,
    pub width: u32,
    pub height: u32,
    pub pitch: u32,
    pub flags: u32,
    pub frame_index: u32,
    pub time_stamp: u64,
    pub duration: u64,
    pub input: Handle,
    pub output: Handle,
    pub completion_event: *mut c_void,
    pub buffer_format: u32,
    pub picture_struct: u32,
    pub picture_type: u32,
    pub rest: [u64; 410],
}

/// `NV_ENC_LOCK_BITSTREAM`.
#[repr(C)]
pub struct LockBitstream {
    pub version: u32,
    pub flags: u32,
    pub output: Handle,
    pub slice_offsets: *mut u32,
    pub frame_index: u32,
    pub hardware_status: u32,
    pub slice_count: u32,
    pub size: u32,
    pub time_stamp: u64,
    pub duration: u64,
    pub data: *mut u8,
    pub rest: [u64; 185],
}

const _: () = {
    assert!(size_of::<FunctionList>() == 2552);
    assert!(size_of::<OpenSessionParams>() == 1552);
    assert!(size_of::<CapsParam>() == 256);
    assert!(size_of::<PresetConfig>() == 5128);
    assert!(size_of::<Config>() == 3584);
    assert!(size_of::<RateParams>() == 128);
    assert!(size_of::<ConfigHevc>() == 1560);
    assert!(size_of::<Vui>() == 112);
    assert!(size_of::<InitializeParams>() == 1808);
    assert!(size_of::<ReconfigureParams>() == 1824);
    assert!(size_of::<CreateBitstreamBuffer>() == 776);
    assert!(size_of::<RegisterResource>() == 1536);
    assert!(size_of::<MapInputResource>() == 1544);
    assert!(size_of::<PicParams>() == 3360);
    assert!(size_of::<LockBitstream>() == 1544);
};
