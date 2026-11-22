//! Whole-monitor capture with Windows.Graphics.Capture. Frames stay on the GPU.

use super::gpu::Gpu;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::core::Interface;
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureDirtyRegionMode, GraphicsCaptureItem,
    GraphicsCaptureSession,
};
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::WinRT::Direct3D11::IDirect3DDxgiInterfaceAccess;
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

const POOL_BUFFERS: i32 = 2;
const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;

pub struct ScreenCapture {
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    pool_size: SizeInt32,
    closed: Arc<AtomicBool>,
    /// Closed callbacks currently on a thread-pool stack. Shutdown waits until this is zero.
    callback_entered: Arc<AtomicU32>,
    /// After this is set, a late callback only returns; it must not touch the capture objects.
    callback_stop: Arc<AtomicBool>,
    closed_token: Option<i64>,
    /// The newest frame, kept unconverted until the encoder actually needs it.
    held: Option<Direct3D11CaptureFrame>,
    item: GraphicsCaptureItem,
    stopped: bool,
}

impl ScreenCapture {
    pub fn new(gpu: &Gpu, monitor: isize, cursor: bool, fps: u32) -> windows::core::Result<ScreenCapture> {
        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item: GraphicsCaptureItem = unsafe { interop.CreateForMonitor(HMONITOR(monitor as *mut _))? };
        let size = item.Size()?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&gpu.winrt, FORMAT, POOL_BUFFERS, size)?;
        let session = match pool.CreateCaptureSession(&item) {
            Ok(session) => session,
            Err(err) => {
                let _ = pool.Close();
                return Err(err);
            }
        };

        let closed = Arc::new(AtomicBool::new(false));
        let callback_entered = Arc::new(AtomicU32::new(0));
        let callback_stop = Arc::new(AtomicBool::new(false));
        let flag = closed.clone();
        let entered = callback_entered.clone();
        let stop = callback_stop.clone();
        let mut capture = ScreenCapture {
            pool,
            session,
            pool_size: size,
            closed,
            callback_entered,
            callback_stop,
            closed_token: None,
            held: None,
            item,
            stopped: false,
        };
        // Install the cleanup owner before registration or StartCapture can fail.
        capture.closed_token = Some(capture.item.Closed(&TypedEventHandler::new(move |_, _| {
            entered.fetch_add(1, Ordering::AcqRel);
            if !stop.load(Ordering::Acquire) {
                flag.store(true, Ordering::Relaxed);
            }
            entered.fetch_sub(1, Ordering::Release);
            Ok(())
        }))?);
        let session = &capture.session;

        // Optional features from newer Windows builds; older ones just keep their defaults.
        let _ = session.SetIsCursorCaptureEnabled(cursor);
        let _ = session.SetIsBorderRequired(false);
        let interval = TimeSpan { Duration: super::clock::HNS_PER_SEC / i64::from(fps.max(1)) };
        let _ = session.SetMinUpdateInterval(interval);
        // Report which parts of the screen changed (Windows 11 24H2+), so tiny changes can be
        // encoded at a low frame rate.
        let _ = session.SetDirtyRegionMode(GraphicsCaptureDirtyRegionMode::ReportOnly);

