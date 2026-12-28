//! GPU color conversion and scaling: captured BGRA frames to the NV12 the encoder wants,
//! using the D3D11 video processor (fixed-function hardware, nearly free).

use super::frame_pool;
use super::gpu::Gpu;
use std::mem::ManuallyDrop;
use windows::core::{Interface, Result};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoContext1, ID3D11VideoDevice, ID3D11VideoProcessor,
    ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView,
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_FLAG_DO_NOT_WAIT, D3D11_MAP_READ, D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, D3D11_VIDEO_COLOR, D3D11_VIDEO_COLOR_0, D3D11_VIDEO_COLOR_RGBA,
    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_COLOR_SPACE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_NOMINAL_RANGE_0_255, D3D11_VIDEO_PROCESSOR_NOMINAL_RANGE_16_235,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VIDEO_USAGE, D3D11_VIDEO_USAGE_OPTIMAL_QUALITY, D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
    D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709,
    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709, DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12,
    DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::DXGI_ERROR_WAS_STILL_DRAWING;

/// Captured textures the video processor reads directly. A capture hands out a small fixed
/// set over and over (two, see `screen::POOL_BUFFERS`); more than this means the capture was
/// reopened with new ones, so the views start over and the old textures are let go.
const DIRECT_VIEW_LIMIT: usize = 4;
/// Output views kept for pooled pictures (see `frame_pool`), twice the pool's size.
const OUTPUT_VIEW_LIMIT: usize = 32;

struct Processor {
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    in_w: u32,
    in_h: u32,
    /// False once the video processor refused to read a captured texture: frames are then
    /// copied into `copy` first, as older versions always did.
    direct: bool,
    direct_views: Vec<(ID3D11Texture2D, ID3D11VideoProcessorInputView)>,
    copy: Option<(ID3D11Texture2D, ID3D11VideoProcessorInputView)>,
    /// Keyed by the address of the output texture. Holding the texture itself here would keep
    /// the pool from ever seeing it as free; the view already keeps it alive.
    output_views: Vec<(usize, ID3D11VideoProcessorOutputView)>,
}

pub struct Converter {
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    processor: Option<Processor>,
    out_w: u32,
    out_h: u32,
    fps: u32,
    fast_preset: bool,
    /// Tiny CPU-readable texture for non-blocking black-screen probing.
    probe: Option<ID3D11Texture2D>,
    /// True once a probe copy has been submitted to the GPU and not yet read back.
    probe_pending: bool,
}

/// An 8x8 grid of pixels, read back from the GPU about once a second.
const PROBE_GRID: u32 = 8;
const PROBE_POINTS: u32 = PROBE_GRID * PROBE_GRID;

/// True when (nearly) every sampled pixel is black. A few may be lit: the mouse cursor is part of
/// the captured picture.
fn mostly_black(bgra: &[u8]) -> bool {
    let dark = bgra.as_chunks::<4>().0.iter().filter(|c| c[0] < 6 && c[1] < 6 && c[2] < 6).count();
    dark * 100 >= PROBE_POINTS as usize * 94
}

fn texture(gpu: &Gpu, width: u32, height: u32, format: DXGI_FORMAT, bind: u32) -> Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: bind,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut tex = None;
    unsafe { gpu.device.CreateTexture2D(&desc, None, Some(&mut tex))? };
    tex.ok_or_else(windows::core::Error::empty)
}

/// Largest rectangle with the source's aspect ratio that fits the output, centered (letterbox).
fn fit_rect(in_w: u32, in_h: u32, out_w: u32, out_h: u32) -> RECT {
    let scale = (f64::from(out_w) / f64::from(in_w)).min(f64::from(out_h) / f64::from(in_h));
    let w = ((f64::from(in_w) * scale).round() as i32).min(out_w as i32);
    let h = ((f64::from(in_h) * scale).round() as i32).min(out_h as i32);
    let x = (out_w as i32 - w) / 2;
    let y = (out_h as i32 - h) / 2;
    RECT { left: x, top: y, right: x + w, bottom: y + h }
}

