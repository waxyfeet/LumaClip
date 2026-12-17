use crate::display::query_monitor_color_epoch;
use crate::gpu_pipeline::GpuDeviceContext;
use anyhow::{anyhow, Context, Result};
use lumaclip_core::ColorSpaceEpoch;
use std::time::{Duration, Instant};
use windows::core::{IInspectable, Interface};
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem,
    GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HWND, RO_E_CLOSED, S_OK};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Texture2D, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET,
};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};

const COLOR_POLL_INTERVAL: Duration = Duration::from_millis(500);

struct RoInitGuard(bool);

impl Drop for RoInitGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                RoUninitialize();
            }
        }
    }
}

struct FrameCloseGuard(Option<Direct3D11CaptureFrame>);

impl FrameCloseGuard {
    fn get(&self) -> &Direct3D11CaptureFrame {
        self.0.as_ref().expect("frame guard populated")
    }
}

impl Drop for FrameCloseGuard {
    fn drop(&mut self) {
        if let Some(frame) = self.0.take() {
            let _ = frame.Close();
        }
    }
}

/// Primary Game-Window capturer using Windows 11 `Windows.Graphics.Capture` (WGC).
///
/// Key properties:
/// - Zero DLL injection (100% anti-cheat safe).
/// - `IsBorderRequired(false)` disables the Windows yellow capture border on Win11.
/// - Continues capturing borderless games directly from DWM even while you alt-tab
///   to Discord or Chrome on the same monitor!
/// - Uses `R16G16B16A16Float` (scRGB linear FP16) when the game's monitor is in HDR mode.
pub struct WgcWindowCapturer {
    gpu: GpuDeviceContext,
    hwnd: HWND,
    winrt_device: IDirect3DDevice,
    _item: GraphicsCaptureItem,
    frame_pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    latest_texture: Option<ID3D11Texture2D>,
    last_size: SizeInt32,
    color_epoch: ColorSpaceEpoch,
    pixel_format: DirectXPixelFormat,
    last_color_poll: Instant,
    // Declared last so WinRT objects drop before RoUninitialize()
    _ro_guard: RoInitGuard,
}

impl WgcWindowCapturer {
    pub fn attach(gpu: GpuDeviceContext, hwnd: HWND, capture_cursor: bool) -> Result<Self> {
        let ro_guard = RoInitGuard(unsafe { RoInitialize(RO_INIT_MULTITHREADED).is_ok() });

        let color_epoch = query_monitor_color_epoch(&gpu.adapter, hwnd).unwrap_or_else(|e| {
            tracing::warn!("Could not read the monitor's HDR state, recording as SDR: {e:#}");
            ColorSpaceEpoch::SdrRec709
        });
        let pixel_format = if color_epoch.is_hdr() {
            DirectXPixelFormat::R16G16B16A16Float
        } else {
            DirectXPixelFormat::B8G8R8A8UIntNormalized
        };

        let dxgi_device: IDXGIDevice = gpu
            .device
            .cast()
            .context("Failed to cast ID3D11Device to IDXGIDevice")?;
        let inspectable: IInspectable = unsafe {
            CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device)
                .context("CreateDirect3D11DeviceFromDXGIDevice failed")?
        };
        let winrt_device: IDirect3DDevice = inspectable
            .cast()
            .context("Failed to cast to WinRT IDirect3DDevice")?;

        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .context("Failed to get IGraphicsCaptureItemInterop factory")?;
        let item: GraphicsCaptureItem = unsafe {
            interop
                .CreateForWindow(hwnd)
                .context("WGC CreateForWindow failed for target game HWND")?
        };

        let size = item.Size().context("Failed to query WGC item size")?;
        if size.Width < 128 || size.Height < 128 {
            return Err(anyhow!(
                "Target window has invalid or minimized dimensions ({}x{})",
                size.Width,
                size.Height
            ));
        }

