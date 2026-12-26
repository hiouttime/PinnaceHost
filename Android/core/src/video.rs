//! Pictures for the phone: the encoder's Annex B access units split into the units the phone reads. Each unit is
//! length-prefixed, as the Windows host sends them (`encode::units` there reads them back).

use pinnace_protocol::codec::VideoCodec;

/// The access unit as length-prefixed units in a single pre-sized buffer, without the access unit delimiters and
/// filler the phone's decoder doesn't read.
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
        let Some(rel) = bytes[from..limit].iter().position(|&b| b == 1) else { return None };
        let at = from + rel;
        if at >= 2 && bytes[at - 2] == 0 && bytes[at - 1] == 0 {
            return Some(at - 2);
        }
        from = at + 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
