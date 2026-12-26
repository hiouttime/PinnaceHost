//! Pictures for the phone: the encoder's Annex B access units split into the units the phone reads. Each unit is
//! length-prefixed, as the Windows host sends them (`encode::units` there reads them back).

use pinnace_protocol::codec::VideoCodec;

/// The access unit as length-prefixed units, without the access unit delimiters and filler the phone's decoder doesn't
/// read.
pub fn pack(codec: VideoCodec, annexb: &[u8]) -> Vec<u8> {
    nal_units(annexb)
        .into_iter()
        .filter(|unit| match codec {
            VideoCodec::H264 => !matches!(unit[0] & 0x1f, 9 | 12),
            VideoCodec::Hevc => !matches!((unit[0] >> 1) & 0x3f, 35 | 38),
        })
        .flat_map(|unit| (unit.len() as u32).to_be_bytes().into_iter().chain(unit.iter().copied()))
        .collect()
}

/// The units of an Annex B byte stream, without their start codes. A unit's trailing zero bytes belong to the next
/// start code (the four-byte form) or are filler, so they go.
fn nal_units(annexb: &[u8]) -> Vec<&[u8]> {
    let starts: Vec<usize> = (0..annexb.len().saturating_sub(2))
        .filter(|&i| annexb[i..i + 3] == [0, 0, 1])
        .map(|i| i + 3)
        .collect();
    starts
        .iter()
        .enumerate()
        .filter_map(|(n, &start)| {
            let end = starts.get(n + 1).map_or(annexb.len(), |next| next - 3);
            let unit = &annexb[start..end];
            let trimmed = unit.iter().rposition(|&byte| byte != 0).map_or(0, |last| last + 1);
            (trimmed > 0).then(|| &unit[..trimmed])
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_units_at_either_start_code() {
        let annexb = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3, 0, 0, 1, 0x65, 9];
        assert_eq!(nal_units(&annexb), vec![&[0x67, 1, 2][..], &[0x68, 3][..], &[0x65, 9][..]]);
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
}
