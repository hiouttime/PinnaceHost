//! An encoder's Annex B to the units a video packet carries (section 7), a keyframe's parameter sets first.

use pinnace_protocol::codec::VideoCodec;
use pinnace_protocol::video;

/// An encoded picture: its units, each after its u32 big-endian length, and whether it is a keyframe, which then
/// carries its parameter sets first.
pub struct Encoded {
    pub units: Vec<u8>,
    pub keyframe: bool,
}

impl Encoded {
    /// The `chroma_format_idc` an HEVC keyframe's SPS gives, 1 for 4:2:0 and 3 for 4:4:4.
    pub fn chroma_format(&self) -> Option<u32> {
        let units = video::units(&self.units)?;
        video::hevc_chroma_format(units.into_iter().find(|unit| unit_type(VideoCodec::Hevc, unit) == 33)?)
    }
}

/// Packs the pictures of one encoder.
pub struct Packer {
    codec: VideoCodec,
    /// The ones the encoder last wrote, packed, for a keyframe that comes without them.
    pub parameter_sets: Vec<u8>,
}

impl Packer {
    pub fn new(codec: VideoCodec) -> Self {
        Packer { codec, parameter_sets: Vec::new() }
    }

    /// Packs one picture, a keyframe when the encoder says so or a decoder can start from it. `None` when `annex_b`
    /// holds no picture.
    pub fn pack(&mut self, annex_b: &[u8], keyframe: bool) -> Option<Encoded> {
        let codec = self.codec;
        let packed = video::pack(codec, annex_b);
        let (mut sets, picture): (Vec<&[u8]>, Vec<&[u8]>) =
            video::units(&packed)?.into_iter().partition(|unit| is_parameter_set(codec, unit));
        if !sets.is_empty() {
            // VPS, SPS, PPS.
            sets.sort_by_key(|unit| unit_type(codec, unit));
            self.parameter_sets.clear();
            append(&mut self.parameter_sets, &sets);
        }
        if picture.is_empty() {
            return None;
        }
        // IDR (H.264); BLA, IDR or CRA (HEVC).
        let random_access = |unit: &&[u8]| {
            matches!((codec, unit_type(codec, unit)), (VideoCodec::H264, 5) | (VideoCodec::Hevc, 16..=21))
        };
        let keyframe = keyframe || picture.iter().any(random_access);
        let mut units = Vec::with_capacity(self.parameter_sets.len() + packed.len());
        if keyframe {
            units.extend_from_slice(&self.parameter_sets);
        }
        append(&mut units, &picture);
        Some(Encoded { units, keyframe })
    }
}

fn append(packed: &mut Vec<u8>, units: &[&[u8]]) {
    for unit in units {
        packed.extend_from_slice(&(unit.len() as u32).to_be_bytes());
        packed.extend_from_slice(unit);
    }
}

fn unit_type(codec: VideoCodec, unit: &[u8]) -> u8 {
    match codec {
        VideoCodec::Hevc => (unit[0] >> 1) & 0x3f,
        VideoCodec::H264 => unit[0] & 0x1f,
    }
}

/// VPS, SPS or PPS.
pub fn is_parameter_set(codec: VideoCodec, unit: &[u8]) -> bool {
    matches!((codec, unit_type(codec, unit)), (VideoCodec::H264, 7 | 8) | (VideoCodec::Hevc, 32..=34))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(codec: VideoCodec, encoded: &Encoded) -> Vec<u8> {
        video::units(&encoded.units).unwrap().iter().map(|unit| unit_type(codec, unit)).collect()
    }

    #[test]
    fn a_keyframe_gets_its_parameter_sets_first_even_when_the_encoder_left_them_out() {
        let mut packer = Packer::new(VideoCodec::H264);
        // AUD, SPS, PPS, IDR, as an encoder may write them: the AUD goes, the rest stays in order.
        let first = [0, 0, 0, 1, 0x09, 0xf0, 0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 2, 0, 0, 0, 1, 0x65, 3];
        let encoded = packer.pack(&first, false).unwrap();
        assert!(encoded.keyframe);
        assert_eq!(kinds(VideoCodec::H264, &encoded), [7, 8, 5]);
        // A later IDR alone comes with the ones written before.
        let encoded = packer.pack(&[0, 0, 0, 1, 0x65, 4], false).unwrap();
        assert_eq!(kinds(VideoCodec::H264, &encoded), [7, 8, 5]);
        // A P picture stays on its own.
        let encoded = packer.pack(&[0, 0, 1, 0x41, 5], false).unwrap();
        assert!(!encoded.keyframe);
        assert_eq!(kinds(VideoCodec::H264, &encoded), [1]);
    }

    #[test]
    fn parameter_sets_alone_are_kept_for_the_next_keyframe() {
        let mut packer = Packer::new(VideoCodec::H264);
        assert!(packer.pack(&[0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 2], false).is_none());
        assert_eq!(kinds(VideoCodec::H264, &packer.pack(&[0, 0, 1, 0x65, 4], false).unwrap()), [7, 8, 5]);
        assert!(packer.pack(&[], true).is_none());
    }

    #[test]
    fn hevc_parameter_sets_go_vps_sps_pps() {
        let mut packer = Packer::new(VideoCodec::Hevc);
        // SEI, SPS, VPS, PPS, IDR_W_RADL, out of order on purpose.
        let stream = [
            0, 0, 0, 1, 0x4e, 1, 9, 0, 0, 0, 1, 0x42, 1, 7, 0, 0, 0, 1, 0x40, 1, 6, 0, 0, 0, 1, 0x44, 1, 8, 0, 0, 0, 1,
            0x26, 1, 5,
        ];
        let encoded = packer.pack(&stream, false).unwrap();
        assert!(encoded.keyframe);
        assert_eq!(kinds(VideoCodec::Hevc, &encoded), [32, 33, 34, 39, 19]);
        // TRAIL_R is no keyframe.
        assert!(!packer.pack(&[0, 0, 1, 0x02, 1, 4], false).unwrap().keyframe);
    }
}
