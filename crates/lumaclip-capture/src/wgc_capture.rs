use crate::display::query_monitor_color_epoch;
use crate::gpu_pipeline::GpuDeviceContext;
use anyhow::{anyhow, Context, Result};
use lumaclip_core::ColorSpaceEpoch;
use std::time::{Duration, Instant};
use windows::core::{IInspectable, Interface};
use windows::Foundation::TimeSpan;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem,
    GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HWND, RO_E_CLOSED, S_OK};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Texture2D, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET,
};
use windows::Win32::System::Com::CoIncrementMTAUsage;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};

const COLOR_POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Keeps COM's multithreaded apartment alive until the process ends, whatever threads
/// come and go. Without it, the `RoUninitialize` of a dropped capturer can be the last
/// one in the process; COM then shuts down and unloads the libraries it loaded while
/// their own worker threads are still running, and the process dies with an access
/// violation in code that is no longer there. (Seen in this crate's tests, about one run
/// in eight, where no other thread keeps COM up; the Studio app's main thread does.)
fn keep_com_loaded() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // The cookie is never given back: that is the point.
        if let Err(e) = unsafe { CoIncrementMTAUsage() } {
            tracing::debug!("CoIncrementMTAUsage failed ({e}); COM may unload with the last capturer");
        }
    });
}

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

/// A frame Windows delivered, kept open so that its texture can be read in place.
/// Windows does not write to a frame's buffer until the frame is closed.
struct HeldFrame {
    texture: ID3D11Texture2D,
    _frame: FrameCloseGuard,
}

/// The frame pool has two buffers: the frame being held, and one for Windows to deliver
/// the next frame into. While that second one waits to be taken, Windows delivers no
/// more, so a game that runs faster than the recording costs one frame copy (made by
/// Windows) per recorded frame and not one per frame of the game. A picture Windows could
/// not deliver for want of a buffer is not lost: it arrives as soon as one is free, also
/// when the window has stopped changing (the test
/// `the_picture_a_window_stops_on_arrives_after_two_changes_in_one_tick` holds Windows
/// to that).
const FRAME_POOL_BUFFERS: i32 = 2;

