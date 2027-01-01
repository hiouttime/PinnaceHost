//! The PC's screen: which monitor a session shows (its stage), and its pictures through DXGI Desktop Duplication,
//! which hands over each new picture the compositor made, and nothing while the screen stands still. The pictures leave
//! the pointer out; its shape comes with the frame it changed in, for the phone to draw (`Blob.cursor`).

use pinnace_protocol::codec::{DisplaySize, Integer};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_FLAG, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, D3D11CreateDevice,
    ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_NOT_FOUND, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_POINTER_SHAPE_INFO, DXGI_OUTDUPL_POINTER_SHAPE_TYPE,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME, DXGI_OUTPUT_DESC, IDXGIAdapter1,
    IDXGIFactory1, IDXGIOutput, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::core::Interface;

/// The monitor a session shows, in virtual-desktop pixels, and how many pixels a point is on it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stage {
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
    /// Its scaling in Settings › Display: 1.0 at 100 %, 1.5 at 150 %.
    pub scale: f64,
}

impl Stage {
    /// The stage's size in points, as `sessionReady` says it.
    pub fn points(&self) -> DisplaySize {
        DisplaySize {
            width: Integer((f64::from(self.width) / self.scale).round() as i64),
            height: Integer((f64::from(self.height) / self.scale).round() as i64),
        }
    }
}

/// Every output attached to the desktop, with its adapter.
fn outputs() -> windows::core::Result<Vec<(IDXGIAdapter1, IDXGIOutput, DXGI_OUTPUT_DESC)>> {
    // SAFETY: plain COM calls; every interface returned is owned and released on drop.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut found = Vec::new();
        for adapter_index in 0.. {
            let adapter = match factory.EnumAdapters1(adapter_index) {
                Ok(adapter) => adapter,
                Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(error) => return Err(error),
            };
            for output_index in 0.. {
                let output = match adapter.EnumOutputs(output_index) {
                    Ok(output) => output,
                    Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
                    Err(error) => return Err(error),
                };
                let description = output.GetDesc()?;
                if description.AttachedToDesktop.as_bool() {
                    found.push((adapter.clone(), output, description));
                }
            }
        }
        Ok(found)
    }
}

fn stage_of(description: &DXGI_OUTPUT_DESC) -> Stage {
    let rect = description.DesktopCoordinates;
    let (mut dpi_x, mut dpi_y) = (96u32, 96u32);
    // SAFETY: the monitor handle came from DXGI just now.
    let scale = match unsafe { GetDpiForMonitor(description.Monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) } {
        Ok(()) => f64::from(dpi_x.max(96)) / 96.0,
        Err(_) => 1.0,
    };
    Stage {
        left: rect.left,
        top: rect.top,
        width: (rect.right - rect.left).max(2) as u32,
        height: (rect.bottom - rect.top).max(2) as u32,
        scale,
    }
}

/// The primary monitor, which has the desktop's origin at its top-left.
pub fn primary_stage() -> anyhow::Result<Stage> {
    let outputs = outputs()?;
    let primary = outputs
        .iter()
        .find(|(_, _, description)| description.DesktopCoordinates.left == 0 && description.DesktopCoordinates.top == 0)
        .or(outputs.first())
        .ok_or_else(|| anyhow::anyhow!("no monitor is attached to the desktop"))?;
    Ok(stage_of(&primary.2))
}

/// Every monitor on the desktop, by GDI name, such as `\\.\DISPLAY5`.
pub fn stages() -> Vec<(String, Stage)> {
    let named = |(_, _, description): (IDXGIAdapter1, IDXGIOutput, DXGI_OUTPUT_DESC)| {
        let units = &description.DeviceName;
        let end = units.iter().position(|&unit| unit == 0).unwrap_or(units.len());
        (String::from_utf16_lossy(&units[..end]), stage_of(&description))
    };
    outputs().unwrap_or_default().into_iter().map(named).collect()
}

/// The monitor whose GDI name is `name`, once it is on the desktop.
pub fn stage_named(name: &str) -> Option<Stage> {
    stages().into_iter().find_map(|(found, stage)| found.eq_ignore_ascii_case(name).then_some(stage))
}

/// The monitor at `stage`, with the GPU that drives it. By its size too: while the primary monitor changes, another one
/// may be where it was.
pub fn output_at(stage: Stage) -> anyhow::Result<(IDXGIAdapter1, IDXGIOutput)> {
    outputs()?
        .into_iter()
        .find(|(_, _, description)| Stage { scale: stage.scale, ..stage_of(description) } == stage)
        .map(|(adapter, output, _)| (adapter, output))
        .ok_or_else(|| anyhow::anyhow!("the session's monitor is gone"))
}

