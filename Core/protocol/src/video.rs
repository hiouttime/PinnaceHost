//! Shared video packet validation, NAL framing, sequence-gap and keyframe gating, and SPS geometry parsing.

use crate::codec::messages::VideoCodec;
use crate::codec::payloads::{VIDEO_HEADER_LEN, VideoHeader};

/// Whether `bytes` holds one or more length-prefixed NAL units (`[u32 BE length][unit]...`), none empty, filling it
/// exactly.
pub fn units_fill(mut bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    while !bytes.is_empty() {
        let Some((length, rest)) = bytes.split_first_chunk::<4>() else {
            return false;
        };
        let length = u32::from_be_bytes(*length) as usize;
        if length == 0 || length > rest.len() {
            return false;
        }
        bytes = &rest[length..];
    }
    true
}

/// Splits length-prefixed NAL units without copying; `None` unless one or more non-empty units fill `bytes` exactly.
pub fn units(mut bytes: &[u8]) -> Option<Vec<&[u8]>> {
    if bytes.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    while !bytes.is_empty() {
        let (length, rest) = bytes.split_first_chunk::<4>()?;
        let length = u32::from_be_bytes(*length) as usize;
        if length == 0 || length > rest.len() {
            return None;
        }
        out.push(&rest[..length]);
        bytes = &rest[length..];
    }
    Some(out)
}

/// Units as an Annex B stream, each after a start code.
pub fn annex_b<'a>(units: impl IntoIterator<Item = &'a [u8]>) -> Vec<u8> {
    units.into_iter().flat_map(|unit| [&[0, 0, 0, 1], unit].concat()).collect()
}

/// An encoder's Annex B access unit as length-prefixed units in a single pre-sized buffer, without the access unit
/// delimiters and filler a decoder doesn't read.
pub fn pack(codec: VideoCodec, annexb: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(annexb.len() + 16);
    let mut cursor = match next_start_code(annexb, 0) {
        Some(start) => start + 3,
        None => return out,
    };
    while cursor <= annexb.len() {
        let next = next_start_code(annexb, cursor);
        let end = next.unwrap_or(annexb.len());
        let raw = &annexb[cursor..end];
        let trimmed = raw.iter().rposition(|&byte| byte != 0).map_or(0, |last| last + 1);
        if trimmed > 0 {
            let unit = &raw[..trimmed];
            let keep = match codec {
                VideoCodec::H264 => !matches!(unit[0] & 0x1f, 9 | 12),
                VideoCodec::Hevc => !matches!((unit[0] >> 1) & 0x3f, 35 | 38),
            };
            if keep {
                out.extend_from_slice(&(unit.len() as u32).to_be_bytes());
                out.extend_from_slice(unit);
            }
        }
        match next {
            Some(pos) => cursor = pos + 3,
            None => break,
        }
    }
    out
}

/// Index of the next `00 00 01` three-byte start code suffix at or after `from`. A four-byte `00 00 00 01` start code
/// leaves its leading zero byte to be stripped with the preceding unit's trailing zeros.
fn next_start_code(bytes: &[u8], mut from: usize) -> Option<usize> {
    let limit = bytes.len().saturating_sub(2);
    while from < limit {
        let at = from + bytes[from..limit].iter().position(|&b| b == 1)?;
        if at >= 2 && bytes[at - 2] == 0 && bytes[at - 1] == 0 {
            return Some(at - 2);
        }
        from = at + 1;
    }
    None
}

/// What [`VideoStream::accept`] makes of an incoming video packet.
#[derive(Debug, PartialEq, Eq)]
pub enum Step<'a> {
    /// Header flags or NAL lengths are invalid.
    Malformed,
    /// Cannot be decoded until a keyframe arrives; the caller should request one.
    NeedKeyframe,
    /// Carried parameter sets without picture slices.
    ParameterSets { format_changed: bool },
    /// Ready for the platform decoder; call [`VideoStream::mark_decoded`] once the decoder takes it.
    Frame {
        header: VideoHeader,
        pictures: Vec<&'a [u8]>,
        format_changed: bool,
    },
}

