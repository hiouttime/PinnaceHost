//! A stream's pictures without leaving the GPU: the screen's own texture, scaled and converted to NV12 by the GPU's
//! video processor, and handed to the encoder of the same GPU (`hardware`) as a texture. The way through memory
//! (`encode`) reads each picture back and converts it on the CPU, which a 4K monitor is too large for.

use std::mem::ManuallyDrop;

use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_VIDEO_ENCODER, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VIDEO_USAGE_OPTIMAL_SPEED, D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D, ID3D11Device,
    ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D, ID3D11VideoContext1, ID3D11VideoDevice,
    ID3D11VideoProcessor, ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709, DXGI_FORMAT,
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Media::MediaFoundation::{IMFDXGIDeviceManager, MFCreateDXGIDeviceManager};
use windows::core::Interface;

use crate::capture::{self, Captured, Stage};

/// Turns the screen's pictures into NV12 textures of one size. The screen's duplication and the encoder must be on its
/// device.
pub struct Converter {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext1,
    /// How Media Foundation's encoder gets the device.
    manager: IMFDXGIDeviceManager,
    adapter: LUID,
    /// Of the pictures that come out.
    size: (u32, u32),
    fps: u32,
    /// Made for the size of the pictures that come in, so made again when that changes.
    pipe: Option<Pipe>,
}

struct Pipe {
    size: (u32, u32),
    /// The screen's picture is copied here, so that the duplication gets its own texture back at once.
    screen: ID3D11Texture2D,
    input: ID3D11VideoProcessorInputView,
    processor: ID3D11VideoProcessor,
    /// Two, written in turn: a new picture never goes over the one the encoder was last given.
    outputs: [(ID3D11Texture2D, ID3D11VideoProcessorOutputView); 2],
    newest: usize,
}

