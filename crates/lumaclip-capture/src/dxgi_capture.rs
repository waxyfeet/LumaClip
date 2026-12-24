use crate::cursor_overlay::{decode_pointer_shape, CursorOverlay, MAX_POINTER_SHAPE_BYTES};
use crate::display::{get_output6_by_index, is_adapter_factory_current, query_output_info};
use crate::gpu_pipeline::GpuDeviceContext;
use anyhow::{Context, Result};
use lumaclip_core::ColorSpaceEpoch;
use std::time::{Duration, Instant};
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM,
    DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_UNSPECIFIED,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIOutput1, IDXGIOutput5, IDXGIOutput6, IDXGIOutputDuplication, DXGI_ERROR_ACCESS_LOST,
    DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_MODE_CHANGE_IN_PROGRESS,
    DXGI_ERROR_NOT_CURRENTLY_AVAILABLE, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
    DXGI_OUTDUPL_POINTER_SHAPE_INFO,
};

const COLOR_POLL_INTERVAL: Duration = Duration::from_millis(500);

fn default_dxgi_format_for_epoch(epoch: &ColorSpaceEpoch) -> DXGI_FORMAT {
    if epoch.is_hdr() {
        DXGI_FORMAT_R16G16B16A16_FLOAT
    } else {
        DXGI_FORMAT_B8G8R8A8_UNORM
    }
}

fn reconcile_epoch_transition<T>(
    last_texture: &mut Option<T>,
    pixel_format: &mut DXGI_FORMAT,
    prev_is_hdr: bool,
    prev_legacy: bool,
    new_epoch: &ColorSpaceEpoch,
    new_legacy: bool,
) {
    if prev_is_hdr != new_epoch.is_hdr() || prev_legacy != new_legacy {
        *last_texture = None;
    }
    if last_texture.is_none() {
        *pixel_format = default_dxgi_format_for_epoch(new_epoch);
    }
}

/// Zero-copy DXGI Output5 Desktop Duplication capturer (fallback & full-monitor mode).
/// Requests `[R16G16B16A16_FLOAT, R10G10B10A2_UNORM, B8G8R8A8_UNORM]` for full HDR + MPO support.
pub struct DxgiOutputCapturer {
    gpu: GpuDeviceContext,
    monitor_index: u32,
    output6: IDXGIOutput6,
    dupl: Option<IDXGIOutputDuplication>,
    last_texture: Option<ID3D11Texture2D>,
    color_epoch: ColorSpaceEpoch,
    pixel_format: DXGI_FORMAT,
    width: u32,
    height: u32,
    using_legacy_dupl: bool,
    /// Consecutive failed attempts to (re)create the duplication (locked PC, UAC prompt).
    dupl_failures: u32,
    /// Earliest time of the next attempt; avoids retrying and logging at capture frame rate.
    dupl_retry_at: Instant,
    last_color_poll: Instant,
    /// Present while "Capture Mouse Cursor" is on. Desktop duplication leaves the pointer
    /// out of the desktop image, so it is drawn onto a copy of each frame.
    cursor: Option<CursorOverlay>,
    /// `false` on a rotated display: the pointer position is reported in the rotated
    /// desktop's coordinates while the image is not rotated, so it would land elsewhere.
    pointer_drawable: bool,
    /// See [`Self::frame_serial`].
    frame_serial: u64,
    /// The texture handed out last (its address; `0` for none), to notice a change
    /// between the plain desktop image and the copy with the pointer on it.
    last_handed_out: usize,
}

/// Backoff between attempts to re-create the desktop duplication: 250 ms doubling to 2 s.
fn duplication_retry_delay(failures: u32) -> std::time::Duration {
    let exp = failures.saturating_sub(1).min(3);
    std::time::Duration::from_millis(250u64 << exp)
}

/// Surface formats to ask desktop duplication for. An SDR display is asked for 8-bit BGRA
/// only: with Auto Color Management (Windows 11 24H2+) the desktop is composed in FP16 even
/// though the display is SDR, and an FP16 frame would go through the HDR shader into a
/// stream tagged BT.709, giving dark, grey clips. DXGI converts to the requested format.
fn duplication_formats(is_hdr: bool) -> &'static [DXGI_FORMAT] {
    if is_hdr {
        &[
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            DXGI_FORMAT_R10G10B10A2_UNORM,
            DXGI_FORMAT_B8G8R8A8_UNORM,
        ]
    } else {
        &[DXGI_FORMAT_B8G8R8A8_UNORM]
    }
}