/// The shortest time Windows is asked to leave between two delivered frames: half the
/// recording's frame time. Half and not the whole, because Windows delivers on the
/// display's refresh: with the whole frame time a 60 FPS recording of a 144 Hz game would
/// get every third refresh (48 a second) instead of at least 60.
fn min_update_interval(fps: u32) -> TimeSpan {
    TimeSpan {
        // In units of 100 ns.
        Duration: 10_000_000 / (2 * i64::from(fps.clamp(15, 240))),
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
/// - The newest frame is read where Windows put it: no copy of it is made here.
pub struct WgcWindowCapturer {
    gpu: GpuDeviceContext,
    hwnd: HWND,
    winrt_device: IDirect3DDevice,
    _item: GraphicsCaptureItem,
    frame_pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    /// The newest frame, kept open until a newer one takes its place.
    held: Option<HeldFrame>,
    /// A copy of the newest frame, for the two cases in which a frame cannot be held: its
    /// buffer was not made for a shader to read, or it was made for another size than the
    /// window has now (the pool is rebuilt right after it).
    latched_copy: Option<ID3D11Texture2D>,
    /// See [`Self::frame_serial`].
    frame_serial: u64,
    /// Whether it has been logged how this capture's frames are read (in place or copied).
    logged_frame_path: bool,
    /// The size of the picture handed out last.
    last_size: SizeInt32,
    /// The size the pool's buffers were last made for.
    pool_size: SizeInt32,
    color_epoch: ColorSpaceEpoch,
    pixel_format: DirectXPixelFormat,
    last_color_poll: Instant,
    // Declared last so WinRT objects drop before RoUninitialize()
    _ro_guard: RoInitGuard,
}

impl WgcWindowCapturer {
    /// `target_fps`: the recording's frame rate; Windows is asked not to deliver frames
    /// much faster than that (see [`Self::set_target_fps`]).
    pub fn attach(
        gpu: GpuDeviceContext,
        hwnd: HWND,
        capture_cursor: bool,
        target_fps: u32,
    ) -> Result<Self> {
        keep_com_loaded();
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
            FRAME_POOL_BUFFERS,
            size,
        )
        .context("Direct3D11CaptureFramePool::CreateFreeThreaded failed")?;

        let session = frame_pool
            .CreateCaptureSession(&item)
            .context("CreateCaptureSession failed")?;

        // Disable yellow capture border on Windows 11 (best-effort if unsupported)
        let _ = session.SetIsBorderRequired(false);
        let _ = session.SetIsCursorCaptureEnabled(capture_cursor);
        let rate_limited = apply_min_update_interval(&session, target_fps);

        session
            .StartCapture()
            .context("GraphicsCaptureSession::StartCapture failed")?;

        tracing::info!(
            "WGC attached to HWND {:?}: {}x{} ({:?}), {}",
            hwnd,
            size.Width,
            size.Height,
            pixel_format,
            if rate_limited {
                "frame delivery limited to the recording's rate"
            } else {
                "this Windows version cannot limit frame delivery"
            }
        );

        Ok(Self {
            gpu,
            hwnd,
            winrt_device,
            _item: item,
            frame_pool,
            session,
            held: None,
            latched_copy: None,
            frame_serial: 0,
            logged_frame_path: false,
            last_size: size,
            pool_size: size,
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

    /// A number that changes whenever [`Self::acquire_latest_texture`] hands out another
    /// image than the time before, and stays the same while it hands out the same one
    /// (the game has not shown a new frame). Never equal to a number from another capturer.
    pub fn frame_serial(&self) -> u64 {
        self.frame_serial
    }

    /// The recording's frame rate changed: adjust how often Windows may deliver frames.
    /// Does nothing on a Windows version without that setting (before Windows 11 24H2).
    pub fn set_target_fps(&mut self, fps: u32) {
        apply_min_update_interval(&self.session, fps);
    }

    /// The texture holding the newest image: the held frame's own, or the copy.
    fn current_texture(&self) -> Option<ID3D11Texture2D> {
        self.held
            .as_ref()
            .map(|held| held.texture.clone())
            .or_else(|| self.latched_copy.clone())
    }

    /// Lets go of every frame: the held one is closed, which gives its buffer back to
    /// Windows, and the copy is freed.
    fn release_frames(&mut self) {
        self.held = None;
        self.latched_copy = None;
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
                // Let go of the old frames first: the pool's buffers are replaced, and
                // old-epoch pixels must never be encoded into the new epoch.
                self.release_frames();
                if let Err(e) = self.frame_pool.Recreate(
                    &self.winrt_device,
                    new_pixel_format,
                    FRAME_POOL_BUFFERS,
                    self.pool_size,
                ) {
                    tracing::warn!("WGC Recreate failed during color-space transition: {e:#}");
                    return false;
                }
                self.color_epoch = new_epoch;
                self.pixel_format = new_pixel_format;
                return true;
            }
            self.color_epoch = new_epoch;
        }
        false
    }

    /// Takes the frames Windows has queued and hands out the texture of the newest valid
    /// one. That frame is kept open and its texture is Windows' own buffer: it stays valid
    /// and unchanged until a later call brings a newer frame, so it must be read before the
    /// next call. With no new frame the same texture is handed out again, and
    /// [`Self::frame_serial`] stays the same.
    /// Polls live monitor HDR transitions every ~500 ms; ignores minimized / `< 128x128` frames;
    /// returns `Ok(None)` on transient mode-switch errors; and propagates fatal
    /// device-removed / closed-session errors.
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

            let mut src_desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { tex.GetDesc(&mut src_desc) };
            let buffer_size = SizeInt32 {
                Width: src_desc.Width as i32,
                Height: src_desc.Height as i32,
            };
            // The part of the buffer that shows the window. One that has just shrunk leaves
            // the rest of a buffer of the old size as it was; one that has just grown does
            // not fit into it.
            let visible_size = SizeInt32 {
                Width: content_size.Width.min(buffer_size.Width).max(2),
                Height: content_size.Height.min(buffer_size.Height).max(2),
            };
            let shows_the_window_only = content_size == buffer_size;
            // Compared with the pool and not with the picture before this one: a window that
            // was larger for a single picture has its old size again, but its buffers have not.
            let needs_other_buffers = content_size != self.pool_size;
            let readable_in_place =
                src_desc.BindFlags & (D3D11_BIND_SHADER_RESOURCE.0 as u32) != 0;

            if !self.logged_frame_path {
                self.logged_frame_path = true;
                if readable_in_place {
                    tracing::info!("WGC frames are read in place (no copy of each frame)");
                } else {
                    tracing::warn!(
                        "WGC frame buffers cannot be read by a shader here (bind flags {:#x}); each frame is copied first",
                        src_desc.BindFlags
                    );
                }
            }

            if readable_in_place && shows_the_window_only {
                // Keep this frame open and read its texture where it is. The frame held
                // until now is closed by being replaced, which gives its buffer back to
                // Windows; everything that read it was queued a whole frame time ago.
                self.latched_copy = None;
                self.held = Some(HeldFrame {
                    texture: tex,
                    _frame: guard,
                });
                self.last_size = visible_size;
                self.frame_serial = crate::next_frame_serial();
            } else {
                // Copy this one frame and close it, as every frame was up to 1.1.0.
                self.held = None;
                copy_visible(&self.gpu, &tex, &src_desc, visible_size, &mut self.latched_copy)?;
                // The copy is the picture handed out from here on, whatever happens to
                // the pool below, so it gets its size and its number now. (If the rebuild
                // fails, the pool's size stays as it was and the next frame tries again.)
                self.last_size = visible_size;
                self.frame_serial = crate::next_frame_serial();
                drop(tex);
                drop(guard);
                if needs_other_buffers {
                    // The frame is closed before the pool's buffers are replaced.
                    if let Err(e) = self.frame_pool.Recreate(
                        &self.winrt_device,
                        self.pixel_format,
                        FRAME_POOL_BUFFERS,
                        content_size,
                    ) {
                        if self.is_fatal_wgc_error(&e) {
                            return Err(anyhow!(e))
                                .context("WGC frame_pool.Recreate failed on resize");
                        }
                        tracing::debug!(
                            "WGC transient Recreate error on resize ({e}) — skipping frame"
                        );
                        return Ok(None);
                    }
                    self.pool_size = content_size;
                }
            }
        }

        Ok(self.current_texture())
    }
}