/// Tracks sequence continuity, parameter sets, and keyframe recovery ahead of a platform hardware decoder.
///
/// `waits_for_keyframe` starts `true`, returns to `true` on any [`Self::require_keyframe`], codec switch, or
/// non-keyframe sequence gap, and only clears when [`Self::mark_decoded`] confirms the hardware decoder accepted a
/// picture.
pub struct VideoStream {
    codec: VideoCodec,
    /// `[vps, sps, pps]` for HEVC; `[sps, pps, []]` for H.264.
    parameter_sets: [Vec<u8>; 3],
    next_sequence: Option<u32>,
    waits_for_keyframe: bool,
}

impl VideoStream {
    pub fn new(codec: VideoCodec) -> Self {
        Self {
            codec,
            parameter_sets: Default::default(),
            next_sequence: None,
            waits_for_keyframe: true,
        }
    }

    pub fn codec(&self) -> VideoCodec {
        self.codec
    }

    /// Switches codecs; returns `true` when the codec changed and any active hardware decoder must be dropped.
    pub fn set_codec(&mut self, codec: VideoCodec) -> bool {
        if self.codec == codec {
            return false;
        }
        self.codec = codec;
        self.parameter_sets = Default::default();
        self.next_sequence = None;
        self.waits_for_keyframe = true;
        true
    }

    /// Marks the stream as needing a keyframe before any further P-frames can be decoded.
    pub fn require_keyframe(&mut self) {
        self.waits_for_keyframe = true;
    }

    pub fn needs_keyframe(&self) -> bool {
        self.waits_for_keyframe
    }

    /// Confirms the platform decoder accepted the last [`Step::Frame`].
    pub fn mark_decoded(&mut self) {
        self.waits_for_keyframe = false;
    }

    pub fn parameter_sets(&self) -> &[Vec<u8>; 3] {
        &self.parameter_sets
    }

    pub fn has_parameter_sets(&self) -> bool {
        let [first, second, third] = &self.parameter_sets;
        match self.codec {
            VideoCodec::Hevc => !first.is_empty() && !second.is_empty() && !third.is_empty(),
            VideoCodec::H264 => !first.is_empty() && !second.is_empty(),
        }
    }

    /// Picture dimensions declared by the current SPS (`(width, height)`), for configuring decoders that require a size
    /// upfront.
    pub fn coded_size(&self) -> Option<(u32, u32)> {
        match self.codec {
            VideoCodec::Hevc => hevc_coded_size(&self.parameter_sets[1]),
            VideoCodec::H264 => h264_coded_size(&self.parameter_sets[0]),
        }
    }

    /// Validates `payload`, updates parameter sets and sequence state, and returns the picture slices when the frame
    /// can be decoded.
    pub fn accept<'a>(&mut self, payload: &'a [u8]) -> Step<'a> {
        let Some(header) = payload.get(..VIDEO_HEADER_LEN).and_then(VideoHeader::decode) else {
            return Step::Malformed;
        };
        let Some(all_units) = units(&payload[VIDEO_HEADER_LEN..]) else {
            return Step::Malformed;
        };
        let gap = self.next_sequence.is_some_and(|expected| header.sequence != expected);
        self.next_sequence = Some(header.sequence.wrapping_add(1));
        if gap && !header.keyframe {
            self.waits_for_keyframe = true;
        }
        if !header.keyframe && self.waits_for_keyframe {
            return Step::NeedKeyframe;
        }
        let mut format_changed = false;
        let pictures: Vec<&'a [u8]> = match self.codec {
            VideoCodec::Hevc => {
                for &unit in &all_units {
                    let kind = (unit[0] >> 1) & 0x3F;
                    if (32..=34).contains(&kind) {
                        let slot = usize::from(kind - 32);
                        if self.parameter_sets[slot] != unit {
                            self.parameter_sets[slot] = unit.to_vec();
                            format_changed = true;
                        }
                    }
                }
                all_units.into_iter().filter(|unit| (unit[0] >> 1) & 0x3F < 32).collect()
            }
            VideoCodec::H264 => {
                for &unit in &all_units {
                    let kind = unit[0] & 0x1F;
                    if kind == 7 || kind == 8 {
                        let slot = usize::from(kind - 7);
                        if self.parameter_sets[slot] != unit {
                            self.parameter_sets[slot] = unit.to_vec();
                            format_changed = true;
                        }
                    }
                }
                all_units.into_iter().filter(|unit| (1..=5).contains(&(unit[0] & 0x1F))).collect()
            }
        };
        if pictures.is_empty() {
            return if self.waits_for_keyframe {
                Step::NeedKeyframe
            } else {
                Step::ParameterSets { format_changed }
            };
        }
        if !self.has_parameter_sets() {
            self.waits_for_keyframe = true;
            return Step::NeedKeyframe;
        }
        Step::Frame { header, pictures, format_changed }
    }
}