impl DxgiOutputCapturer {
    /// `capture_cursor`: draw the Windows mouse pointer into the recorded frames.
    pub fn new(gpu: GpuDeviceContext, monitor_index: u32, capture_cursor: bool) -> Result<Self> {
        let output6 = get_output6_by_index(&gpu.adapter, monitor_index)?;
        let info = query_output_info(&output6, monitor_index)?;
        let mut cap = Self {
            gpu,
            monitor_index,
            output6,
            dupl: None,
            last_texture: None,
            color_epoch: info.color_epoch,
            pixel_format: default_dxgi_format_for_epoch(&info.color_epoch),
            width: info.width,
            height: info.height,
            using_legacy_dupl: false,
            dupl_failures: 0,
            dupl_retry_at: Instant::now(),
            last_color_poll: Instant::now(),
            cursor: None,
            pointer_drawable: true,
            frame_serial: 0,
            last_handed_out: 0,
        };
        cap.recreate_duplication()?;
        // After the duplication: creating a capturer is retried several times a second
        // while the desktop cannot be duplicated, and none of this is needed until it can.
        if capture_cursor {
            match CursorOverlay::new(&cap.gpu.device) {
                Ok(overlay) => cap.cursor = Some(overlay),
                Err(e) => tracing::warn!(
                    "The mouse pointer cannot be drawn in Full Monitor capture ({e:#}); recording continues without it"
                ),
            }
            if !cap.pointer_drawable {
                tracing::info!(
                    "The display is rotated; the mouse pointer is not drawn in Full Monitor capture"
                );
            }
        }
        Ok(cap)
    }

    pub fn color_epoch(&self) -> ColorSpaceEpoch {
        self.color_epoch
    }