/// A Direct3D device on `adapter`, with what `flags` ask beyond BGRA.
pub fn device_on(adapter: &IDXGIAdapter1, flags: D3D11_CREATE_DEVICE_FLAG) -> anyhow::Result<ID3D11Device> {
    let mut device = None;
    // SAFETY: a COM call with an out-parameter that lives for it.
    unsafe {
        D3D11CreateDevice(
            adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | flags,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )?;
    }
    device.ok_or_else(|| anyhow::anyhow!("no Direct3D device"))
}

/// A picture the compositor made, on the GPU, for as long as the duplication holds its frame.
pub struct Captured<'a> {
    pub texture: &'a ID3D11Texture2D,
    pub width: usize,
    pub height: usize,
    duplicator: &'a mut Duplicator,
}

/// A picture mapped for reading: BGRA rows `pitch` bytes apart.
pub struct Picture<'a> {
    pub bgra: &'a [u8],
    pub pitch: usize,
    pub width: usize,
    pub height: usize,
}

/// The pictures of one monitor.
pub struct Duplicator {
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    readback: Readback,
    /// Pixels a point on the stage: the pointer's shape is drawn at this size.
    scale: f64,
    /// The pointer's shape since it was last taken, as `Blob.cursor` carries it.
    pub pointer: Option<Vec<u8>>,
}

pub enum Next<'a> {
    /// A new picture.
    Picture(Captured<'a>),
    /// Nothing changed on screen in the time given.
    Unchanged,
}

impl Duplicator {
    /// Starts duplicating the monitor at `stage`, on `device` when its pictures stay on that. Fails while the secure
    /// desktop shows (UAC, the lock screen), which no app may capture.
    pub fn new(stage: Stage, device: Option<&ID3D11Device>) -> anyhow::Result<Self> {
        let (adapter, output) = output_at(stage)?;
        let device = match device {
            Some(device) => device.clone(),
            None => device_on(&adapter, D3D11_CREATE_DEVICE_FLAG(0))?,
        };
        // SAFETY: COM calls on live interfaces.
        let (context, duplication) =
            unsafe { (device.GetImmediateContext()?, output.cast::<IDXGIOutput1>()?.DuplicateOutput(&device)?) };
        Ok(Duplicator { context, duplication, readback: Readback::default(), scale: stage.scale, pointer: None })
    }

    /// Waits up to `timeout_ms` for the next picture and hands it to `use_picture` while its frame is held. A lost
    /// duplication, as when the mode changes or the secure desktop shows, is an error: make a new `Duplicator`.
    pub fn next<R>(
        &mut self,
        timeout_ms: u32,
        use_picture: impl FnOnce(Next<'_>) -> anyhow::Result<R>,
    ) -> anyhow::Result<R> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        // SAFETY: out-parameters live for the call.
        match unsafe { self.duplication.AcquireNextFrame(timeout_ms, &mut info, &mut resource) } {
            Ok(()) => {}
            Err(error) if error.code() == DXGI_ERROR_WAIT_TIMEOUT => return use_picture(Next::Unchanged),
            Err(error) if error.code() == DXGI_ERROR_ACCESS_LOST => anyhow::bail!("the duplication was lost"),
            Err(error) => return Err(error.into()),
        }
        // A new shape is read while its frame is held, and only then.
        if info.PointerShapeBufferSize > 0 {
            let mut shape = vec![0u8; info.PointerShapeBufferSize as usize];
            let (mut needed, mut shape_info) = (0, DXGI_OUTDUPL_POINTER_SHAPE_INFO::default());
            // SAFETY: the buffer is the size the frame gave, and the frame is held until below.
            let read = unsafe {
                self.duplication.GetFramePointerShape(
                    shape.len() as u32,
                    shape.as_mut_ptr().cast(),
                    &mut needed,
                    &mut shape_info,
                )
            };
            match read {
                Ok(()) => self.pointer = pointer_png(&shape, &shape_info, self.scale),
                Err(error) => log::warn!("The pointer's shape can't be read: {error}"),
            }
        }
        let result = self.hand_over(info, resource, use_picture);
        // SAFETY: a frame was acquired above.
        unsafe {
            let _ = self.duplication.ReleaseFrame();
        }
        result
    }

