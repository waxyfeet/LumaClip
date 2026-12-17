use crate::display::{get_output6_by_index, is_adapter_factory_current, query_output_info};
use crate::gpu_pipeline::GpuDeviceContext;
use anyhow::{Context, Result};
use lumaclip_core::ColorSpaceEpoch;
use std::time::{Duration, Instant};
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM,
    DXGI_FORMAT_R16G16B16A16_FLOAT,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIOutput1, IDXGIOutput5, IDXGIOutput6, IDXGIOutputDuplication, DXGI_ERROR_ACCESS_LOST,
    DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_MODE_CHANGE_IN_PROGRESS,
    DXGI_ERROR_NOT_CURRENTLY_AVAILABLE, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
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
    pub fn new(gpu: GpuDeviceContext, monitor_index: u32) -> Result<Self> {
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
        };
        cap.recreate_duplication()?;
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
                    if should_copy {
                        if let Some(res) = resource {
                            if let Ok(tex) = res.cast::<ID3D11Texture2D>() {
                                // Copy to our persistent VRAM texture so we can ReleaseFrame immediately
                                // and never stall DWM presentation!
                                update_res = self.update_cached_texture(&tex);
                            }
                        }
                    }
                    // Always release the DXGI frame on every Ok(()) path before propagating errors
                    let _ = dupl.ReleaseFrame();
                    update_res?;
                    Ok(self.last_texture.clone())
                }
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                    // Screen didn't change since last tick; reuse latest cached VRAM frame (CFR smooth!)
                    Ok(self.last_texture.clone())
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
