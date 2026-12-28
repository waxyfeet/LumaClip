//! One captured frame copied out of video memory, for a screenshot.
//!
//! The recording itself never reads a frame back: captured surfaces go from the capture
//! source through the conversion shader to the encoder without leaving video memory. A
//! screenshot needs the pixels of exactly one frame, at the size the game draws them (the
//! frame before it is scaled for the video). This is that one copy, split in two so the
//! recording loop is not held up:
//!
//! 1. [`PendingFrameGrab::begin`] (recording thread) queues a copy of the frame into a
//!    texture the processor can read. It does not wait for the copy.
//! 2. [`PendingFrameGrab::is_ready`] (recording thread) asks, without waiting, whether the
//!    graphics card has finished.
//! 3. [`PendingFrameGrab::finish`] (any thread) copies the pixels into memory.

use crate::gpu_pipeline::GpuDeviceContext;
use anyhow::{anyhow, bail, Context, Result};
use lumaclip_core::{RawFrame, RawPixelFormat};
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11DeviceContext, ID3D11Texture2D, D3D11_BOX, D3D11_CPU_ACCESS_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_FLAG_DO_NOT_WAIT, D3D11_MAP_READ, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM,
    DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::DXGI_ERROR_WAS_STILL_DRAWING;

fn format_from_dxgi(format: DXGI_FORMAT) -> Option<RawPixelFormat> {
    match format {
        DXGI_FORMAT_B8G8R8A8_UNORM => Some(RawPixelFormat::Bgra8),
        DXGI_FORMAT_R10G10B10A2_UNORM => Some(RawPixelFormat::Rgb10A2),
        DXGI_FORMAT_R16G16B16A16_FLOAT => Some(RawPixelFormat::RgbaF16),
        _ => None,
    }
}

/// A copy of one frame that the graphics card may still be working on.
pub struct PendingFrameGrab {
    context: ID3D11DeviceContext,
    staging: ID3D11Texture2D,
    width: u32,
    height: u32,
    format: RawPixelFormat,
    started: Instant,
}

// SAFETY: the device these objects belong to is created with multithread protection on
// (`GpuDeviceContext::create_nvidia`), which makes every call on its immediate context
// take the device's lock. The staging texture is only ever touched through that context,
// and only by whichever one thread owns this value.
unsafe impl Send for PendingFrameGrab {}

impl PendingFrameGrab {
    /// Queues a copy of the top-left `width` x `height` pixels of `src`. A window capture
    /// can hand over a texture larger than the window's content; the content is in that
    /// corner. A size larger than the texture is cut down to the texture.
    pub fn begin(
        gpu: &GpuDeviceContext,
        src: &ID3D11Texture2D,
        width: u32,
        height: u32,
    ) -> Result<Self> {
        unsafe {
            let mut src_desc = D3D11_TEXTURE2D_DESC::default();
            src.GetDesc(&mut src_desc);
            let format = format_from_dxgi(src_desc.Format).ok_or_else(|| {
                anyhow!(
                    "the captured frame has a pixel format a screenshot cannot be made from ({:?})",
                    src_desc.Format
                )
            })?;
            if src_desc.SampleDesc.Count != 1 {
                bail!("the captured frame is multisampled");
            }
            let width = width.min(src_desc.Width);
            let height = height.min(src_desc.Height);
            if width == 0 || height == 0 {
                bail!("the captured frame is empty");
            }

            let staging_desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: src_desc.Format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut staging: Option<ID3D11Texture2D> = None;
            gpu.device
                .CreateTexture2D(&staging_desc, None, Some(&mut staging))
                .context("could not create the texture a screenshot is read from")?;
            let staging = staging.ok_or_else(|| anyhow!("CreateTexture2D returned no texture"))?;

            let src_box = D3D11_BOX {
                left: 0,
                top: 0,
                front: 0,
                right: width,
                bottom: height,
                back: 1,
            };
            gpu.context
                .CopySubresourceRegion(&staging, 0, 0, 0, 0, src, 0, Some(&src_box));
            // Hand the copy to the graphics card now, so that `is_ready` turns true soon:
            // without this it can sit in the command queue until something else flushes it.
            // (What is copied does not depend on it: commands on one context run in order,
            // so the copy sees `src` as it is now whatever is drawn into it afterwards. One
            // that Windows has lent is given back after them.)
            gpu.context.Flush();

            Ok(Self {
                context: gpu.context.clone(),
                staging,
                width,
                height,
                format,
                started: Instant::now(),
            })
        }
    }

    /// The format of the pixels [`Self::finish`] will return.
    pub fn format(&self) -> RawPixelFormat {
        self.format
    }

    /// How long ago the copy was queued.
    pub fn age(&self) -> Duration {
        self.started.elapsed()
    }

