//! A stream's pictures without leaving the GPU: the screen's own texture, scaled and converted to YUV, and handed to an
//! encoder of the same GPU as a texture. The GPU's video processor makes NV12, for Media Foundation's encoders
//! (`hardware`); a shader makes AYUV, whose every pixel keeps its colour, for the vendors' own (`onevpl`, `nvenc`). The
//! way through memory (`encode`) reads each picture back and converts it on the CPU, which a 4K monitor is too large
//! for.

use std::mem::ManuallyDrop;

use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BIND_VIDEO_ENCODER, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
    D3D11_RENDER_TARGET_VIEW_DESC, D3D11_RTV_DIMENSION_TEXTURE2D, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
    D3D11_VIEWPORT, D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D, ID3D11Device, ID3D11DeviceContext,
    ID3D11Multithread, ID3D11PixelShader, ID3D11RenderTargetView, ID3D11ShaderResourceView, ID3D11Texture2D,
    ID3D11VertexShader, ID3D11VideoContext1, ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorInputView,
    ID3D11VideoProcessorOutputView,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709, DXGI_FORMAT,
    DXGI_FORMAT_AYUV, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_FORMAT_R8G8B8A8_UINT, DXGI_RATIONAL,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::Media::MediaFoundation::{IMFDXGIDeviceManager, MFCreateDXGIDeviceManager};
use windows::core::{Interface, PCSTR, s};

use crate::capture::{self, Captured, Stage};

/// Turns the screen's pictures into textures of one size for the encoder. The screen's duplication and the encoder must
/// be on its device.
pub struct Converter {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext1,
    /// How Media Foundation's encoder gets the device.
    pub manager: IMFDXGIDeviceManager,
    pub adapter: LUID,
    /// The GPU maker's PCI number.
    pub vendor: u32,
    /// Of the pictures that come out, and how many of them a second it was made for.
    pub size: (u32, u32),
    pub fps: u32,
    pub full_chroma: bool,
    /// Made for the size of the pictures that come in, so made again when that changes.
    pipe: Option<Pipe>,
}

struct Pipe {
    size: (u32, u32),
    /// The screen's picture is copied here, so that the duplication gets its own texture back at once.
    screen: ID3D11Texture2D,
    /// Two, written in turn: a new picture never goes over the one the encoder was last given.
    outputs: [ID3D11Texture2D; 2],
    newest: usize,
    way: Way,
}

/// How a picture gets from `Pipe::screen` to `Pipe::outputs`, with a view of each output.
enum Way {
    /// To NV12.
    Processor(ID3D11VideoProcessor, ID3D11VideoProcessorInputView, [ID3D11VideoProcessorOutputView; 2]),
    /// To AYUV.
    Shader(ID3D11VertexShader, ID3D11PixelShader, ID3D11ShaderResourceView, [ID3D11RenderTargetView; 2]),
}

/// Draws the screen over a whole AYUV texture, BT.709 in limited range as the stream's VUI says. `SIZE` is the
/// picture's; where the texture is larger, the picture's edge goes on into it.
const TO_AYUV: &str = "
Texture2D screen;
SamplerState smooth;

float4 corner(uint id : SV_VertexID) : SV_Position {
    return float4(id == 1 ? 3 : -1, id == 2 ? -3 : 1, 0, 1);
}

uint4 ayuv(float4 at : SV_Position) : SV_Target {
    float3 rgb = screen.Sample(smooth, at.xy / float2(SIZE)).rgb;
    float y = dot(rgb, float3(0.2126, 0.7152, 0.0722));
    float2 chroma = (rgb.rb - y) / float2(1.5748, 1.8556);
    return uint4(round(float3(chroma * 224 + 128, y * 219 + 16)), 255);
}
";

impl Converter {
    /// On the GPU that drives the monitor at `stage`, for `size` pictures: AYUV with `full_chroma`, else NV12.
    pub fn new(stage: Stage, size: (usize, usize), fps: u32, full_chroma: bool) -> anyhow::Result<Self> {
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
            let described = adapter.GetDesc1()?;
            Ok(Converter {
                video_device: device.cast()?,
                video_context: context.cast()?,
                device,
                context,
                manager,
                adapter: described.AdapterLuid,
                vendor: described.VendorId,
                size: (size.0 as u32, size.1 as u32),
                fps,
                full_chroma,
                pipe: None,
            })
        }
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