    pub fn pixel_format(&self) -> DXGI_FORMAT {
        self.pixel_format
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// A number that changes whenever [`Self::acquire_latest_texture`] hands out another
    /// picture than the time before (a new desktop image, the mouse pointer redrawn, the
    /// pointer gone), and stays the same while nothing on the display changed. Never equal
    /// to a number from another capturer.
    pub fn frame_serial(&self) -> u64 {
        self.frame_serial
    }

    pub fn recreate_duplication(&mut self) -> Result<()> {
        let prev_is_hdr = self.color_epoch.is_hdr();
        let prev_legacy = self.using_legacy_dupl;

        // Release old duplication first, but retain `last_texture` across transient failures
        // unless the color epoch or duplication mode changed.
        self.dupl = None;
        let output6 = get_output6_by_index(&self.gpu.adapter, self.monitor_index)?;
        let info = query_output_info(&output6, self.monitor_index)?;

        let (dupl, color_epoch, using_legacy_dupl) = unsafe {
            let output5: IDXGIOutput5 = output6
                .cast()
                .context("Output does not support IDXGIOutput5")?;
            let formats = duplication_formats(info.color_epoch.is_hdr());
            match output5.DuplicateOutput1(&self.gpu.device, 0, formats) {
                Ok(d) => (d, info.color_epoch, false),
                Err(e) => {
                    if self.dupl_failures == 0 {
                        tracing::warn!(
                            "DuplicateOutput1 failed ({e}), falling back to IDXGIOutput1::DuplicateOutput (SDR Rec.709)"
                        );
                    }
                    let output1: IDXGIOutput1 = output6.cast()?;
                    let d = output1
                        .DuplicateOutput(&self.gpu.device)
                        .context("IDXGIOutput1::DuplicateOutput fallback failed")?;
                    (d, ColorSpaceEpoch::SdrRec709, true)
                }
            }
        };

        self.output6 = output6;
        self.color_epoch = color_epoch;
        self.width = info.width;
        self.height = info.height;
        self.using_legacy_dupl = using_legacy_dupl;
        reconcile_epoch_transition(
            &mut self.last_texture,
            &mut self.pixel_format,
            prev_is_hdr,
            prev_legacy,
            &self.color_epoch,
            self.using_legacy_dupl,
        );
        self.pointer_drawable = unsafe {
            let rotation = dupl.GetDesc().Rotation;
            rotation == DXGI_MODE_ROTATION_IDENTITY || rotation == DXGI_MODE_ROTATION_UNSPECIFIED
        };
        if let Some(overlay) = self.cursor.as_mut() {
            // The old position may be wrong for the new mode, and the pointer may have been
            // hidden while there was no duplication: wait for the new one to report it.
            overlay.forget_position();
        }
        self.dupl = Some(dupl);
        self.last_color_poll = Instant::now();

        tracing::info!(
            "DXGI DuplicateOutput1 initialized: {}x{} ({})",
            self.width,
            self.height,
            if self.color_epoch.is_hdr() { "HDR10/scRGB" } else { "SDR" }
        );
        Ok(())
    }

    fn poll_color_space_if_due(&mut self) -> bool {
        if self.last_color_poll.elapsed() < COLOR_POLL_INTERVAL {
            return false;
        }
        self.last_color_poll = Instant::now();

        if self.using_legacy_dupl {
            return false;
        }

        if !is_adapter_factory_current(&self.gpu.adapter) {
            if let Ok(fresh_out6) = get_output6_by_index(&self.gpu.adapter, self.monitor_index) {
                self.output6 = fresh_out6;
            }
        }

        if let Ok(info) = query_output_info(&self.output6, self.monitor_index) {
            let hdr_changed = info.color_epoch.is_hdr() != self.color_epoch.is_hdr();
            self.color_epoch = info.color_epoch;
            if hdr_changed {
                tracing::info!(
                    "DXGI detected live HDR toggle -> {}",
                    if self.color_epoch.is_hdr() { "HDR10/scRGB" } else { "SDR Rec.709" }
                );
                // Clear stale cached texture immediately so DXGI_ERROR_WAIT_TIMEOUT can never
                // return a pre-transition surface into the new SDR/HDR epoch.
                self.last_texture = None;
                self.pixel_format = default_dxgi_format_for_epoch(&self.color_epoch);
                self.dupl = None;
                let _ = self.recreate_duplication();
                return true;
            }
        }
        false
    }

    /// Non-blocking acquire (`timeout_ms = 0`) that drains the latest desktop frame directly into
    /// a cached VRAM texture for the CFR pacer. Automatically recovers from `DXGI_ERROR_ACCESS_LOST`
    /// (HDR toggle / resolution switch / UAC prompt) and polls live HDR state every 500 ms.
    pub fn acquire_latest_texture(&mut self) -> Result<Option<ID3D11Texture2D>> {
        if self.poll_color_space_if_due() {
            return Ok(None);
        }

        if self.dupl.is_none() {
            // While the desktop cannot be duplicated (lock screen, UAC prompt) retry with a
            // backoff and log once per outage instead of at capture frame rate.
            if Instant::now() < self.dupl_retry_at {
                return Ok(None);
            }
            match self.recreate_duplication() {
                Ok(()) => {
                    if self.dupl_failures > 0 {
                        tracing::info!(
                            "DXGI desktop duplication re-acquired after {} attempts",
                            self.dupl_failures
                        );
                    }
                    self.dupl_failures = 0;
                }
                Err(e) => {
                    if self.dupl_failures == 0 {
                        tracing::warn!(
                            "DXGI desktop duplication unavailable ({e:#}); retrying in the background"
                        );
                    }
                    self.dupl_failures = self.dupl_failures.saturating_add(1);
                    self.dupl_retry_at =
                        Instant::now() + duplication_retry_delay(self.dupl_failures);
                    return Ok(None);
                }
            }
        }

        let dupl = match self.dupl.as_ref() {
            Some(d) => d.clone(),
            None => return Ok(None),
        };

        unsafe {
            let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource = None;
            match dupl.AcquireNextFrame(0, &mut frame_info, &mut resource) {
                Ok(()) => {
                    let should_copy = !(frame_info.LastPresentTime == 0
                        && frame_info.AccumulatedFrames == 0
                        && self.last_texture.is_some());
                    let mut update_res = Ok(());
                    let mut new_image = false;
                    if should_copy {
                        if let Some(res) = resource {
                            if let Ok(tex) = res.cast::<ID3D11Texture2D>() {
                                // Copy to our persistent VRAM texture so we can ReleaseFrame immediately
                                // and never stall DWM presentation!
                                update_res = self.update_cached_texture(&tex);
                                new_image = update_res.is_ok();
                            }
                        }
                    }
                    // The pointer shape can only be fetched while the frame is held.
                    self.read_pointer_update(&dupl, &frame_info);
                    // Always release the DXGI frame on every Ok(()) path before propagating errors
                    let _ = dupl.ReleaseFrame();
                    update_res?;
                    Ok(self.hand_out(new_image))
                }
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                    // Screen didn't change since last tick; reuse latest cached VRAM frame (CFR smooth!)
                    Ok(self.hand_out(false))
                }
                Err(e)
                    if e.code() == DXGI_ERROR_DEVICE_REMOVED
                        || e.code() == DXGI_ERROR_DEVICE_RESET =>
                {
                    Err(e.into())
                }
                Err(e)
                    if e.code() == DXGI_ERROR_ACCESS_LOST
                        || e.code() == DXGI_ERROR_MODE_CHANGE_IN_PROGRESS
                        || e.code() == DXGI_ERROR_NOT_CURRENTLY_AVAILABLE =>
                {
                    tracing::info!(
                        "DXGI mode-switch / access-lost ({:?}) — rebuilding duplication",
                        e.code()
                    );
                    self.dupl = None;
                    let _ = self.recreate_duplication();
                    Ok(None)
                }
                Err(e) => {
                    if self.gpu.device.GetDeviceRemovedReason().is_err() {
                        return Err(e.into());
                    }
                    tracing::debug!("Transient DXGI AcquireNextFrame error ({e}) — rebuilding duplication");
                    self.dupl = None;
                    let _ = self.recreate_duplication();
                    Ok(None)
                }
            }
        }
    }