// Format conversion kernels also benefit from quality processing at native size.
fn processor_usage(fast: bool) -> D3D11_VIDEO_USAGE {
    if crate::conversion_policy::quality_processing(fast) {
        D3D11_VIDEO_USAGE_OPTIMAL_QUALITY
    } else {
        D3D11_VIDEO_USAGE_OPTIMAL_SPEED
    }
}

fn input_view(
    device: &ID3D11VideoDevice,
    enumerator: &ID3D11VideoProcessorEnumerator,
    texture: &ID3D11Texture2D,
) -> Result<ID3D11VideoProcessorInputView> {
    let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
        FourCC: 0,
        ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
            Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 },
        },
    };
    let mut view = None;
    unsafe { device.CreateVideoProcessorInputView(texture, enumerator, &desc, Some(&mut view))? };
    view.ok_or_else(windows::core::Error::empty)
}

impl Processor {
    /// A view straight onto the captured texture, or `None` when this driver cannot read it.
    fn direct_view(
        &mut self,
        device: &ID3D11VideoDevice,
        source: &ID3D11Texture2D,
    ) -> Option<ID3D11VideoProcessorInputView> {
        if !self.direct {
            return None;
        }
        let raw = source.as_raw();
        if let Some((_, view)) = self.direct_views.iter().find(|(texture, _)| texture.as_raw() == raw) {
            return Some(view.clone());
        }
        match input_view(device, &self.enumerator, source) {
            Ok(view) => {
                if self.direct_views.len() >= DIRECT_VIEW_LIMIT {
                    self.direct_views.clear();
                }
                self.direct_views.push((source.clone(), view.clone()));
                Some(view)
            }
            Err(err) => {
                log::info!("the video processor cannot read captured frames directly ({err}); copying them first");
                self.direct = false;
                None
            }
        }
    }

    /// The private texture frames are copied into when they cannot be read directly.
    fn copy_input(
        &mut self,
        gpu: &Gpu,
        device: &ID3D11VideoDevice,
    ) -> Result<(ID3D11Texture2D, ID3D11VideoProcessorInputView)> {
        if let Some(copy) = &self.copy {
            return Ok(copy.clone());
        }
        let bind = (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32;
        let input = texture(gpu, self.in_w, self.in_h, DXGI_FORMAT_B8G8R8A8_UNORM, bind)?;
        let view = input_view(device, &self.enumerator, &input)?;
        self.copy = Some((input.clone(), view.clone()));
        Ok((input, view))
    }

    fn output_view(
        &mut self,
        device: &ID3D11VideoDevice,
        target: &frame_pool::Target,
    ) -> Result<ID3D11VideoProcessorOutputView> {
        let key = target.texture.as_raw() as usize;
        if let Some((_, view)) = self.output_views.iter().find(|(held, _)| *held == key) {
            return Ok(view.clone());
        }
        let desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
        };
        let mut view = None;
        unsafe { device.CreateVideoProcessorOutputView(&target.texture, &self.enumerator, &desc, Some(&mut view))? };
        let view = view.ok_or_else(windows::core::Error::empty)?;
        if target.pooled {
            if self.output_views.len() >= OUTPUT_VIEW_LIMIT {
                self.output_views.clear();
            }
            self.output_views.push((key, view.clone()));
        }
        Ok(view)
    }

    fn blt(
        &self,
        context: &ID3D11VideoContext,
        output: &ID3D11VideoProcessorOutputView,
        input: ID3D11VideoProcessorInputView,
    ) -> Result<()> {
        let stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: ManuallyDrop::new(Some(input)),
            ..Default::default()
        };
        let mut streams = [stream];
        let result = unsafe { context.VideoProcessorBlt(&self.processor, output, 0, &streams) };
        unsafe { ManuallyDrop::drop(&mut streams[0].pInputSurface) };
        result
    }
}