    /// Whether the graphics card has finished the copy. Never waits.
    pub fn is_ready(&self) -> Result<bool> {
        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            match self.context.Map(
                &self.staging,
                0,
                D3D11_MAP_READ,
                D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                Some(&mut mapped),
            ) {
                Ok(()) => {
                    self.context.Unmap(&self.staging, 0);
                    Ok(true)
                }
                Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => Ok(false),
                Err(e) => Err(anyhow!(e)).context("could not read the screenshot frame"),
            }
        }
    }

    /// Copies the pixels into memory. Waits for the graphics card if [`Self::is_ready`] has
    /// not said yes yet, so call that first where waiting matters.
    pub fn finish(self) -> Result<RawFrame> {
        let row_bytes = self.width as usize * self.format.bytes_per_pixel();
        let mut data = vec![0u8; row_bytes * self.height as usize];
        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .context("could not read the screenshot frame")?;
            let base = mapped.pData as *const u8;
            let pitch = mapped.RowPitch as usize;
            if base.is_null() || pitch < row_bytes {
                self.context.Unmap(&self.staging, 0);
                bail!("the graphics card returned no pixels for the screenshot frame");
            }
            for (y, row) in data.chunks_exact_mut(row_bytes).enumerate() {
                std::ptr::copy_nonoverlapping(base.add(y * pitch), row.as_mut_ptr(), row_bytes);
            }
            self.context.Unmap(&self.staging, 0);
        }
        Ok(RawFrame {
            width: self.width,
            height: self.height,
            format: self.format,
            data,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_SHADER_RESOURCE, D3D11_SUBRESOURCE_DATA, D3D11_USAGE_DEFAULT,
    };

    fn texture_from(
        gpu: &GpuDeviceContext,
        format: DXGI_FORMAT,
        width: u32,
        height: u32,
        pixels: &[u8],
    ) -> ID3D11Texture2D {
        let bpp = pixels.len() / (width * height) as usize;
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: pixels.as_ptr() as *const _,
            SysMemPitch: width * bpp as u32,
            SysMemSlicePitch: 0,
        };
        let mut tex: Option<ID3D11Texture2D> = None;
        unsafe {
            gpu.device
                .CreateTexture2D(&desc, Some(&init), Some(&mut tex))
                .expect("CreateTexture2D");
        }
        tex.expect("texture")
    }

    fn wait_ready(grab: &PendingFrameGrab) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !grab.is_ready().expect("is_ready") {
            assert!(Instant::now() < deadline, "the copy never finished");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn grabs_the_three_capture_formats_and_crops_to_the_content() {
        // Needs the graphics card the recorder runs on; a machine without one (CI) skips.
        let Ok(gpu) = GpuDeviceContext::create_nvidia() else {
            eprintln!("skipped: no NVIDIA D3D11 device");
            return;
        };

        // 7 x 5 (odd, so a row padded by the driver would show) with every byte different.
        let (w, h) = (7u32, 5u32);
        for (dxgi, format) in [
            (DXGI_FORMAT_B8G8R8A8_UNORM, RawPixelFormat::Bgra8),
            (DXGI_FORMAT_R10G10B10A2_UNORM, RawPixelFormat::Rgb10A2),
            (DXGI_FORMAT_R16G16B16A16_FLOAT, RawPixelFormat::RgbaF16),
        ] {
            let bpp = format.bytes_per_pixel();
            let pixels: Vec<u8> = (0..(w * h) as usize * bpp).map(|i| (i * 7 + 3) as u8).collect();
            let tex = texture_from(&gpu, dxgi, w, h, &pixels);

            let grab = PendingFrameGrab::begin(&gpu, &tex, w, h).expect("begin");
            wait_ready(&grab);
            let frame = grab.finish().expect("finish");
            assert_eq!((frame.width, frame.height, frame.format), (w, h, format));
            assert_eq!(frame.data, pixels, "{format:?} came back changed");

            // The content of a window can be smaller than its texture: top-left 4 x 3.
            let grab = PendingFrameGrab::begin(&gpu, &tex, 4, 3).expect("begin cropped");
            let frame = grab.finish().expect("finish cropped (waits by itself)");
            assert_eq!((frame.width, frame.height), (4, 3));
            for y in 0..3usize {
                let want = &pixels[y * w as usize * bpp..][..4 * bpp];
                assert_eq!(&frame.data[y * 4 * bpp..][..4 * bpp], want, "{format:?} row {y}");
            }

            // Asking for more than there is gives what there is.
            let grab = PendingFrameGrab::begin(&gpu, &tex, 4000, 4000).expect("begin oversize");
            let frame = grab.finish().expect("finish oversize");
            assert_eq!((frame.width, frame.height), (w, h));
        }
    }

    #[test]
    fn refuses_a_format_no_capture_source_delivers() {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8_UNORM;
        // Needs the graphics card the recorder runs on; a machine without one (CI) skips.
        let Ok(gpu) = GpuDeviceContext::create_nvidia() else {
            eprintln!("skipped: no NVIDIA D3D11 device");
            return;
        };
        let tex = texture_from(&gpu, DXGI_FORMAT_R8_UNORM, 4, 4, &[0u8; 16]);
        assert!(PendingFrameGrab::begin(&gpu, &tex, 4, 4).is_err());
    }
}