    /// The newest picture. `None` before the first.
    pub fn newest(&self) -> Option<&ID3D11Texture2D> {
        self.pipe.as_ref().map(|pipe| &pipe.outputs[pipe.newest])
    }

    fn convert(&mut self, copy: impl FnOnce(&ID3D11DeviceContext, &ID3D11Texture2D)) -> anyhow::Result<()> {
        let pipe = self.pipe.as_mut().ok_or_else(|| anyhow::anyhow!("nothing converts the pictures"))?;
        copy(&self.context, &pipe.screen);
        let next = (pipe.newest + 1) % pipe.outputs.len();
        match &pipe.way {
            Way::Processor(processor, input, outputs) => {
                let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
                    Enable: true.into(),
                    pInputSurface: ManuallyDrop::new(Some(input.clone())),
                    ..Default::default()
                }];
                // SAFETY: COM calls on live interfaces; the stream's own reference to the view is released after the
                // call.
                unsafe {
                    let done = self.video_context.VideoProcessorBlt(processor, &outputs[next], 0, &streams);
                    ManuallyDrop::drop(&mut streams[0].pInputSurface);
                    done?;
                }
            }
            Way::Shader(corner, ayuv, screen, outputs) => {
                let (width, height) = whole_blocks(self.size);
                let all = D3D11_VIEWPORT {
                    Width: width as f32,
                    Height: height as f32,
                    MaxDepth: 1.0,
                    ..Default::default()
                };
                // SAFETY: COM calls on live interfaces. The output is let go of again, as the encoder reads it next.
                unsafe {
                    self.context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                    self.context.VSSetShader(corner, None);
                    self.context.RSSetViewports(Some(&[all]));
                    self.context.PSSetShader(ayuv, None);
                    self.context.PSSetShaderResources(0, Some(&[Some(screen.clone())]));
                    self.context.OMSetRenderTargets(Some(&[Some(outputs[next].clone())]), None);
                    self.context.Draw(3, 0);
                    self.context.OMSetRenderTargets(None, None);
                }
            }
        }
        pipe.newest = next;
        Ok(())
    }

    /// Readies the pipe for pictures of `size`.
    fn prepare(&mut self, size: (u32, u32)) -> anyhow::Result<()> {
        if self.pipe.as_ref().is_some_and(|pipe| pipe.size == size) {
            return Ok(());
        }
        let read = D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0;
        let screen = self.texture(size, DXGI_FORMAT_B8G8R8A8_UNORM, read)?;
        let (format, output) =
            if self.full_chroma { (DXGI_FORMAT_AYUV, whole_blocks(self.size)) } else { (DXGI_FORMAT_NV12, self.size) };
        let output = || self.texture(output, format, D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_VIDEO_ENCODER.0);
        let outputs = [output()?, output()?];
        let way = if self.full_chroma {
            self.shader(&screen, &outputs)?
        } else {
            self.processor(size, &screen, &outputs)?
        };
        self.pipe = Some(Pipe { size, screen, outputs, newest: 0, way });
        Ok(())
    }

    fn processor(
        &self,
        size: (u32, u32),
        screen: &ID3D11Texture2D,
        outputs: &[ID3D11Texture2D; 2],
    ) -> anyhow::Result<Way> {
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
            self.video_device.CreateVideoProcessorInputView(screen, &enumerator, &described, Some(&mut input))?;
            let view = |output: &ID3D11Texture2D| -> anyhow::Result<_> {
                let described = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                };
                let mut view = None;
                self.video_device.CreateVideoProcessorOutputView(output, &enumerator, &described, Some(&mut view))?;
                view.ok_or_else(|| anyhow::anyhow!("no view of the encoder's texture"))
            };
            let input = input.ok_or_else(|| anyhow::anyhow!("no view of the screen's texture"))?;
            Ok(Way::Processor(processor, input, [view(&outputs[0])?, view(&outputs[1])?]))
        }
    }

    fn shader(&self, screen: &ID3D11Texture2D, outputs: &[ID3D11Texture2D; 2]) -> anyhow::Result<Way> {
        let source = TO_AYUV.replace("SIZE", &format!("{}, {}", self.size.0, self.size.1));
        let compile = |function: PCSTR, target: PCSTR| -> anyhow::Result<Vec<u8>> {
            let (text, mut code) = (source.as_ptr().cast(), None);
            // SAFETY: the source lives for the call, and the code is copied out of the blob before that is released.
            unsafe {
                D3DCompile(text, source.len(), None, None, None, function, target, 0, 0, &mut code, None)?;
                let code = code.ok_or_else(|| anyhow::anyhow!("no shader"))?;
                Ok(std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize()).to_vec())
            }
        };
        let (mut corner, mut ayuv, mut input) = (None, None, None);
        // SAFETY: COM calls on live interfaces, with descriptions and out-parameters that live for them.
        unsafe {
            self.device.CreateVertexShader(&compile(s!("corner"), s!("vs_4_0"))?, None, Some(&mut corner))?;
            self.device.CreatePixelShader(&compile(s!("ayuv"), s!("ps_4_0"))?, None, Some(&mut ayuv))?;
            self.device.CreateShaderResourceView(screen, None, Some(&mut input))?;
        }
        let view = |output: &ID3D11Texture2D| -> anyhow::Result<_> {
            // AYUV's bytes in memory: V, U, Y, alpha.
            let described = D3D11_RENDER_TARGET_VIEW_DESC {
                Format: DXGI_FORMAT_R8G8B8A8_UINT,
                ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            let mut view = None;
            // SAFETY: as above.
            unsafe { self.device.CreateRenderTargetView(output, Some(&described), Some(&mut view))? };
            view.ok_or_else(|| anyhow::anyhow!("no view of the encoder's texture"))
        };
        let (Some(corner), Some(ayuv), Some(input)) = (corner, ayuv, input) else { anyhow::bail!("no shader") };
        Ok(Way::Shader(corner, ayuv, input, [view(&outputs[0])?, view(&outputs[1])?]))
    }

    pub fn texture(&self, size: (u32, u32), format: DXGI_FORMAT, bind: i32) -> anyhow::Result<ID3D11Texture2D> {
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

/// `size` in whole blocks of 16, in which Intel's encoder takes its pictures.
pub fn whole_blocks(size: (u32, u32)) -> (u32, u32) {
    (size.0.next_multiple_of(16), size.1.next_multiple_of(16))
}

#[cfg(test)]
mod tests {
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_USAGE_STAGING,
    };

    use super::*;
    use crate::capture::Picture;
    use crate::encode::Yuv420;

    /// The luma and the chroma pair of the newest picture's middle, read back.
    fn middle(converter: &Converter) -> [u8; 3] {
        let newest = converter.newest().expect("a picture");
        let mut description = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: the mapped memory is read only between Map and Unmap: AYUV's rows, or NV12's luma rows and then its
        // chroma rows.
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
            let (x, y) = (width / 4 * 2, height / 4 * 2);
            let bytes = mapped.pData as *const u8;
            let found = if converter.full_chroma {
                let [v, u, luma, _] = *bytes.add(y * pitch + x * 4).cast::<[u8; 4]>();
                [luma, u, v]
            } else {
                let [u, v] = *bytes.add(pitch * height + y / 2 * pitch + x).cast::<[u8; 2]>();
                [*bytes.add(y * pitch + x), u, v]
            };
            converter.context.Unmap(&staging, 0);
            found
        }
    }

    /// Needs a monitor and a GPU, so it runs only when asked: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn the_gpu_converts_colours_as_the_cpu_does() {
        let stage = capture::primary_stage().unwrap();
        for full_chroma in [false, true] {
            let mut converter = Converter::new(stage, (1280, 720), 60, full_chroma).unwrap();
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
                    "{bgr:?} is {found:?} on the GPU and {expected:?} on the CPU, full chroma: {full_chroma}"
                );
            }
        }
    }
}