    /// Takes the pointer's position and, when it changed, its shape from a held frame.
    /// A mouse move arrives as a frame of its own, without a new desktop image.
    unsafe fn read_pointer_update(
        &mut self,
        dupl: &IDXGIOutputDuplication,
        frame_info: &DXGI_OUTDUPL_FRAME_INFO,
    ) {
        let Some(overlay) = self.cursor.as_mut() else {
            return;
        };
        if frame_info.LastMouseUpdateTime == 0 {
            return; // nothing about the pointer in this frame
        }
        let at = frame_info.PointerPosition;
        overlay.set_position(at.Position.x, at.Position.y, at.Visible.as_bool());

        let size = frame_info.PointerShapeBufferSize;
        if size == 0 || size > MAX_POINTER_SHAPE_BYTES {
            return; // same shape as before (or a size no pointer has)
        }
        let mut buffer = vec![0u8; size as usize];
        let mut needed = 0u32;
        let mut info = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
        if let Err(e) = dupl.GetFramePointerShape(
            size,
            buffer.as_mut_ptr() as *mut _,
            &mut needed,
            &mut info,
        ) {
            tracing::debug!("Could not read the mouse pointer shape ({e}); keeping the last one");
            return;
        }
        let Some(image) =
            decode_pointer_shape(info.Type, info.Width, info.Height, info.Pitch, &buffer)
        else {
            tracing::debug!(
                "Unusable mouse pointer shape (type {}, {}x{}, pitch {}); keeping the last one",
                info.Type,
                info.Width,
                info.Height,
                info.Pitch
            );
            return;
        };
        if let Err(e) = overlay.set_shape(&self.gpu.device, &image) {
            tracing::debug!("Could not upload the mouse pointer shape ({e:#}); keeping the last one");
        }
    }