/// Copies the top left part of `src` into `copy`, which becomes a texture of just that size.
fn copy_visible(
    gpu: &GpuDeviceContext,
    src: &ID3D11Texture2D,
    src_desc: &D3D11_TEXTURE2D_DESC,
    size: SizeInt32,
    copy: &mut Option<ID3D11Texture2D>,
) -> Result<()> {
    let (width, height) = (size.Width as u32, size.Height as u32);
    unsafe {
        let needs_realloc = match copy.as_ref() {
            None => true,
            Some(ex) => {
                let mut ex_desc = D3D11_TEXTURE2D_DESC::default();
                ex.GetDesc(&mut ex_desc);
                ex_desc.Width != width
                    || ex_desc.Height != height
                    || ex_desc.Format != src_desc.Format
            }
        };

        if needs_realloc {
            let mut dst_desc = *src_desc;
            dst_desc.Width = width;
            dst_desc.Height = height;
            dst_desc.BindFlags = D3D11_BIND_SHADER_RESOURCE.0 as u32;
            dst_desc.MiscFlags = 0;
            dst_desc.Usage = D3D11_USAGE_DEFAULT;
            dst_desc.CPUAccessFlags = 0;
            *copy = None;
            gpu.device.CreateTexture2D(&dst_desc, None, Some(copy))?;
        }

        if let Some(dst) = copy {
            let visible = D3D11_BOX { left: 0, top: 0, front: 0, right: width, bottom: height, back: 1 };
            gpu.context.CopySubresourceRegion(&*dst, 0, 0, 0, 0, src, 0, Some(&visible));
        }
        Ok(())
    }
}

/// Asks Windows not to deliver frames more often than [`min_update_interval`] allows.
/// `false` where Windows has no such setting (before Windows 11 24H2); capture then works
/// as it always did, limited only by the two-buffer pool.
fn apply_min_update_interval(session: &GraphicsCaptureSession, fps: u32) -> bool {
    match session.SetMinUpdateInterval(min_update_interval(fps)) {
        Ok(()) => true,
        Err(e) => {
            tracing::debug!("WGC MinUpdateInterval is not available ({e})");
            false
        }
    }
}