    fn hand_over<R>(
        &mut self,
        info: DXGI_OUTDUPL_FRAME_INFO,
        resource: Option<IDXGIResource>,
        use_picture: impl FnOnce(Next<'_>) -> anyhow::Result<R>,
    ) -> anyhow::Result<R> {
        // Nothing was presented: only the pointer moved, or this is the frame a duplication starts with, whose texture
        // is empty (black) until something on screen changes. A still screen's picture comes from `preview::grab`.
        if info.LastPresentTime == 0 {
            return use_picture(Next::Unchanged);
        }
        let texture: ID3D11Texture2D = resource.ok_or_else(|| anyhow::anyhow!("a frame without a picture"))?.cast()?;
        let mut description = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: a COM call on a live interface.
        unsafe { texture.GetDesc(&mut description) };
        if description.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            anyhow::bail!("the desktop is in {:?}, not 8-bit BGRA", description.Format);
        }
        use_picture(Next::Picture(Captured {
            texture: &texture,
            width: description.Width as usize,
            height: description.Height as usize,
            duplicator: self,
        }))
    }
}

impl Captured<'_> {
    /// Hands the picture to `use_picture` while it is mapped: where it is when that is in memory, as where the CPU draws
    /// the screen for want of a GPU, and copied there first when it isn't.
    pub fn read<R>(self, use_picture: impl FnOnce(Picture<'_>) -> R) -> anyhow::Result<R> {
        let Captured { texture, width, height, duplicator } = self;
        let use_rows = |bgra: &[u8], pitch| use_picture(Picture { bgra, pitch, width, height });
        // SAFETY: the frame is held for as long as `self` is, and its memory is read only until it is unmapped.
        unsafe {
            let Ok(mapped) = duplicator.duplication.MapDesktopSurface() else {
                return duplicator.readback.read(&duplicator.context, texture, use_rows);
            };
            let pitch = mapped.Pitch as usize;
            let result = use_rows(std::slice::from_raw_parts(mapped.pBits, pitch * height), pitch);
            duplicator.duplication.UnMapDesktopSurface()?;
            Ok(result)
        }
    }
}

/// Brings a GPU's textures to memory, through one it keeps for that while they stay alike.
#[derive(Default)]
pub struct Readback(Option<(ID3D11Texture2D, D3D11_TEXTURE2D_DESC)>);

impl Readback {
    /// Hands `texture`, in BGRA or NV12, to `use_rows` while it is mapped: its rows, and how many bytes they are apart.
    pub fn read<R>(
        &mut self,
        context: &ID3D11DeviceContext,
        texture: &ID3D11Texture2D,
        use_rows: impl FnOnce(&[u8], usize) -> R,
    ) -> anyhow::Result<R> {
        // SAFETY: COM calls on live interfaces; the mapped memory is read only between Map and Unmap.
        unsafe {
            let mut wanted = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut wanted);
            wanted.Usage = D3D11_USAGE_STAGING;
            wanted.BindFlags = 0;
            wanted.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            wanted.MiscFlags = 0;
            if self.0.as_ref().is_none_or(|(_, made)| *made != wanted) {
                let mut made = None;
                context.GetDevice()?.CreateTexture2D(&wanted, None, Some(&mut made))?;
                self.0 = made.map(|made| (made, wanted));
            }
            let (staging, _) = self.0.as_ref().ok_or_else(|| anyhow::anyhow!("no staging texture"))?;
            context.CopyResource(staging, texture);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let (pitch, height) = (mapped.RowPitch as usize, wanted.Height as usize);
            // NV12 has half as many rows of chroma after its luma.
            let rows = if wanted.Format == DXGI_FORMAT_NV12 { height * 3 / 2 } else { height };
            let result = use_rows(std::slice::from_raw_parts(mapped.pData as *const u8, pitch * rows), pitch);
            context.Unmap(staging, 0);
            Ok(result)
        }
    }
}