        session.StartCapture()?;
        Ok(capture)
    }

    /// Unsubscribes the Closed callback, waits until any in-flight call has returned, then closes
    /// the session and the frame pool. The D3D device must still be alive (the caller drops it
    /// afterwards). Safe to call more than once.
    pub fn shutdown(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        self.callback_stop.store(true, Ordering::Release);
        if let Some(token) = self.closed_token.take() {
            let _ = self.item.RemoveClosed(token);
        }
        let deadline = Instant::now() + Duration::from_millis(500);
        while self.callback_entered.load(Ordering::Acquire) != 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        if let Some(frame) = self.held.take() {
            let _ = frame.Close();
        }
        // Stop production first. The pool only has a couple of buffers; draining without
        // closing the session can spin if a new frame arrives every iteration.
        if let Err(err) = self.session.Close() {
            log::debug!("closing WGC session: {err}");
        }
        for _ in 0..8 {
            let Ok(frame) = self.pool.TryGetNextFrame() else { break };
            let _ = frame.Close();
        }
        if let Err(err) = self.pool.Close() {
            log::debug!("closing WGC frame pool: {err}");
        }
    }

    pub fn size(&self) -> (u32, u32) {
        (self.pool_size.Width as u32, self.pool_size.Height as u32)
    }

    /// The monitor was disconnected or the capture was stopped by the system.
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }

    /// Share of the screen (0..=1) that a frame's dirty regions cover; 1 when Windows can't say.
    fn changed_share(&self, frame: &Direct3D11CaptureFrame) -> f32 {
        let Ok(regions) = frame.DirtyRegions() else { return 1.0 };
        let Ok(count) = regions.Size() else { return 1.0 };
        let screen = (self.pool_size.Width.max(1) as f64) * (self.pool_size.Height.max(1) as f64);
        let area: f64 = (0..count)
            .filter_map(|i| regions.GetAt(i).ok())
            .map(|r| f64::from(r.Width.max(0)) * f64::from(r.Height.max(0)))
            .sum();
        (area / screen).min(1.0) as f32
    }

    /// Picks up new frames, keeping only the newest one (unconverted) until `take_frame`.
    /// Returns the share of the screen that changed, or None when nothing new arrived.
    pub fn poll(&mut self, gpu: &Gpu) -> windows::core::Result<Option<f32>> {
        let mut changed = None::<f32>;
        while let Ok(frame) = self.pool.TryGetNextFrame() {
            *changed.get_or_insert(0.0) += self.changed_share(&frame);
            let content = match frame.ContentSize() {
                Ok(content) => content,
                Err(err) => {
                    let _ = frame.Close();
                    return Err(err);
                }
            };
            // Return checked-out surfaces before replacing their pool's buffers.
            if content.Width != self.pool_size.Width || content.Height != self.pool_size.Height {
                if let Some(old) = self.held.take() {
                    let _ = old.Close();
                }
                let _ = frame.Close();
                drop(frame);
                self.pool.Recreate(&gpu.winrt, FORMAT, POOL_BUFFERS, content)?;
                self.pool_size = content;
                gpu.flush();
                gpu.log_restart_vram("WGC frame pool resized");
                return Ok(Some(1.0));
            }
            if let Some(old) = self.held.replace(frame) {
                let _ = old.Close();
            }
        }
        Ok(changed.map(|c| c.min(1.0)))
    }

    pub fn has_frame(&self) -> bool {
        self.held.is_some()
    }

    /// Hands the held frame and its visible size to `use_frame`, then releases it.
    pub fn take_frame(
        &mut self,
        use_frame: impl FnOnce(&ID3D11Texture2D, u32, u32) -> windows::core::Result<()>,
    ) -> windows::core::Result<bool> {
        let Some(frame) = self.held.take() else { return Ok(false) };
        let result = (|| {
            let content = frame.ContentSize()?;
            let surface = frame.Surface()?;
            let texture: ID3D11Texture2D = unsafe { surface.cast::<IDirect3DDxgiInterfaceAccess>()?.GetInterface()? };
            let desc_size = {
                let mut desc = Default::default();
                unsafe { texture.GetDesc(&mut desc) };
                (desc.Width as i32, desc.Height as i32)
            };
            let width = content.Width.clamp(1, desc_size.0) as u32;
            let height = content.Height.clamp(1, desc_size.1) as u32;
            use_frame(&texture, width, height)
        })();
        let _ = frame.Close();
        result.map(|()| true)
    }
}

impl Drop for ScreenCapture {
    fn drop(&mut self) {
        self.shutdown();
    }
}