impl Drop for WgcWindowCapturer {
    fn drop(&mut self) {
        // Frames first, then the session and the pool they came from.
        self.release_frames();
        let _ = self.session.Close();
        let _ = self.frame_pool.Close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_may_arrive_at_twice_the_recording_rate_and_no_faster() {
        // 100 ns units: 60 FPS -> 8.33 ms, 120 FPS -> 4.17 ms.
        assert_eq!(min_update_interval(60).Duration, 83_333);
        assert_eq!(min_update_interval(120).Duration, 41_666);
        // Out-of-range rates are clamped like the pacer clamps them (15..=240).
        assert_eq!(min_update_interval(0).Duration, min_update_interval(15).Duration);
        assert_eq!(min_update_interval(1000).Duration, min_update_interval(240).Duration);
        // Never under a millisecond, where the setting is known to misbehave.
        assert!(min_update_interval(240).Duration >= 10_000);
    }

    #[test]
    fn a_60_fps_recording_gets_at_least_60_frames_from_any_common_display() {
        // Windows delivers on a refresh of the display, the first one at or after the
        // interval. The frames per second that leaves must cover the recording's.
        let interval = min_update_interval(60).Duration as f64 / 10_000_000.0;
        for hz in [60.0_f64, 75.0, 100.0, 120.0, 144.0, 165.0, 240.0, 360.0] {
            let refresh = 1.0 / hz;
            let refreshes_between = (interval / refresh - 1e-9).ceil().max(1.0);
            let delivered_per_sec = 1.0 / (refreshes_between * refresh);
            assert!(delivered_per_sec >= 60.0 - 1e-6, "{hz} Hz gives {delivered_per_sec:.1}");
        }
    }

    /// Needs an NVIDIA adapter, no window and no screen.
    #[test]
    fn the_first_picture_of_a_window_that_has_shrunk_shows_the_window_only() {
        use crate::cursor_overlay::test_support::read_back;
        use windows::Win32::Graphics::Direct3D11::{D3D11_SUBRESOURCE_DATA, D3D11_USAGE_DEFAULT};
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

        let Ok(gpu) = GpuDeviceContext::create_nvidia() else {
            return eprintln!("skipped: no NVIDIA adapter");
        };
        // A buffer of 64x48 in which the window has shrunk to 33x20: the rest is left over.
        let (window, left_over) = (0xFF20_40C8u32, 0xFFFF_FFFFu32);
        let pixels: Vec<u32> = (0..64 * 48)
            .map(|i| if i % 64 < 33 && i / 64 < 20 { window } else { left_over })
            .collect();
        let desc = D3D11_TEXTURE2D_DESC {
            Width: 64,
            Height: 48,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        let data = D3D11_SUBRESOURCE_DATA {
            pSysMem: pixels.as_ptr() as *const _,
            SysMemPitch: 64 * 4,
            SysMemSlicePitch: 0,
        };
        let mut src = None;
        unsafe { gpu.device.CreateTexture2D(&desc, Some(&data), Some(&mut src)) }.unwrap();
        let src = src.unwrap();

        let mut copy = None;
        let size = SizeInt32 { Width: 33, Height: 20 };
        copy_visible(&gpu, &src, &desc, size, &mut copy).expect("copy");
        let shown = copy.clone().unwrap();
        let mut shown_desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { shown.GetDesc(&mut shown_desc) };
        assert_eq!((shown_desc.Width, shown_desc.Height), (33, 20));
        let bytes = read_back(&gpu.device, &gpu.context, &shown, 4);
        assert_eq!(bytes.len(), 33 * 20 * 4);
        assert!(bytes.chunks_exact(4).all(|px| px == window.to_le_bytes()));

        // The next picture of that size goes into the same texture.
        copy_visible(&gpu, &src, &desc, size, &mut copy).expect("copy");
        assert_eq!(copy.unwrap().as_raw(), shown.as_raw());
    }

    // ---- A real capture of a window this test owns ---------------------------------

    use crate::frame_grab::PendingFrameGrab;
    use crate::gpu_pipeline::ColorConvertPipeline;
    use lumaclip_core::RawPixelFormat;
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicU32, Ordering};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{COLORREF, HINSTANCE, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, InvalidateRect,
        UpdateWindow, PAINTSTRUCT,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect,
        PeekMessageW, RegisterClassW, SetWindowPos, TranslateMessage, UnregisterClassW,
        HWND_BOTTOM, MSG, PM_REMOVE, SWP_NOACTIVATE, SWP_SHOWWINDOW, WM_ERASEBKGND, WM_PAINT,
        WNDCLASSW, WS_EX_NOACTIVATE, WS_POPUP,
    };

    /// The colour the test window paints itself in, as a `COLORREF` (0x00BBGGRR).
    static TEST_WINDOW_COLOUR: AtomicU32 = AtomicU32::new(0);

    /// The tests with a window share its colour and its window class, so they take turns.
    static ONE_TEST_WINDOW_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn test_window_turn() -> std::sync::MutexGuard<'static, ()> {
        // A test that failed while it had its turn must not fail the next one too.
        ONE_TEST_WINDOW_AT_A_TIME.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn colorref(rgb: (u8, u8, u8)) -> u32 {
        u32::from(rgb.0) | (u32::from(rgb.1) << 8) | (u32::from(rgb.2) << 16)
    }

    unsafe extern "system" fn test_window_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut rect = RECT::default();
                let _ = GetClientRect(hwnd, &mut rect);
                let brush = CreateSolidBrush(COLORREF(TEST_WINDOW_COLOUR.load(Ordering::Relaxed)));
                FillRect(hdc, &rect, brush);
                let _ = DeleteObject(brush);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    /// A 320 x 240 window in one colour, shown below every other window. It never takes
    /// the keyboard and has no button on the taskbar.
    struct TestWindow {
        hwnd: HWND,
        class: Vec<u16>,
        instance: HINSTANCE,
    }

    impl TestWindow {
        fn create(rgb: (u8, u8, u8)) -> Option<Self> {
            TEST_WINDOW_COLOUR.store(colorref(rgb), Ordering::Relaxed);
            let class: Vec<u16> = format!("LumaClipCaptureTest{}\0", std::process::id())
                .encode_utf16()
                .collect();
            unsafe {
                let instance: HINSTANCE = GetModuleHandleW(None).ok()?.into();
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(test_window_proc),
                    hInstance: instance,
                    lpszClassName: PCWSTR(class.as_ptr()),
                    ..Default::default()
                };
                if RegisterClassW(&wc) == 0 {
                    return None;
                }
                let hwnd = match CreateWindowExW(
                    WS_EX_NOACTIVATE,
                    PCWSTR(class.as_ptr()),
                    PCWSTR(class.as_ptr()),
                    WS_POPUP,
                    48,
                    48,
                    320,
                    240,
                    None,
                    None,
                    instance,
                    None,
                ) {
                    Ok(hwnd) => hwnd,
                    Err(_) => {
                        let _ = UnregisterClassW(PCWSTR(class.as_ptr()), instance);
                        return None;
                    }
                };
                let window = Self { hwnd, class, instance };
                let _ = SetWindowPos(
                    hwnd,
                    HWND_BOTTOM,
                    48,
                    48,
                    320,
                    240,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
                window.pump();
                Some(window)
            }
        }

        /// Lets the window handle what Windows has sent it (painting, above all).
        fn pump(&self) {
            unsafe {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, self.hwnd, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }

        fn repaint(&self, rgb: (u8, u8, u8)) {
            TEST_WINDOW_COLOUR.store(colorref(rgb), Ordering::Relaxed);
            unsafe {
                let _ = InvalidateRect(self.hwnd, None, false);
                let _ = UpdateWindow(self.hwnd);
            }
            self.pump();
        }
    }

    impl Drop for TestWindow {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
                let _ = UnregisterClassW(PCWSTR(self.class.as_ptr()), self.instance);
            }
        }
    }