/// The picture size an HEVC SPS gives (`pic_width_in_luma_samples`, `pic_height_in_luma_samples`).
pub fn hevc_coded_size(sps: &[u8]) -> Option<(u32, u32)> {
    let rbsp = unescape_rbsp(sps.get(2..)?);
    let mut bits = Bits { bytes: &rbsp, at: 0 };
    if read_hevc_chroma_format(&mut bits)? == 3 {
        bits.skip(1)?;
    }
    let (width, height) = (bits.exp_golomb()?, bits.exp_golomb()?);
    (width > 0 && height > 0).then_some((width, height))
}

/// The `chroma_format_idc` an HEVC SPS gives: 1 for 4:2:0, 3 for 4:4:4.
pub fn hevc_chroma_format(sps: &[u8]) -> Option<u32> {
    read_hevc_chroma_format(&mut Bits { bytes: &unescape_rbsp(sps.get(2..)?), at: 0 })
}

/// Reads an HEVC SPS from its start through its `chroma_format_idc`.
fn read_hevc_chroma_format(bits: &mut Bits) -> Option<u32> {
    bits.skip(4)?;
    let sub_layers = bits.read(3)? as usize;
    bits.skip(1)?;
    bits.skip(88 + 8)?;
    let mut present = Vec::with_capacity(sub_layers);
    for _ in 0..sub_layers {
        present.push((bits.read(1)? == 1, bits.read(1)? == 1));
    }
    if sub_layers > 0 {
        bits.skip(2 * (8 - sub_layers))?;
    }
    for (profile, level) in present {
        bits.skip(if profile { 88 } else { 0 } + if level { 8 } else { 0 })?;
    }
    bits.exp_golomb()?;
    bits.exp_golomb()
}

/// The picture size an H.264 SPS gives, accounting for frame cropping.
pub fn h264_coded_size(sps: &[u8]) -> Option<(u32, u32)> {
    let rbsp = unescape_rbsp(sps.get(1..)?);
    let mut bits = Bits { bytes: &rbsp, at: 0 };
    let profile = bits.read(8)?;
    bits.skip(16)?;
    bits.exp_golomb()?;
    let mut chroma = 1u32;
    if [100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135].contains(&profile) {
        chroma = bits.exp_golomb()?;
        if chroma == 3 {
            bits.skip(1)?;
        }
        bits.exp_golomb()?;
        bits.exp_golomb()?;
        bits.skip(1)?;
        if bits.read(1)? == 1 {
            let lists = if chroma != 3 { 8 } else { 12 };
            for index in 0..lists {
                if bits.read(1)? == 1 {
                    let size = if index < 6 { 16 } else { 64 };
                    let (mut last, mut next) = (8i32, 8i32);
                    for _ in 0..size {
                        if next != 0 {
                            next = (last + bits.signed_exp_golomb()? + 256) % 256;
                        }
                        last = if next == 0 { last } else { next };
                    }
                }
            }
        }
    }
    bits.exp_golomb()?;
    match bits.exp_golomb()? {
        0 => {
            bits.exp_golomb()?;
        }
        1 => {
            bits.skip(1)?;
            bits.signed_exp_golomb()?;
            bits.signed_exp_golomb()?;
            for _ in 0..bits.exp_golomb()? {
                bits.signed_exp_golomb()?;
            }
        }
        _ => {}
    }
    bits.exp_golomb()?;
    bits.skip(1)?;
    let width_mbs = bits.exp_golomb()? + 1;
    let height_units = bits.exp_golomb()? + 1;
    let frame_mbs_only = bits.read(1)?;
    if frame_mbs_only == 0 {
        bits.skip(1)?;
    }
    bits.skip(1)?;
    let (mut width, mut height) = (width_mbs * 16, height_units * 16 * (2 - frame_mbs_only));
    if bits.read(1)? == 1 {
        let (left, right) = (bits.exp_golomb()?, bits.exp_golomb()?);
        let (top, bottom) = (bits.exp_golomb()?, bits.exp_golomb()?);
        let (unit_x, unit_y) = match chroma {
            0 => (1, 2 - frame_mbs_only),
            1 => (2, 2 * (2 - frame_mbs_only)),
            2 => (2, 2 - frame_mbs_only),
            _ => (1, 2 - frame_mbs_only),
        };
        width = width.saturating_sub((left + right) * unit_x);
        height = height.saturating_sub((top + bottom) * unit_y);
    }
    (width > 0 && height > 0).then_some((width, height))
}