    /// Hands out [`Self::frame_with_pointer`] and moves [`Self::frame_serial`] on when the
    /// picture is not the one handed out last time: `new_image` (a desktop image was just
    /// copied), the pointer was redrawn, or another texture is handed out (the pointer
    /// appeared or went, so the plain image and the copy changed places).
    fn hand_out(&mut self, new_image: bool) -> Option<ID3D11Texture2D> {
        let draws_before = self.cursor.as_ref().map(CursorOverlay::draws);
        let frame = self.frame_with_pointer();
        let draws_after = self.cursor.as_ref().map(CursorOverlay::draws);
        let handed_out = frame.as_ref().map_or(0, |tex| tex.as_raw() as usize);
        if new_image || draws_after != draws_before || handed_out != self.last_handed_out {
            self.frame_serial = crate::next_frame_serial();
        }
        self.last_handed_out = handed_out;
        frame
    }

    /// The frame to hand on: the cached desktop image, with the mouse pointer drawn on a
    /// copy of it when "Capture Mouse Cursor" is on and the pointer is on this display.
    fn frame_with_pointer(&mut self) -> Option<ID3D11Texture2D> {
        let desktop = self.last_texture.clone()?;
        if !self.pointer_drawable {
            return Some(desktop);
        }
        let Some(overlay) = self.cursor.as_mut() else {
            return Some(desktop);
        };
        let sdr_white_nits = match self.color_epoch {
            ColorSpaceEpoch::HdrRec2020Pq {
                sdr_white_level_nits,
                ..
            } => sdr_white_level_nits,
            ColorSpaceEpoch::SdrRec709 => 80.0,
        };
        match overlay.compose(&self.gpu.device, &self.gpu.context, &desktop, sdr_white_nits) {
            Ok(frame) => Some(frame),
            Err(e) => {
                // Never worth losing footage over: stop drawing it for this capture.
                tracing::warn!(
                    "Could not draw the mouse pointer ({e:#}); recording continues without it"
                );
                self.cursor = None;
                Some(desktop)
            }
        }
    }