    /// The pixel in the middle of `tex`, as its bytes in video memory.
    fn middle_pixel(
        gpu: &GpuDeviceContext,
        tex: &ID3D11Texture2D,
        size: (u32, u32),
    ) -> (RawPixelFormat, Vec<u8>) {
        let frame = PendingFrameGrab::begin(gpu, tex, size.0, size.1)
            .expect("queue a copy of the captured frame")
            .finish()
            .expect("read the captured frame");
        let bpp = frame.format.bytes_per_pixel();
        let at = ((frame.height / 2) * frame.width + frame.width / 2) as usize * bpp;
        (frame.format, frame.data[at..at + bpp].to_vec())
    }

    /// Captures a window of this test's own with the real Windows capture and checks what
    /// the recorder relies on: a still window gives the same frame and the same number
    /// again, a repainted one gives another number and the new picture, the frames can be
    /// converted and grabbed where Windows put them, and Windows took the rate limit.
    /// Skipped without an NVIDIA adapter or where the window cannot be captured.
    #[test]
    fn a_window_is_captured_frame_by_frame_without_copying() {
        let _turn = test_window_turn();
        let Ok(gpu) = GpuDeviceContext::create_nvidia() else {
            eprintln!("skipped: no NVIDIA adapter");
            return;
        };
        let colours: [(u8, u8, u8); 6] = [
            (200, 40, 40),
            (40, 200, 40),
            (40, 40, 200),
            (220, 220, 40),
            (30, 30, 30),
            (240, 240, 240),
        ];
        let Some(window) = TestWindow::create(colours[0]) else {
            eprintln!("skipped: could not create a window to capture");
            return;
        };
        let mut cap = match WgcWindowCapturer::attach(gpu.clone(), window.hwnd, false, 60) {
            Ok(cap) => cap,
            Err(e) => {
                eprintln!("skipped: the test window cannot be captured here ({e:#})");
                return;
            }
        };

        // The rate limit, where this Windows has the setting (11 24H2 and later).
        match cap.session.MinUpdateInterval() {
            Ok(interval) => {
                assert_eq!(interval.Duration, min_update_interval(60).Duration);
                cap.set_target_fps(120);
                let faster = cap.session.MinUpdateInterval().expect("read back the interval");
                assert_eq!(faster.Duration, min_update_interval(120).Duration);
                cap.set_target_fps(60);
                eprintln!("rate limit: Windows delivers a frame at most every 8.3 ms");
            }
            Err(e) => eprintln!("rate limit: not available on this Windows ({e})"),
        }

        // 1. The first frame.
        let started = Instant::now();
        let mut current = None;
        while started.elapsed() < Duration::from_secs(3) {
            window.pump();
            current = cap.acquire_latest_texture().expect("acquire");
            if current.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(8));
        }
        let Some(mut tex) = current else {
            eprintln!("not checked: Windows delivered no frame for the test window in 3 s");
            return;
        };
        assert_ne!(cap.frame_serial(), 0, "a frame was handed out without a number");