fn unescape_rbsp(bytes: &[u8]) -> Vec<u8> {
    let mut rbsp = Vec::with_capacity(bytes.len());
    let mut zeros = 0;
    for &byte in bytes {
        if zeros >= 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        rbsp.push(byte);
    }
    rbsp
}

struct Bits<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn read(&mut self, count: usize) -> Option<u32> {
        (0..count).try_fold(0u32, |value, _| {
            let bit = (self.bytes.get(self.at / 8)? >> (7 - self.at % 8)) & 1;
            self.at += 1;
            Some(value << 1 | u32::from(bit))
        })
    }

    fn skip(&mut self, count: usize) -> Option<()> {
        (self.at + count <= self.bytes.len() * 8).then(|| self.at += count)
    }

    fn exp_golomb(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.read(1)? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some((1 << zeros) - 1 + self.read(zeros)?)
    }

    fn signed_exp_golomb(&mut self) -> Option<i32> {
        let code = self.exp_golomb()? as i32;
        Some(if code & 1 == 1 { (code + 1) / 2 } else { -(code / 2) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEVC_SPS_1080P: [u8; 42] = [
        0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x78,
        0xA0, 0x03, 0xC0, 0x80, 0x10, 0xE5, 0x96, 0x66, 0x69, 0x24, 0xCA, 0xE0, 0x10, 0x00, 0x00, 0x03, 0x00, 0x10,
        0x00, 0x00, 0x03, 0x01, 0xE0, 0x80,
    ];

    fn packet(keyframe: bool, sequence: u32, units: &[&[u8]]) -> Vec<u8> {
        let mut out = VideoHeader { keyframe, sequence, sent_at: 42 }.encode();
        for unit in units {
            out.extend_from_slice(&(unit.len() as u32).to_be_bytes());
            out.extend_from_slice(unit);
        }
        out
    }

    #[test]
    fn reads_the_size_of_a_1080p_sps() {
        assert_eq!(hevc_coded_size(&HEVC_SPS_1080p()), Some((1920, 1080)));
    }

    fn HEVC_SPS_1080p() -> [u8; 42] {
        HEVC_SPS_1080P
    }

    #[test]
    fn an_hevc_sps_tells_its_chroma() {
        assert_eq!(hevc_chroma_format(&HEVC_SPS_1080P), Some(1));
        // The last byte's bits are the SPS's number, 0, and the format, 3: `1 00100`.
        let full = [0x42, 1, 1, 4, 8, 0, 0, 3, 0, 0x9e, 0x28, 0, 0, 3, 0, 0, 0x78, 0b1001_0000];
        assert_eq!(hevc_chroma_format(&full), Some(3));
        assert_eq!(hevc_chroma_format(&full[..17]), None);
    }

    #[test]
    fn units_must_fill_the_data_exactly() {
        assert!(units_fill(&[0, 0, 0, 2, 1, 2]));
        assert_eq!(units(&[0, 0, 0, 2, 0x40, 0x01, 0, 0, 0, 1, 0x26]), Some(vec![&[0x40, 0x01][..], &[0x26][..]]));
        assert!(!units_fill(&[]));
        assert!(!units_fill(&[0, 0, 0, 0]));
        assert!(!units_fill(&[0, 0, 0, 3, 1, 2]));
        assert!(!units_fill(&[0, 0, 0, 1, 9, 0]));
        assert_eq!(units(&[0, 0, 1]), None);
    }

    #[test]
    fn splits_units_at_either_start_code() {
        let annexb = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3, 0, 0, 1, 0x65, 9];
        assert_eq!(pack(VideoCodec::H264, &annexb), [0, 0, 0, 3, 0x67, 1, 2, 0, 0, 0, 2, 0x68, 3, 0, 0, 0, 2, 0x65, 9]);
    }

    #[test]
    fn packs_without_delimiters_or_trailing_zeros() {
        let annexb = [0, 0, 0, 1, 0x09, 0xf0, 0, 0, 0, 1, 0x65, 7, 0, 0];
        assert_eq!(pack(VideoCodec::H264, &annexb), [0, 0, 0, 2, 0x65, 7]);
    }

    #[test]
    fn packs_hevc_without_its_delimiters_or_filler() {
        // AUD (35), VPS (32), filler data (38), IDR_W_RADL (19): HEVC's type sits in bits 1–6 of the first byte.
        let annexb = [0, 0, 0, 1, 0x46, 1, 0x50, 0, 0, 1, 0x40, 1, 0, 0, 1, 0x4c, 1, 0xff, 0, 0, 1, 0x26, 1, 9];
        assert_eq!(pack(VideoCodec::Hevc, &annexb), [0, 0, 0, 2, 0x40, 1, 0, 0, 0, 3, 0x26, 1, 9]);
    }

    #[test]
    fn stream_keeps_asking_for_keyframe_until_decoded_and_recovers_after_gaps() {
        let mut stream = VideoStream::new(VideoCodec::Hevc);
        let vps = [0x40, 0x01, 0x0C];
        let pps = [0x44, 0x01, 0xC1];
        let idr = [0x26, 0x01, 0xAF];
        let trail = [0x02, 0x01, 0xD0];

        // Non-keyframes before the first keyframe report NeedKeyframe every time so lost requests retry.
        assert_eq!(stream.accept(&packet(false, 0, &[&trail])), Step::NeedKeyframe);
        assert_eq!(stream.accept(&packet(false, 1, &[&trail])), Step::NeedKeyframe);

        // Keyframe arrives, parameter sets are stored, but until `mark_decoded` runs (e.g. no surface yet), P-frames
        // still report NeedKeyframe.
        let kf = packet(true, 2, &[&vps, &HEVC_SPS_1080P, &pps, &idr]);
        assert!(matches!(stream.accept(&kf), Step::Frame { format_changed: true, .. }));
        assert!(stream.needs_keyframe());
        assert_eq!(stream.coded_size(), Some((1920, 1080)));
        assert_eq!(stream.accept(&packet(false, 3, &[&trail])), Step::NeedKeyframe);

        // Once a keyframe is decoded, consecutive P-frames pass without format changes.
        let kf2 = packet(true, 4, &[&vps, &HEVC_SPS_1080P, &pps, &idr]);
        assert!(matches!(stream.accept(&kf2), Step::Frame { format_changed: false, .. }));
        stream.mark_decoded();
        assert!(!stream.needs_keyframe());
        assert!(matches!(stream.accept(&packet(false, 5, &[&trail])), Step::Frame { format_changed: false, .. }));

        // A sequence gap on a P-frame (dropped packet / queue trim) immediately gates on a keyframe again.
        assert_eq!(stream.accept(&packet(false, 7, &[&trail])), Step::NeedKeyframe);
        assert!(stream.needs_keyframe());
        assert_eq!(stream.accept(&packet(false, 8, &[&trail])), Step::NeedKeyframe);
    }
}