impl Converter {
    /// On the GPU that drives the monitor at `stage`, for `size` pictures.
    pub fn new(stage: Stage, size: (usize, usize), fps: u32) -> anyhow::Result<Self> {
        crate::hardware::start_media_foundation()?;
        let (adapter, _) = capture::output_at(stage)?;
        let device = capture::device_on(&adapter, D3D11_CREATE_DEVICE_VIDEO_SUPPORT)?;
        // SAFETY: COM calls on live interfaces, with out-parameters that live for them.
        unsafe {
            let context = device.GetImmediateContext()?;
            // The encoder uses the device from threads of its own.
            let _ = context.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
            let (mut token, mut manager) = (0, None);
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.ok_or_else(|| anyhow::anyhow!("no DXGI device manager"))?;
            manager.ResetDevice(&device, token)?;
            Ok(Converter {
                video_device: device.cast()?,
                video_context: context.cast()?,
                device,
                context,
                manager,
                adapter: adapter.GetDesc1()?.AdapterLuid,
                size: (size.0 as u32, size.1 as u32),
                fps,
                pipe: None,
            })
        }
    }

    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }

    pub fn manager(&self) -> &IMFDXGIDeviceManager {
        &self.manager
    }

    pub fn adapter(&self) -> LUID {
        self.adapter
    }

    /// Whether the GPU was reset or its driver replaced, after which nothing works on this device again.
    pub fn lost(&self) -> bool {
        // SAFETY: a COM call on a live interface.
        unsafe { self.device.GetDeviceRemovedReason() }.is_err()
    }

    /// Takes the screen's picture as the newest.
    pub fn load(&mut self, captured: &Captured<'_>) -> anyhow::Result<()> {
        self.prepare((captured.width as u32, captured.height as u32))?;
        self.convert(|context, screen| {
            // SAFETY: both textures are on this device, of one size and format.
            unsafe { context.CopyResource(screen, captured.texture) }
        })
    }

    /// Takes a screenshot as the newest: `width × height` BGRA, its rows side by side.
    pub fn load_screenshot(&mut self, mut bgra: Vec<u8>, width: usize, height: usize) -> anyhow::Result<()> {
        // GDI leaves alpha at 0, which the video processor may take for transparent.
        bgra.iter_mut().skip(3).step_by(4).for_each(|alpha| *alpha = 255);
        self.prepare((width as u32, height as u32))?;
        self.convert(|context, screen| {
            // SAFETY: `bgra` holds `height` rows of `width * 4` bytes, which is the texture's size.
            unsafe { context.UpdateSubresource(screen, 0, None, bgra.as_ptr().cast(), width as u32 * 4, 0) }
        })
    }

    /// The newest picture, in NV12. `None` before the first.
    pub fn newest(&self) -> Option<&ID3D11Texture2D> {
        self.pipe.as_ref().map(|pipe| &pipe.outputs[pipe.newest].0)
    }

    fn convert(&mut self, copy: impl FnOnce(&ID3D11DeviceContext, &ID3D11Texture2D)) -> anyhow::Result<()> {
        let pipe = self.pipe.as_mut().ok_or_else(|| anyhow::anyhow!("no video processor"))?;
        copy(&self.context, &pipe.screen);
        let next = (pipe.newest + 1) % pipe.outputs.len();
        let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: ManuallyDrop::new(Some(pipe.input.clone())),
            ..Default::default()
        }];
        // SAFETY: COM calls on live interfaces; the stream's own reference to the view is released after the call.
        unsafe {
            let done = self.video_context.VideoProcessorBlt(&pipe.processor, &pipe.outputs[next].1, 0, &streams);
            ManuallyDrop::drop(&mut streams[0].pInputSurface);
            done?;
        }
        pipe.newest = next;
        Ok(())
    }

    /// Readies the video processor for pictures of `size`.
    fn prepare(&mut self, size: (u32, u32)) -> anyhow::Result<()> {
        if self.pipe.as_ref().is_some_and(|pipe| pipe.size == size) {
            return Ok(());
        }
        let rate = DXGI_RATIONAL { Numerator: self.fps, Denominator: 1 };
        let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: size.0,
            InputHeight: size.1,
            OutputFrameRate: rate,
            OutputWidth: self.size.0,
            OutputHeight: self.size.1,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };
        let screen = self.texture(size, DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_BIND_RENDER_TARGET.0)?;
        // SAFETY: COM calls on live interfaces, with descriptions and out-parameters that live for them.
        unsafe {
            let enumerator = self.video_device.CreateVideoProcessorEnumerator(&content)?;
            let processor = self.video_device.CreateVideoProcessor(&enumerator, 0)?;
            // As drawn: no denoising, sharpening or "enhancement" of the driver's.
            let context = &self.video_context;
            context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            // BT.709, limited range, as the stream's VUI says.
            context.VideoProcessorSetStreamColorSpace1(&processor, 0, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
            context.VideoProcessorSetOutputColorSpace1(&processor, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);

            let described = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            let mut input = None;
            self.video_device.CreateVideoProcessorInputView(&screen, &enumerator, &described, Some(&mut input))?;

            let output = || -> anyhow::Result<_> {
                let texture =
                    self.texture(self.size, DXGI_FORMAT_NV12, D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_VIDEO_ENCODER.0)?;
                let described = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                };
                let mut view = None;
                self.video_device.CreateVideoProcessorOutputView(&texture, &enumerator, &described, Some(&mut view))?;
                Ok((texture, view.ok_or_else(|| anyhow::anyhow!("no view of the encoder's texture"))?))
            };
            self.pipe = Some(Pipe {
                size,
                input: input.ok_or_else(|| anyhow::anyhow!("no view of the screen's texture"))?,
                outputs: [output()?, output()?],
                screen,
                processor,
                newest: 0,
            });
        }
        Ok(())
    }

    fn texture(&self, size: (u32, u32), format: DXGI_FORMAT, bind: i32) -> anyhow::Result<ID3D11Texture2D> {
        let wanted = D3D11_TEXTURE2D_DESC {
            Width: size.0,
            Height: size.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: bind as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut texture = None;
        // SAFETY: the description and the out-parameter live for the call.
        unsafe { self.device.CreateTexture2D(&wanted, None, Some(&mut texture))? };
        texture.ok_or_else(|| anyhow::anyhow!("no texture"))
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_USAGE_STAGING,
    };

    use super::*;
    use crate::capture::Picture;
    use crate::encode::Yuv420;

    /// The luma and the first chroma pair of the newest picture's middle, read back.
    fn middle(converter: &Converter) -> [u8; 3] {
        let newest = converter.newest().expect("a picture");
        let mut description = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: the mapped memory is read only between Map and Unmap: NV12's luma rows, then its chroma rows.
        unsafe {
            newest.GetDesc(&mut description);
            description.Usage = D3D11_USAGE_STAGING;
            description.BindFlags = 0;
            description.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            let mut staging = None;
            converter.device.CreateTexture2D(&description, None, Some(&mut staging)).unwrap();
            let staging = staging.unwrap();
            converter.context.CopyResource(&staging, newest);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            converter.context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).unwrap();
            let (pitch, width, height) =
                (mapped.RowPitch as usize, description.Width as usize, description.Height as usize);
            let bytes = std::slice::from_raw_parts(mapped.pData as *const u8, pitch * height * 3 / 2);
            let (x, y) = (width / 4 * 2, height / 4 * 2);
            let chroma = pitch * height + y / 2 * pitch + x;
            let found = [bytes[y * pitch + x], bytes[chroma], bytes[chroma + 1]];
            converter.context.Unmap(&staging, 0);
            found
        }
    }

    /// Needs a monitor and a GPU, so it runs only when asked: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn the_gpu_converts_colours_as_the_cpu_does() {
        let stage = capture::primary_stage().unwrap();
        let mut converter = Converter::new(stage, (1280, 720), 60).unwrap();
        for bgr in [[255, 255, 255], [0, 0, 0], [0, 0, 255], [0, 255, 0], [255, 0, 0], [90, 120, 150]] {
            // Alpha 0, as a screenshot has it.
            let bgra = [bgr[0], bgr[1], bgr[2], 0].repeat(1920 * 1080);
            let mut expected = Yuv420::nv12(1280, 720);
            expected.fill(&Picture { bgra: &bgra, pitch: 1920 * 4, width: 1920, height: 1080 });
            let expected = [expected.bytes()[0], expected.bytes()[1280 * 720], expected.bytes()[1280 * 720 + 1]];
            converter.load_screenshot(bgra, 1920, 1080).unwrap();
            let found = middle(&converter);
            assert!(
                found.iter().zip(expected).all(|(found, expected)| found.abs_diff(expected) <= 2),
                "{bgr:?} is {found:?} on the GPU and {expected:?} on the CPU"
            );
        }
    }
}