        // 2. Nothing changes in the window: after the frames from its first painting, the
        //    same texture comes back under the same number.
        let started = Instant::now();
        let mut still_since = Instant::now();
        let mut serial = cap.frame_serial();
        while still_since.elapsed() < Duration::from_millis(300) {
            if started.elapsed() > Duration::from_secs(4) {
                eprintln!("not checked: the still test window kept producing new frames");
                return;
            }
            std::thread::sleep(Duration::from_millis(8));
            window.pump();
            let again = cap
                .acquire_latest_texture()
                .expect("acquire")
                .expect("a frame once handed out stays available");
            if cap.frame_serial() != serial {
                serial = cap.frame_serial();
                still_since = Instant::now();
            } else {
                assert_eq!(again.as_raw(), tex.as_raw(), "same number, another texture");
            }
            tex = again;
        }

        let size = cap.dimensions();
        let mut pipe =
            ColorConvertPipeline::new(gpu.clone(), size.0, size.1, true).expect("pipeline");
        let (format, mut shown) = middle_pixel(&gpu, &tex, size);
        if format == RawPixelFormat::Bgra8 {
            let (r, g, b) = colours[0];
            assert_eq!(&shown[..3], &[b, g, r], "the first colour, as captured");
        }

        // 3. Repaint a few times: every time a new number, and the new picture in it.
        let in_place = cap.held.is_some();
        let mut buffers: HashSet<usize> = HashSet::new();
        buffers.insert(tex.as_raw() as usize);
        let mut new_frames = 0;
        for &colour in &colours[1..] {
            window.repaint(colour);
            let started = Instant::now();
            let mut arrived = false;
            while started.elapsed() < Duration::from_secs(2) {
                window.pump();
                let now = cap
                    .acquire_latest_texture()
                    .expect("acquire")
                    .expect("a frame once handed out stays available");
                if cap.frame_serial() != serial {
                    serial = cap.frame_serial();
                    new_frames += 1;
                    buffers.insert(now.as_raw() as usize);
                    // What the recorder does with a new frame: convert it for the encoder.
                    pipe.convert(&now, cap.color_epoch(), false)
                        .expect("convert the captured frame where Windows put it");
                    let (_, px) = middle_pixel(&gpu, &now, size);
                    if px != shown {
                        if format == RawPixelFormat::Bgra8 {
                            let (r, g, b) = colour;
                            assert_eq!(&px[..3], &[b, g, r], "the repainted colour, as captured");
                        }
                        shown = px;
                        arrived = true;
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(4));
            }
            assert!(arrived, "the repainted window ({colour:?}) never arrived as a new frame");
        }

        if in_place {
            assert!(cap.latched_copy.is_none(), "frames read in place need no copy");
            assert!(
                buffers.len() <= FRAME_POOL_BUFFERS as usize,
                "{} different textures came out of a pool of {FRAME_POOL_BUFFERS}",
                buffers.len()
            );
            eprintln!(
                "window capture: {new_frames} new frames read in place from {} buffers ({format:?})",
                buffers.len()
            );
        } else {
            eprintln!(
                "window capture: {new_frames} new frames, each copied first: this Windows hands out buffers a shader cannot read ({format:?})"
            );
        }
        drop(cap);
    }