    fn update_cached_texture(&mut self, src: &ID3D11Texture2D) -> Result<()> {
        unsafe {
            let mut src_desc = Default::default();
            src.GetDesc(&mut src_desc);

            let (needs_realloc, format_changed) = match &self.last_texture {
                None => (true, false),
                Some(existing) => {
                    let mut ex_desc = Default::default();
                    existing.GetDesc(&mut ex_desc);
                    let fmt_changed = ex_desc.Format != src_desc.Format;
                    let dim_changed =
                        ex_desc.Width != src_desc.Width || ex_desc.Height != src_desc.Height;
                    (dim_changed || fmt_changed, fmt_changed)
                }
            };

            if format_changed && !self.using_legacy_dupl {
                if !is_adapter_factory_current(&self.gpu.adapter) {
                    if let Ok(fresh_out6) =
                        get_output6_by_index(&self.gpu.adapter, self.monitor_index)
                    {
                        self.output6 = fresh_out6;
                    }
                }
                if let Ok(info) = query_output_info(&self.output6, self.monitor_index) {
                    self.color_epoch = info.color_epoch;
                }
            }

            if needs_realloc {
                let mut dst_desc = src_desc;
                dst_desc.BindFlags =
                    windows::Win32::Graphics::Direct3D11::D3D11_BIND_SHADER_RESOURCE.0 as u32;
                dst_desc.MiscFlags = 0;
                dst_desc.Usage = windows::Win32::Graphics::Direct3D11::D3D11_USAGE_DEFAULT;
                dst_desc.CPUAccessFlags = 0;
                let mut dst = None;
                self.gpu.device.CreateTexture2D(&dst_desc, None, Some(&mut dst))?;
                self.last_texture = dst;
                self.width = src_desc.Width;
                self.height = src_desc.Height;
                self.pixel_format = src_desc.Format;
            }

            if let Some(ref dst) = self.last_texture {
                self.gpu.context.CopyResource(dst, src);
                if let Some(overlay) = self.cursor.as_mut() {
                    overlay.mark_desktop_changed();
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_sdr_display_is_never_duplicated_as_fp16() {
        assert_eq!(duplication_formats(false), &[DXGI_FORMAT_B8G8R8A8_UNORM]);
        assert_eq!(duplication_formats(true)[0], DXGI_FORMAT_R16G16B16A16_FLOAT);
        assert!(duplication_formats(true).contains(&DXGI_FORMAT_B8G8R8A8_UNORM));
    }

    /// Runs only where the recorder itself can run (NVIDIA adapter, a desktop to duplicate):
    /// the real pointer of this desktop, drawn by the real driver.
    #[test]
    fn monitor_capture_numbers_its_pictures() {
        let Ok(gpu) = GpuDeviceContext::create_nvidia() else {
            eprintln!("skipped: no NVIDIA adapter");
            return;
        };
        let Ok(mut cap) = DxgiOutputCapturer::new(gpu.clone(), 0, true) else {
            eprintln!("skipped: the desktop cannot be duplicated here");
            return;
        };
        // What the recorder relies on to skip converting a picture twice: while the
        // number stays, the very same texture is handed out; a new number is a higher one.
        let started = Instant::now();
        let mut last: Option<(u64, usize)> = None;
        let (mut ticks, mut pictures) = (0u32, 0u32);
        while started.elapsed() < Duration::from_millis(600) {
            if let Some(frame) = cap.acquire_latest_texture().expect("acquire") {
                ticks += 1;
                let serial = cap.frame_serial();
                assert_ne!(serial, 0, "a picture was handed out without a number");
                let raw = frame.as_raw() as usize;
                match last {
                    Some((prev_serial, prev_raw)) if serial == prev_serial => {
                        assert_eq!(raw, prev_raw, "the same number for another texture");
                    }
                    Some((prev_serial, _)) => {
                        assert!(serial > prev_serial, "numbers only go up");
                        pictures += 1;
                    }
                    None => pictures += 1,
                }
                last = Some((serial, raw));
            }
            std::thread::sleep(Duration::from_millis(8));
        }
        eprintln!("monitor capture: {ticks} ticks, {pictures} different pictures");
    }

    #[test]
    fn monitor_capture_draws_the_pointer_and_nothing_else() {
        use crate::cursor_overlay::test_support::read_back;
        use windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC;

        let Ok(gpu) = GpuDeviceContext::create_nvidia() else {
            eprintln!("skipped: no NVIDIA adapter");
            return;
        };
        let Ok(mut cap) = DxgiOutputCapturer::new(gpu.clone(), 0, true) else {
            eprintln!("skipped: the desktop cannot be duplicated here");
            return;
        };
        assert!(cap.cursor.is_some(), "the pointer shaders must build on real hardware");
        // Stop at the first frame that has the pointer drawn and compare it at once: both
        // textures are updated in place by the next acquire.
        let started = Instant::now();
        let mut frames = 0u32;
        let mut found = None;
        while found.is_none() && started.elapsed() < Duration::from_millis(600) {
            if let Some(frame) = cap.acquire_latest_texture().expect("acquire") {
                frames += 1;
                let desktop = cap.last_texture.clone().expect("a frame implies a desktop image");
                if frame.as_raw() != desktop.as_raw() {
                    let rect = cap.cursor.as_ref().and_then(|c| c.visible_pointer_rect());
                    found = Some((frame, desktop, rect.expect("composited without a pointer")));
                }
            }
            std::thread::sleep(Duration::from_millis(8));
        }
        assert!(cap.cursor.is_some(), "drawing the pointer failed and was switched off");
        // The composited frame differs from the desktop image inside the pointer's
        // rectangle and nowhere else.
        let Some((frame, desktop, (x, y, w, h))) = found else {
            eprintln!(
                "not checked: {frames} frames, but the pointer is hidden or not on this display"
            );
            return;
        };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { frame.GetDesc(&mut desc) };
        let bpp = if desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT { 8 } else { 4 };
        let a = read_back(&gpu.device, &gpu.context, &frame, bpp);
        let b = read_back(&gpu.device, &gpu.context, &desktop, bpp);
        let width = desc.Width as usize;
        let (mut inside, mut outside) = (0u32, 0u32);
        for (i, (pa, pb)) in a.chunks_exact(bpp).zip(b.chunks_exact(bpp)).enumerate() {
            if pa != pb {
                let (px, py) = ((i % width) as i32, (i / width) as i32);
                if px >= x && px < x + w && py >= y && py < y + h {
                    inside += 1;
                } else {
                    outside += 1;
                }
            }
        }
        eprintln!(
            "pointer {w}x{h} at ({x},{y}) on a {}x{} {:?} frame: {inside} pixels changed inside its rectangle, {outside} outside",
            desc.Width, desc.Height, desc.Format
        );
        assert_eq!(outside, 0, "pixels outside the pointer rectangle were changed");
        assert!(inside > 0, "the pointer left no mark on the frame");
        assert!(inside < (w * h) as u32, "the whole rectangle was painted, not a pointer shape");
    }

    #[test]
    fn duplication_retry_backs_off_to_two_seconds() {
        let ms = |n| duplication_retry_delay(n).as_millis();
        assert_eq!((ms(1), ms(2), ms(3), ms(4), ms(50)), (250, 500, 1000, 2000, 2000));
    }
    use lumaclip_core::MasteringDisplayMetadata;

    fn sample_hdr_epoch() -> ColorSpaceEpoch {
        ColorSpaceEpoch::HdrRec2020Pq {
            mastering_display: MasteringDisplayMetadata::default(),
            sdr_white_level_nits: 240.0,
        }
    }

    #[test]
    fn default_dxgi_format_matches_sdr_and_hdr_epochs() {
        assert_eq!(
            default_dxgi_format_for_epoch(&ColorSpaceEpoch::SdrRec709),
            DXGI_FORMAT_B8G8R8A8_UNORM
        );
        assert_eq!(
            default_dxgi_format_for_epoch(&sample_hdr_epoch()),
            DXGI_FORMAT_R16G16B16A16_FLOAT
        );
    }

    #[test]
    fn sdr_hdr_transition_clears_stale_texture_and_resets_pixel_format() {
        // 1. SDR -> HDR clears cached BGRA8 texture and switches pixel_format to FP16
        let mut last_tex = Some(1u32);
        let mut fmt = DXGI_FORMAT_B8G8R8A8_UNORM;
        reconcile_epoch_transition(
            &mut last_tex,
            &mut fmt,
            false,
            false,
            &sample_hdr_epoch(),
            false,
        );
        assert!(last_tex.is_none());
        assert_eq!(fmt, DXGI_FORMAT_R16G16B16A16_FLOAT);

        // 2. HDR -> SDR clears cached FP16/R10G10B10A2 texture and switches pixel_format to BGRA8
        let mut last_tex = Some(2u32);
        let mut fmt = DXGI_FORMAT_R10G10B10A2_UNORM;
        reconcile_epoch_transition(
            &mut last_tex,
            &mut fmt,
            true,
            false,
            &ColorSpaceEpoch::SdrRec709,
            false,
        );
        assert!(last_tex.is_none());
        assert_eq!(fmt, DXGI_FORMAT_B8G8R8A8_UNORM);

        // 3. Same-epoch transient recreate preserves cached texture & format (including R10G10B10A2 MPO)
        let mut last_tex = Some(3u32);
        let mut fmt = DXGI_FORMAT_R10G10B10A2_UNORM;
        reconcile_epoch_transition(
            &mut last_tex,
            &mut fmt,
            true,
            false,
            &sample_hdr_epoch(),
            false,
        );
        assert_eq!(last_tex, Some(3u32));
        assert_eq!(fmt, DXGI_FORMAT_R10G10B10A2_UNORM);

        // 4. Legacy duplication mode switch clears cached texture and resets format
        let mut last_tex = Some(4u32);
        let mut fmt = DXGI_FORMAT_R16G16B16A16_FLOAT;
        reconcile_epoch_transition(
            &mut last_tex,
            &mut fmt,
            false,
            false,
            &ColorSpaceEpoch::SdrRec709,
            true,
        );
        assert!(last_tex.is_none());
        assert_eq!(fmt, DXGI_FORMAT_B8G8R8A8_UNORM);

        // 5. Whenever last_texture is None (e.g. cleared by poll_color_space_if_due), pixel_format resets
        let mut last_tex: Option<u32> = None;
        let mut fmt = DXGI_FORMAT_B8G8R8A8_UNORM;
        reconcile_epoch_transition(
            &mut last_tex,
            &mut fmt,
            true,
            false,
            &sample_hdr_epoch(),
            false,
        );
        assert!(last_tex.is_none());
        assert_eq!(fmt, DXGI_FORMAT_R16G16B16A16_FLOAT);
    }
}
