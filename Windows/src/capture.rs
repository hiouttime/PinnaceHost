//! The PC's screen: which monitor a session shows (its stage), and its pictures through DXGI Desktop Duplication,
//! which hands over each new picture the compositor made, and nothing while the screen stands still.

use pinnace_ffi::codec::{DisplaySize, Integer};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
    D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device,
    ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_NOT_FOUND, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTPUT_DESC, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput, IDXGIOutput1,
    IDXGIOutputDuplication, IDXGIResource,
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

/// The monitor whose GDI name is `name`, such as `\\.\DISPLAY5`, once it is on the desktop.
pub fn stage_named(name: &str) -> Option<Stage> {
    outputs().ok()?.into_iter().find_map(|(_, _, description)| {
        let units = &description.DeviceName;
        let end = units.iter().position(|&unit| unit == 0).unwrap_or(units.len());
        (String::from_utf16_lossy(&units[..end]).eq_ignore_ascii_case(name)).then(|| stage_of(&description))
    })
}

/// A picture the compositor made, mapped for reading: BGRA rows `pitch` bytes apart.
pub struct Picture<'a> {
    pub bgra: &'a [u8],
    pub pitch: usize,
    pub width: usize,
    pub height: usize,
}

/// The pictures of one monitor.
pub struct Duplicator {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    staging: Option<(ID3D11Texture2D, u32, u32)>,
}

pub enum Next<'a> {
    /// A new picture.
    Picture(Picture<'a>),
    /// Nothing changed on screen in the time given.
    Unchanged,
}

impl Duplicator {
    /// Starts duplicating the monitor at `stage`. Fails while the secure desktop shows (UAC, the lock screen), which
    /// no app may capture.
    pub fn new(stage: Stage) -> anyhow::Result<Self> {
        let (adapter, output, _) = outputs()?
            .into_iter()
            .find(|(_, _, description)| stage_of(description).left == stage.left && stage_of(description).top == stage.top)
            .ok_or_else(|| anyhow::anyhow!("the session's monitor is gone"))?;
        let mut device = None;
        let mut context = None;
        // SAFETY: COM calls with out-parameters that live for the call.
        unsafe {
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
        }
        let device = device.ok_or_else(|| anyhow::anyhow!("no Direct3D device"))?;
        let context = context.ok_or_else(|| anyhow::anyhow!("no Direct3D context"))?;
        // SAFETY: as above.
        let duplication = unsafe { output.cast::<IDXGIOutput1>()?.DuplicateOutput(&device)? };
        Ok(Duplicator { device, context, duplication, staging: None })
    }

    /// Waits up to `timeout_ms` for the next picture and hands it to `use_picture` while it is mapped. A lost
    /// duplication, as when the mode changes or the secure desktop shows, is an error: make a new `Duplicator`.
    pub fn next<R>(&mut self, timeout_ms: u32, use_picture: impl FnOnce(Next<'_>) -> R) -> anyhow::Result<R> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        // SAFETY: out-parameters live for the call.
        match unsafe { self.duplication.AcquireNextFrame(timeout_ms, &mut info, &mut resource) } {
            Ok(()) => {}
            Err(error) if error.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(use_picture(Next::Unchanged)),
            Err(error) if error.code() == DXGI_ERROR_ACCESS_LOST => anyhow::bail!("the duplication was lost"),
            Err(error) => return Err(error.into()),
        }
        let result = self.read(info, resource, use_picture);
        // SAFETY: a frame was acquired above.
        unsafe {
            let _ = self.duplication.ReleaseFrame();
        }
        result
    }

    fn read<R>(
        &mut self,
        info: DXGI_OUTDUPL_FRAME_INFO,
        resource: Option<IDXGIResource>,
        use_picture: impl FnOnce(Next<'_>) -> R,
    ) -> anyhow::Result<R> {
        // Nothing was presented: only the pointer moved, or this is the frame a duplication starts with, whose texture
        // is empty (black) until something on screen changes. A still screen's picture comes from `preview::grab`.
        if info.LastPresentTime == 0 {
            return Ok(use_picture(Next::Unchanged));
        }
        let texture: ID3D11Texture2D = resource.ok_or_else(|| anyhow::anyhow!("a frame without a picture"))?.cast()?;
        let mut description = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: COM calls on live interfaces; the mapped memory is read only between Map and Unmap.
        unsafe {
            texture.GetDesc(&mut description);
            if description.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
                anyhow::bail!("the desktop is in {:?}, not 8-bit BGRA", description.Format);
            }
            let staging = match &self.staging {
                Some((staging, width, height)) if *width == description.Width && *height == description.Height => {
                    staging.clone()
                }
                _ => {
                    let wanted = D3D11_TEXTURE2D_DESC {
                        Width: description.Width,
                        Height: description.Height,
                        MipLevels: 1,
                        ArraySize: 1,
                        Format: description.Format,
                        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Usage: D3D11_USAGE_STAGING,
                        BindFlags: 0,
                        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                        MiscFlags: 0,
                    };
                    let mut staging = None;
                    self.device.CreateTexture2D(&wanted, None, Some(&mut staging))?;
                    let staging = staging.ok_or_else(|| anyhow::anyhow!("no staging texture"))?;
                    self.staging = Some((staging.clone(), description.Width, description.Height));
                    staging
                }
            };
            self.context.CopyResource(&staging, &texture);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let pitch = mapped.RowPitch as usize;
            let (width, height) = (description.Width as usize, description.Height as usize);
            let bgra = std::slice::from_raw_parts(mapped.pData as *const u8, pitch * height);
            let result = use_picture(Next::Picture(Picture { bgra, pitch, width, height }));
            self.context.Unmap(&staging, 0);
            Ok(result)
        }
    }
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
        let mut duplicator = Duplicator::new(stage).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while std::time::Instant::now() < deadline {
            let seen = duplicator
                .next(100, |next| match next {
                    Next::Picture(picture) => {
                        Some((picture.width, picture.height, picture.bgra.chunks(4).any(|pixel| pixel[3] != 0)))
                    }
                    Next::Unchanged => None,
                })
                .unwrap();
            if let Some((width, height, painted)) = seen {
                assert_eq!((width, height), (stage.width as usize, stage.height as usize));
                assert!(painted, "a duplicated picture has content");
            }
        }
    }
}