    /// A window that is larger for a single picture and then has its old size again: a game on
    /// its way to full screen that turns back. The buffers made for the large picture have to
    /// go as well. Read as a whole they show the window small in a corner, and they would for
    /// as long as it keeps its size. Skipped like the test above.
    #[test]
    fn a_window_that_was_larger_for_one_picture_fills_the_picture_again() {
        let _turn = test_window_turn();
        let Ok(gpu) = GpuDeviceContext::create_nvidia() else {
            return eprintln!("skipped: no NVIDIA adapter");
        };
        let Some(window) = TestWindow::create((200, 40, 40)) else {
            return eprintln!("skipped: could not create a window to capture");
        };
        let mut cap = match WgcWindowCapturer::attach(gpu, window.hwnd, false, 60) {
            Ok(cap) => cap,
            Err(e) => return eprintln!("skipped: the test window cannot be captured here ({e:#})"),
        };
        let resize = |width, height| unsafe {
            SetWindowPos(window.hwnd, HWND_BOTTOM, 48, 48, width, height, SWP_NOACTIVATE).unwrap();
        };
        // Polls like the recorder, with a window that draws all the time as a game does, until
        // there is a new picture. Its size is the one the recorder is told.
        let mut shade = 0;
        let mut next_picture = |cap: &mut WgcWindowCapturer| {
            let serial = cap.frame_serial();
            for _ in 0..120 {
                shade = (shade + 20) % 200;
                window.repaint((40, 40, shade));
                std::thread::sleep(Duration::from_millis(16));
                let picture = cap.acquire_latest_texture().expect("acquire");
                if let Some(picture) = picture.filter(|_| cap.frame_serial() != serial) {
                    let mut desc = D3D11_TEXTURE2D_DESC::default();
                    unsafe { picture.GetDesc(&mut desc) };
                    assert_eq!((desc.Width, desc.Height), cap.dimensions(), "the picture's size");
                    return Some(cap.dimensions());
                }
            }
            None
        };

        for _ in 0..3 {
            for _ in 0..3 {
                if next_picture(&mut cap).is_none() {
                    return eprintln!("not checked: Windows delivered no frame for the test window");
                }
            }
            let read_in_place = cap.held.is_some();
            resize(640, 480);
            assert!(next_picture(&mut cap).is_some(), "no picture of the larger window");
            resize(320, 240);
            let pictures: Vec<_> = (0..6).map(|_| next_picture(&mut cap)).collect();
            assert_eq!(pictures.last(), Some(&Some((320, 240))), "{pictures:?}");
            // And it goes on without a copy of every frame.
            assert_eq!(cap.held.is_some(), read_in_place);
        }
    }