impl Converter {
    pub fn new(gpu: &Gpu, out_w: u32, out_h: u32, fps: u32, fast_preset: bool) -> Result<Converter> {
        let video_device: ID3D11VideoDevice = gpu.device.cast()?;
        let video_context: ID3D11VideoContext = gpu.context.cast()?;
        // Fail here, not on the first frame, when this GPU cannot draw into NV12.
        frame_pool::acquire(gpu, out_w, out_h, DXGI_FORMAT_NV12)?;
        Ok(Converter {
            video_device,
            video_context,
            processor: None,
            out_w,
            out_h,
            fps,
            fast_preset,
            probe: None,
            probe_pending: false,
        })
    }

    fn build_processor(&mut self, in_w: u32, in_h: u32) -> Result<()> {
        let rate = DXGI_RATIONAL { Numerator: self.fps, Denominator: 1 };
        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: in_w,
            InputHeight: in_h,
            OutputFrameRate: rate,
            OutputWidth: self.out_w,
            OutputHeight: self.out_h,
            Usage: processor_usage(self.fast_preset),
        };
        let enumerator = unsafe { self.video_device.CreateVideoProcessorEnumerator(&desc)? };
        let processor = unsafe { self.video_device.CreateVideoProcessor(&enumerator, 0)? };

        unsafe {
            let ctx = &self.video_context;
            if let Ok(ctx1) = ctx.cast::<ID3D11VideoContext1>() {
                ctx1.VideoProcessorSetStreamColorSpace1(&processor, 0, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
                ctx1.VideoProcessorSetOutputColorSpace1(
                    &processor,
                    if self.fast_preset {
                        DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709
                    } else {
                        // No FULL_G22_TOPLEFT_P709 in DXGI/windows-rs 0.62.2.
                        DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709
                    },
                );
            } else {
                // windows-rs 0.62 exposes the SDK bitfields as one u32.
                // Bit 2 selects BT.709; bits 4..5 select nominal range; RGB_Range stays full.
                // Without this fallback D3D11 defaults to BT.601 on older devices.
                let rgb = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                    _bitfield: 1 | (1 << 2) | ((D3D11_VIDEO_PROCESSOR_NOMINAL_RANGE_0_255.0 as u32) << 4),
                };
                let yuv = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                    _bitfield: 1
                        | (1 << 2)
                        | ((if self.fast_preset {
                            D3D11_VIDEO_PROCESSOR_NOMINAL_RANGE_16_235
                        } else {
                            D3D11_VIDEO_PROCESSOR_NOMINAL_RANGE_0_255
                        }
                        .0 as u32)
                            << 4),
                };
                ctx.VideoProcessorSetStreamColorSpace(&processor, 0, &rgb);
                ctx.VideoProcessorSetOutputColorSpace(&processor, &yuv);
            }
            ctx.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            let src = RECT { left: 0, top: 0, right: in_w as i32, bottom: in_h as i32 };
            let dst = fit_rect(in_w, in_h, self.out_w, self.out_h);
            let full = RECT { left: 0, top: 0, right: self.out_w as i32, bottom: self.out_h as i32 };
            ctx.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&src));
            ctx.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&dst));
            ctx.VideoProcessorSetOutputTargetRect(&processor, true, Some(&full));
            let black = D3D11_VIDEO_COLOR {
                Anonymous: D3D11_VIDEO_COLOR_0 { RGBA: D3D11_VIDEO_COLOR_RGBA { R: 0.0, G: 0.0, B: 0.0, A: 1.0 } },
            };
            ctx.VideoProcessorSetOutputBackgroundColor(&processor, false, &black);
        }
        // Views belong to an enumerator, so they start over with it.
        self.processor = Some(Processor {
            enumerator,
            processor,
            in_w,
            in_h,
            direct: true,
            direct_views: Vec::new(),
            copy: None,
            output_views: Vec::new(),
        });
        Ok(())
    }

    /// Drops cached input views onto captured textures. Call whenever the capture session is
    /// replaced so old WGC/Duplication surfaces are released immediately.
    pub fn clear_source_views(&mut self) {
        if let Some(processor) = &mut self.processor {
            processor.direct_views.clear();
        }
    }

    pub fn is_probe_pending(&self) -> bool {
        self.probe_pending
    }

    /// Submits a tiny 8x8 pixel copy to the staging probe texture without waiting for the GPU.
    /// Read the result on a later tick with [`poll_black_probe`].
    pub fn start_black_probe(&mut self, gpu: &Gpu, source: &ID3D11Texture2D, width: u32, height: u32) {
        if self.probe_pending || width == 0 || height == 0 {
            return;
        }
        if self.probe.is_none() {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: PROBE_POINTS,
                Height: 1,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut texture = None;
            if unsafe { gpu.device.CreateTexture2D(&desc, None, Some(&mut texture)) }.is_err() {
                return;
            }
            self.probe = texture;
        }
        let Some(probe) = &self.probe else { return };
        for i in 0..PROBE_POINTS {
            let (gx, gy) = (i % PROBE_GRID, i / PROBE_GRID);
            let x = (gx * 2 + 1) * width / (PROBE_GRID * 2);
            let y = (gy * 2 + 1) * height / (PROBE_GRID * 2);
            let region = D3D11_BOX { left: x, top: y, front: 0, right: x + 1, bottom: y + 1, back: 1 };
            unsafe { gpu.context.CopySubresourceRegion(probe, 0, i, 0, 0, source, 0, Some(&region)) };
        }
        self.probe_pending = true;
    }

    /// Reads back the pending black-screen probe without stalling the GPU pipeline.
    /// Returns `None` if no probe is in flight or the GPU has not finished copying it yet.
    pub fn poll_black_probe(&mut self, gpu: &Gpu) -> Option<bool> {
        if !self.probe_pending {
            return None;
        }
        // Debug builds only: pretend the screen is black, to test the recovery.
        #[cfg(debug_assertions)]
        if std::env::var_os("QUICKREPLAY_FAKE_BLACK").is_some() {
            self.probe_pending = false;
            return Some(true);
        }
        let probe = self.probe.as_ref()?;
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        match unsafe {
            gpu.context.Map(probe, 0, D3D11_MAP_READ, D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32, Some(&mut mapped))
        } {
            Ok(()) => {
                let pixels =
                    unsafe { std::slice::from_raw_parts(mapped.pData as *const u8, PROBE_POINTS as usize * 4) };
                let black = mostly_black(pixels);
                unsafe { gpu.context.Unmap(probe, 0) };
                self.probe_pending = false;
                Some(black)
            }
            Err(err) if err.code() == DXGI_ERROR_WAS_STILL_DRAWING => None,
            Err(_) => {
                self.probe_pending = false;
                Some(false)
            }
        }
    }

    /// Makes the converter copy frames before reading them, as it does on a driver that
    /// cannot read captured textures in place.
    #[cfg(test)]
    pub(crate) fn copy_frames_first(&mut self) {
        if let Some(processor) = &mut self.processor {
            processor.direct = false;
            processor.direct_views.clear();
        }
    }

    /// Converts the visible `width`x`height` area of `source` into an NV12 picture that stays
    /// unchanged for as long as anything holds it (see `frame_pool`).
    pub fn convert(&mut self, gpu: &Gpu, source: &ID3D11Texture2D, width: u32, height: u32) -> Result<ID3D11Texture2D> {
        let size_changed = self.processor.as_ref().is_none_or(|p| p.in_w != width || p.in_h != height);
        if size_changed {
            self.build_processor(width, height)?;
        }
        let target = frame_pool::acquire(gpu, self.out_w, self.out_h, DXGI_FORMAT_NV12)?;
        let processor = self.processor.as_mut().ok_or_else(windows::core::Error::empty)?;
        let output = processor.output_view(&self.video_device, &target)?;

        // Reading the captured texture in place saves a full-frame copy on every frame.
        if let Some(view) = processor.direct_view(&self.video_device, source) {
            match processor.blt(&self.video_context, &output, view) {
                Ok(()) => {
                    return Ok(target.texture);
                }
                Err(err) => {
                    log::warn!("converting a captured frame in place failed ({err}); copying frames first from now on");
                    processor.direct = false;
                    processor.direct_views.clear();
                }
            }
        }
        let (input, view) = processor.copy_input(gpu, &self.video_device)?;
        let region = D3D11_BOX { left: 0, top: 0, front: 0, right: width, bottom: height, back: 1 };
        unsafe { gpu.context.CopySubresourceRegion(&input, 0, 0, 0, 0, source, 0, Some(&region)) };
        processor.blt(&self.video_context, &output, view)?;
        Ok(target.texture)
    }
}