        let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt_device,
            pixel_format,
            2,
            size,
        )
        .context("Direct3D11CaptureFramePool::CreateFreeThreaded failed")?;

        let session = frame_pool
            .CreateCaptureSession(&item)
            .context("CreateCaptureSession failed")?;

        // Disable yellow capture border on Windows 11 (best-effort if unsupported)
        let _ = session.SetIsBorderRequired(false);
        let _ = session.SetIsCursorCaptureEnabled(capture_cursor);

        session
            .StartCapture()
            .context("GraphicsCaptureSession::StartCapture failed")?;

        tracing::info!(
            "WGC attached to HWND {:?}: {}x{} ({:?})",
            hwnd,
            size.Width,
            size.Height,
            pixel_format
        );

        Ok(Self {
            gpu,
            hwnd,
            winrt_device,
            _item: item,
            frame_pool,
            session,
            latest_texture: None,
            last_size: size,
            color_epoch,
            pixel_format,
            last_color_poll: Instant::now(),
            _ro_guard: ro_guard,
        })
    }

    pub fn color_epoch(&self) -> ColorSpaceEpoch {
        self.color_epoch
    }

    pub fn pixel_format(&self) -> DirectXPixelFormat {
        self.pixel_format
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (
            self.last_size.Width.max(2) as u32,
            self.last_size.Height.max(2) as u32,
        )
    }

    fn is_fatal_wgc_error(&self, err: &windows::core::Error) -> bool {
        if unsafe { self.gpu.device.GetDeviceRemovedReason().is_err() } {
            return true;
        }
        let code = err.code();
        code == DXGI_ERROR_DEVICE_REMOVED
            || code == DXGI_ERROR_DEVICE_RESET
            || code == RO_E_CLOSED
    }

    /// Re-checks whether the monitor toggled SDR <-> HDR and recreates the WGC frame pool cleanly.
    /// Returns `true` if a color-space epoch transition occurred.
    pub fn check_color_space_transition(&mut self) -> bool {
        if let Ok(new_epoch) = query_monitor_color_epoch(&self.gpu.adapter, self.hwnd) {
            if new_epoch.is_hdr() != self.color_epoch.is_hdr() {
                tracing::info!(
                    "WGC detected monitor HDR transition: {} -> {}",
                    self.color_epoch.is_hdr(),
                    new_epoch.is_hdr()
                );
                let new_pixel_format = if new_epoch.is_hdr() {
                    DirectXPixelFormat::R16G16B16A16Float
                } else {
                    DirectXPixelFormat::B8G8R8A8UIntNormalized
                };
                if let Err(e) = self.frame_pool.Recreate(
                    &self.winrt_device,
                    new_pixel_format,
                    2,
                    self.last_size,
                ) {
                    tracing::warn!("WGC Recreate failed during color-space transition: {e:#}");
                    return false;
                }
                self.color_epoch = new_epoch;
                self.pixel_format = new_pixel_format;
                // Clear stale pre-transition texture so we never encode old-epoch pixels
                self.latest_texture = None;
                return true;
            }
            self.color_epoch = new_epoch;
        }
        false
    }

    /// Drains all queued WGC frames, keeping only the newest valid VRAM `ID3D11Texture2D`.
    /// Polls live monitor HDR transitions every ~500 ms; ignores minimized / `< 128x128` frames;
    /// returns `Ok(None)` on transient mode-switch errors; always closes every dequeued frame;
    /// and propagates fatal device-removed / closed-session errors.
    pub fn acquire_latest_texture(&mut self) -> Result<Option<ID3D11Texture2D>> {
        if self.last_color_poll.elapsed() >= COLOR_POLL_INTERVAL {
            self.last_color_poll = Instant::now();
            if self.check_color_space_transition() {
                return Ok(None);
            }
        }

        let mut newest_frame: Option<(FrameCloseGuard, SizeInt32)> = None;

        loop {
            match self.frame_pool.TryGetNextFrame() {
                Ok(frame) => {
                    let guard = FrameCloseGuard(Some(frame));
                    let content_size = match guard.get().ContentSize() {
                        Ok(sz) => sz,
                        Err(e) => {
                            tracing::debug!("WGC frame.ContentSize failed: {e}");
                            continue;
                        }
                    };
                    if content_size.Width < 128 || content_size.Height < 128 {
                        // Window minimized or transient tiny resize; retain last valid texture
                        continue;
                    }
                    newest_frame = Some((guard, content_size));
                }
                Err(e) if e.code() == S_OK => {
                    // Queue is empty (S_OK with null frame)
                    break;
                }
                Err(e) => {
                    drop(newest_frame);
                    if self.is_fatal_wgc_error(&e) {
                        return Err(anyhow!(e)).context("WGC TryGetNextFrame failed");
                    }
                    tracing::debug!("WGC transient TryGetNextFrame error ({e}) — skipping frame");
                    return Ok(None);
                }
            }
        }

        if let Some((guard, content_size)) = newest_frame {
            let surface = match guard.get().Surface() {
                Ok(s) => s,
                Err(e) => {
                    if self.is_fatal_wgc_error(&e) {
                        return Err(anyhow!(e)).context("WGC frame.Surface failed");
                    }
                    tracing::debug!("WGC transient frame.Surface error ({e}) — skipping frame");
                    return Ok(None);
                }
            };
            let access: IDirect3DDxgiInterfaceAccess = surface
                .cast()
                .context("WGC surface cast to IDirect3DDxgiInterfaceAccess failed")?;
            let tex: ID3D11Texture2D = unsafe {
                access
                    .GetInterface()
                    .context("WGC GetInterface::<ID3D11Texture2D> failed")?
            };

            if content_size.Width != self.last_size.Width
                || content_size.Height != self.last_size.Height
            {
                if let Err(e) = self.frame_pool.Recreate(
                    &self.winrt_device,
                    self.pixel_format,
                    2,
                    content_size,
                ) {
                    if self.is_fatal_wgc_error(&e) {
                        return Err(anyhow!(e)).context("WGC frame_pool.Recreate failed on resize");
                    }
                    tracing::debug!("WGC transient Recreate error on resize ({e}) — skipping frame");
                    return Ok(None);
                }
            }

            let src_desc = self.copy_to_latched(&tex)?;
            self.last_size = SizeInt32 {
                Width: content_size.Width.min(src_desc.Width as i32).max(2),
                Height: content_size.Height.min(src_desc.Height as i32).max(2),
            };
        }

        Ok(self.latest_texture.clone())
    }

    fn copy_to_latched(&mut self, src: &ID3D11Texture2D) -> Result<D3D11_TEXTURE2D_DESC> {
        unsafe {
            let mut src_desc = D3D11_TEXTURE2D_DESC::default();
            src.GetDesc(&mut src_desc);

            let needs_realloc = match self.latest_texture.as_ref() {
                None => true,
                Some(ex) => {
                    let mut ex_desc = D3D11_TEXTURE2D_DESC::default();
                    ex.GetDesc(&mut ex_desc);
                    ex_desc.Width != src_desc.Width
                        || ex_desc.Height != src_desc.Height
                        || ex_desc.Format != src_desc.Format
                }
            };

            if needs_realloc {
                let mut dst_desc = src_desc;
                dst_desc.BindFlags = D3D11_BIND_SHADER_RESOURCE.0 as u32;
                dst_desc.MiscFlags = 0;
                dst_desc.Usage = D3D11_USAGE_DEFAULT;
                dst_desc.CPUAccessFlags = 0;
                let mut dst = None;
                self.gpu.device.CreateTexture2D(&dst_desc, None, Some(&mut dst))?;
                self.latest_texture = dst;
            }

            if let Some(ref dst) = self.latest_texture {
                self.gpu.context.CopyResource(dst, src);
            }
            Ok(src_desc)
        }
    }
}

impl Drop for WgcWindowCapturer {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.frame_pool.Close();
    }
}