    /// A window that changes twice between two of the recorder's ticks and then stays
    /// still. With one buffer held and one free, Windows can deliver only the first of the
    /// two changes at once; the second has to arrive when a buffer is free again, or the
    /// recording would stay on a picture the window no longer shows. Skipped like the test
    /// above.
    #[test]
    fn the_picture_a_window_stops_on_arrives_after_two_changes_in_one_tick() {
        let _turn = test_window_turn();
        let Ok(gpu) = GpuDeviceContext::create_nvidia() else {
            eprintln!("skipped: no NVIDIA adapter");
            return;
        };
        let (first, second, last) = ((200u8, 40u8, 40u8), (40u8, 200u8, 40u8), (40u8, 40u8, 200u8));
        let Some(window) = TestWindow::create(first) else {
            eprintln!("skipped: could not create a window to capture");
            return;
        };
        let mut cap = match WgcWindowCapturer::attach(gpu.clone(), window.hwnd, false, 60) {
            Ok(cap) => cap,
            Err(e) => {
                eprintln!("skipped: the test window cannot be captured here ({e:#})");
                return;
            }
        };

        // Polls like the recorder, every 16 ms, until the window has been still for
        // 300 ms. Gives the middle pixel of the picture it then has.
        let settle = |cap: &mut WgcWindowCapturer| -> Option<Vec<u8>> {
            let started = Instant::now();
            let mut still_since = Instant::now();
            let mut serial = cap.frame_serial();
            let mut picture = None;
            while still_since.elapsed() < Duration::from_millis(300) {
                if started.elapsed() > Duration::from_secs(4) {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(16));
                window.pump();
                let tex = cap.acquire_latest_texture().expect("acquire");
                if cap.frame_serial() != serial {
                    serial = cap.frame_serial();
                    still_since = Instant::now();
                }
                picture = tex;
            }
            let tex = picture?;
            Some(middle_pixel(&gpu, &tex, cap.dimensions()).1)
        };

        // How each colour arrives in a captured frame (the bytes depend on SDR or HDR).
        let Some(px_first) = settle(&mut cap) else {
            eprintln!("not checked: Windows delivered no still frame for the test window");
            return;
        };
        window.repaint(second);
        let Some(px_second) = settle(&mut cap) else {
            eprintln!("not checked: the repainted test window did not come to rest");
            return;
        };
        window.repaint(last);
        let Some(px_last) = settle(&mut cap) else {
            eprintln!("not checked: the repainted test window did not come to rest");
            return;
        };
        if px_first == px_second || px_second == px_last || px_first == px_last {
            eprintln!("not checked: the test colours cannot be told apart in the captured frames");
            return;
        }

        // Long enough apart that Windows composes the two changes separately: the first
        // then takes the free buffer and the second finds none.
        let mut second_found_no_buffer = false;
        for gap_ms in [10u64, 20, 30] {
            window.repaint(first);
            if settle(&mut cap).as_ref() != Some(&px_first) {
                eprintln!("not checked: the test window did not return to its first colour");
                return;
            }
            // Two changes with nothing acquired in between, then stillness.
            window.repaint(second);
            std::thread::sleep(Duration::from_millis(gap_ms));
            window.repaint(last);
            std::thread::sleep(Duration::from_millis(gap_ms));

            let mut serial = cap.frame_serial();
            let mut arrived = Vec::new();
            let started = Instant::now();
            while started.elapsed() < Duration::from_millis(1500) {
                window.pump();
                let tex = cap
                    .acquire_latest_texture()
                    .expect("acquire")
                    .expect("a frame once handed out stays available");
                if cap.frame_serial() != serial {
                    serial = cap.frame_serial();
                    let px = middle_pixel(&gpu, &tex, cap.dimensions()).1;
                    let is_last = px == px_last;
                    arrived.push(if is_last {
                        "last"
                    } else if px == px_second {
                        "second"
                    } else {
                        "other"
                    });
                    if is_last {
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(16));
            }
            assert_eq!(
                arrived.last().copied(),
                Some("last"),
                "two changes {gap_ms} ms apart, then a still window: the frames that arrived were {arrived:?}, so the recording would stay on a picture the window no longer shows"
            );
            second_found_no_buffer |= arrived == ["second", "last"];
        }
        if second_found_no_buffer {
            eprintln!("still window: a change that found no free buffer arrived on the next poll");
        } else {
            eprintln!("not checked: Windows always delivered the two changes as one frame");
        }
        drop(cap);
    }
}