/// The pointer as `Blob.cursor` carries it: PNG at two pixels a point, its hot spot in the middle. Windows draws it in
/// the monitor's pixels, `scale` of them a point, so it is scaled to two a point by the nearest pixel. Pixels that invert
/// the screen under them, as the text beam's do, are drawn black and ringed in white, to show on any background.
fn pointer_png(shape: &[u8], info: &DXGI_OUTDUPL_POINTER_SHAPE_INFO, scale: f64) -> Option<Vec<u8>> {
    let kind = DXGI_OUTDUPL_POINTER_SHAPE_TYPE(info.Type as i32);
    let monochrome = kind == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME;
    let (width, pitch) = (info.Width as usize, info.Pitch as usize);
    // A monochrome shape is its AND mask above its XOR mask, a bit a pixel.
    let height = if monochrome { info.Height as usize / 2 } else { info.Height as usize };
    let row = if monochrome { width.div_ceil(8) } else { width * 4 };
    if width == 0 || height == 0 || pitch < row || shape.len() < pitch * info.Height as usize {
        return None;
    }
    // Each pixel in straight RGBA, `None` where it inverts the screen.
    let pixels: Vec<Option<[u8; 4]>> = (0..height)
        .flat_map(|y| (0..width).map(move |x| (x, y)))
        .map(|(x, y)| {
            if monochrome {
                let bit = 0x80u8 >> (x % 8);
                let and = shape[y * pitch + x / 8] & bit != 0;
                let xor = shape[(height + y) * pitch + x / 8] & bit != 0;
                return match (and, xor) {
                    (false, false) => Some([0, 0, 0, 255]),
                    (false, true) => Some([255; 4]),
                    (true, false) => Some([0; 4]),
                    (true, true) => None,
                };
            }
            let bgra = &shape[y * pitch + x * 4..][..4];
            let rgba = [bgra[2], bgra[1], bgra[0], bgra[3]];
            if kind == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR {
                return Some(rgba);
            }
            // Masked color: an alpha of 0 puts the color down; 0xFF XORs it onto the screen, which black leaves as it is.
            match rgba {
                [r, g, b, 0] => Some([r, g, b, 255]),
                [0, 0, 0, 0xFF] => Some([0; 4]),
                _ => None,
            }
        })
        .collect();
    let inverts = |x: usize, y: usize| pixels[y * width + x].is_none();
    let color = |x: usize, y: usize| match pixels[y * width + x] {
        None => [0, 0, 0, 255],
        Some([.., 0])
            if (x > 0 && inverts(x - 1, y))
                || (x + 1 < width && inverts(x + 1, y))
                || (y > 0 && inverts(x, y - 1))
                || (y + 1 < height && inverts(x, y + 1)) =>
        {
            [255; 4]
        }
        Some(pixel) => pixel,
    };
    // The canvas reaches as far from the hot spot each way as the farther edge does, so the hot spot sits in its middle.
    let hot = ((info.HotSpot.x.max(0) as usize).min(width), (info.HotSpot.y.max(0) as usize).min(height));
    let half = (hot.0.max(width - hot.0), hot.1.max(height - hot.1));
    let factor = 2.0 / scale;
    let size = (((2 * half.0) as f64 * factor).ceil() as u32, ((2 * half.1) as f64 * factor).ceil() as u32);
    let rgba: Vec<u8> = (0..size.1)
        .flat_map(|y| (0..size.0).map(move |x| (x, y)))
        .flat_map(|(x, y)| {
            let x = (((f64::from(x) + 0.5) / factor) as usize).checked_sub(half.0 - hot.0).filter(|&x| x < width);
            let y = (((f64::from(y) + 0.5) / factor) as usize).checked_sub(half.1 - hot.1).filter(|&y| y < height);
            match (x, y) {
                (Some(x), Some(y)) => color(x, y),
                _ => [0; 4],
            }
        })
        .collect();
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, size.0, size.1);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header().ok()?.write_image_data(&rgba).ok()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn points_follow_the_scaling() {
        let stage = Stage { left: 0, top: 0, width: 2880, height: 1800, scale: 1.5 };
        assert_eq!(stage.points(), DisplaySize { width: Integer(1920), height: Integer(1200) });
    }

    /// Needs a monitor, so it runs only when asked: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn the_primary_monitor_gives_real_pictures() {
        let stage = primary_stage().unwrap();
        // A still screen gives the duplication nothing, so the opening picture comes from a screenshot.
        let still = crate::preview::grab(stage, stage.width, stage.height).expect("a screenshot");
        assert_eq!(still.len(), (stage.width * stage.height * 4) as usize);
        assert!(still.chunks(4).any(|pixel| pixel[..3] != [0, 0, 0]), "the screenshot isn't all black");
        // What the duplication does give within a second is the screen itself, never the empty opening frame.
        let mut duplicator = Duplicator::new(stage, None).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while std::time::Instant::now() < deadline {
            let seen = duplicator
                .next(100, |next| match next {
                    Next::Picture(captured) => captured.read(|picture| {
                        Some((picture.width, picture.height, picture.bgra.chunks(4).any(|pixel| pixel[3] != 0)))
                    }),
                    Next::Unchanged => Ok(None),
                })
                .unwrap();
            if let Some((width, height, painted)) = seen {
                assert_eq!((width, height), (stage.width as usize, stage.height as usize));
                assert!(painted, "a duplicated picture has content");
            }
        }
    }
}
