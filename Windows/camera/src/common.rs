//! What the host (src/camera.rs) and the library Windows loads (lib.rs) agree on: a module of both.

use windows::core::GUID;

/// The library's class, by which Windows finds it.
pub const CLASS: GUID = GUID::from_u128(0x43a68d09_e0ec_494b_a2ec_8dc49aae5ab2);
/// Which the host writes the pictures into, whole NV12 ones back to back.
pub const PIPE: &str = r"\\.\pipe\PinnaceCamera";
pub const WIDTH: usize = 1280;
pub const HEIGHT: usize = 720;
pub const FPS: u32 = 30;

pub fn black() -> Vec<u8> {
    let mut picture = vec![16; WIDTH * HEIGHT * 3 / 2];
    picture[WIDTH * HEIGHT..].fill(128);
    picture
}