#[cfg(test)]
mod tests {
    use super::{fit_rect, mostly_black, PROBE_POINTS};

    #[test]
    fn quality_hint_includes_native_conversion() {
        use super::{processor_usage, D3D11_VIDEO_USAGE_OPTIMAL_QUALITY as Q, D3D11_VIDEO_USAGE_OPTIMAL_SPEED as S};
        assert_eq!(processor_usage(false), Q);
        assert_eq!(processor_usage(true), S);
    }

    #[test]
    #[ignore = "needs a D3D11 video processor; not run in CI"]
    fn pictures_are_reused_once_released_and_kept_while_held() {
        use super::{frame_pool, texture, Converter, Gpu};
        use windows::core::Interface;
        use windows::Win32::Graphics::Direct3D11::{D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE};
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

        let _com = crate::win::ComGuard::mta();
        let gpu = Gpu::session().expect("a D3D11 device");
        let bind = (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32;
        let source = texture(&gpu, 640, 360, DXGI_FORMAT_B8G8R8A8_UNORM, bind).expect("source texture");
        let mut converter = Converter::new(&gpu, 640, 360, 60, false).expect("converter");

        // Nothing holds the pictures: one texture serves every frame, views included.
        for _ in 0..20 {
            converter.convert(&gpu, &source, 640, 360).expect("convert");
        }
        assert_eq!(frame_pool::pooled_count(), 1, "a released picture must be reused");

        // Held pictures are never drawn over: each convert gets a texture of its own.
        let held: Vec<_> = (0..3).map(|_| converter.convert(&gpu, &source, 640, 360).expect("convert")).collect();
        let mut addresses: Vec<_> = held.iter().map(|picture| picture.as_raw() as usize).collect();
        addresses.sort_unstable();
        addresses.dedup();
        assert_eq!(addresses.len(), 3, "pictures still in use were handed out again");
        drop(held);
        for _ in 0..20 {
            converter.convert(&gpu, &source, 640, 360).expect("convert");
        }
        assert_eq!(frame_pool::pooled_count(), 3);
        drop(converter);
        frame_pool::clear();
    }

    #[test]
    fn black_detection_tolerates_a_cursor() {
        let mut px = vec![0u8; PROBE_POINTS as usize * 4];
        assert!(mostly_black(&px));
        for i in 0..3 {
            px[i * 4..i * 4 + 3].copy_from_slice(&[255, 255, 255]);
        }
        assert!(mostly_black(&px), "3 lit samples out of 64 are the cursor");
        for i in 3..6 {
            px[i * 4..i * 4 + 3].copy_from_slice(&[200, 200, 200]);
        }
        assert!(!mostly_black(&px), "6 lit samples are real content");
    }

    #[test]
    fn letterboxes_wider_sources() {
        let r = fit_rect(2560, 1080, 1920, 1080);
        assert_eq!((r.left, r.right - r.left), (0, 1920));
        assert!(r.top > 0 && r.bottom - r.top < 1080);
    }

    #[test]
    fn same_aspect_fills_output() {
        let r = fit_rect(2560, 1440, 1920, 1080);
        assert_eq!((r.left, r.top, r.right, r.bottom), (0, 0, 1920, 1080));
    }
}
