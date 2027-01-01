//! Pinnace's icon, the one the Mac app and the repository show (`.github/icon.png`, rendered from the Mac app's
//! `AppIcon.icon`), at whatever size the tray asks for, from the 256-pixel copy the build makes (`resources` in
//! build.rs).

use std::sync::OnceLock;

const ICON: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/icon.png"));

/// The icon as decoded: straight RGBA, `side` pixels square.
struct Decoded {
    side: usize,
    rgba: Vec<u8>,
}

fn decoded() -> &'static Decoded {
    static DECODED: OnceLock<Decoded> = OnceLock::new();
    DECODED.get_or_init(|| decode(ICON).expect("the icon built into the host is a square RGBA PNG"))
}

fn decode(bytes: &[u8]) -> Result<Decoded, png::DecodingError> {
    let mut decoder = png::Decoder::new(bytes);
    // 16 bits a channel down to 8, and any palette or grey out to RGBA.
    decoder.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);
    let mut reader = decoder.read_info()?;
    let mut buffer = vec![0; reader.output_buffer_size()];
    let frame = reader.next_frame(&mut buffer)?;
    buffer.truncate(frame.buffer_size());
    assert_eq!(frame.color_type, png::ColorType::Rgba);
    assert_eq!(frame.width, frame.height);
    Ok(Decoded { side: frame.width as usize, rgba: buffer })
}

/// The icon at `size` pixels square, as straight RGBA. Each pixel averages the part of the icon it covers, with the
/// colors weighed by their alpha, so the rounded corners come out clean at any size.
pub fn app_icon(size: u32) -> Vec<u8> {
    let icon = decoded();
    let size = size.max(1) as usize;
    let scale = icon.side as f32 / size as f32;
    // Each output column's (or row's) source pixels and how much of each it covers, the same both ways.
    let spans: Vec<Vec<(usize, f32)>> = (0..size)
        .map(|index| {
            let (start, end) = (index as f32 * scale, (index + 1) as f32 * scale);
            (start.floor() as usize..(end.ceil() as usize).min(icon.side))
                .map(|source| {
                    let covered = (end.min(source as f32 + 1.0) - start.max(source as f32)).max(0.0);
                    (source, covered)
                })
                .filter(|(_, covered)| *covered > 0.0)
                .collect()
        })
        .collect();
    let mut out = vec![0u8; size * size * 4];
    for (y, rows) in spans.iter().enumerate() {
        for (x, columns) in spans.iter().enumerate() {
            let mut sum = [0f32; 4];
            let mut area = 0f32;
            for &(sy, wy) in rows {
                for &(sx, wx) in columns {
                    let weight = wx * wy;
                    let pixel = &icon.rgba[(sy * icon.side + sx) * 4..][..4];
                    let alpha = pixel[3] as f32 / 255.0;
                    for channel in 0..3 {
                        sum[channel] += pixel[channel] as f32 * alpha * weight;
                    }
                    sum[3] += alpha * weight;
                    area += weight;
                }
            }
            let target = &mut out[(y * size + x) * 4..][..4];
            if sum[3] > 0.0 {
                for channel in 0..3 {
                    target[channel] = (sum[channel] / sum[3]).round().clamp(0.0, 255.0) as u8;
                }
            }
            target[3] = (sum[3] / area * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(rgba: &[u8], size: usize, x: usize, y: usize) -> [u8; 4] {
        rgba[(y * size + x) * 4..][..4].try_into().unwrap()
    }

    #[test]
    fn the_icon_is_the_dark_square_with_the_white_sail() {
        for size in [16, 24, 32, 64, 128] {
            let icon = app_icon(size);
            let size = size as usize;
            assert_eq!(icon.len(), size * size * 4);
            assert!(pixel(&icon, size, 0, 0)[3] < 128, "the rounded corner is clear at {size}");
            let edge = pixel(&icon, size, size / 2, size / 16 + 1);
            assert!(edge[3] > 200 && edge[0] < 60, "the square is dark at {size}: {edge:?}");
        }
        // The big sail, white, left of the middle.
        let icon = app_icon(128);
        let sail = pixel(&icon, 128, 50, 70);
        assert!(sail[0] > 200 && sail[1] > 200 && sail[2] > 200, "{sail:?}");
    }
}
