//! How bright an HDR recording is.
//!
//! On some frames the HDR shaders also count the pixels by their brightness, in a buffer on
//! the graphics card. This brings the counts over without ever waiting for the card: a copy
//! of them is queued twice a second, and read once it has arrived.

use crate::pacer::qpc_now_us;
use anyhow::{Context, Result};
use lumaclip_core::{compute_light_stats_from_histogram, HdrLightStats, NIT_HISTOGRAM_BINS};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Buffer, ID3D11Device, ID3D11DeviceContext, ID3D11UnorderedAccessView,
    D3D11_BIND_UNORDERED_ACCESS, D3D11_BUFFER_DESC, D3D11_BUFFER_UAV, D3D11_CPU_ACCESS_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_FLAG_DO_NOT_WAIT, D3D11_MAP_READ,
    D3D11_RESOURCE_MISC_BUFFER_STRUCTURED, D3D11_UAV_DIMENSION_BUFFER,
    D3D11_UNORDERED_ACCESS_VIEW_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN;

/// How often the counts are fetched. Frames that were not fetched yet when a sample is taken
/// count for the next one.
const FETCH_EVERY_US: i64 = 500_000;

/// How bright the recorded picture was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LightSample {
    pub stats: HdrLightStats,
    /// The middle of the time it was measured in, on the clock of [`qpc_now_us`].
    pub at_us: i64,
}

pub(crate) struct LightMeter {
    context: ID3D11DeviceContext,
    counts: ID3D11Buffer,
    counts_view: ID3D11UnorderedAccessView,
    /// A copy of `counts` that the processor can read.
    copy: ID3D11Buffer,
    copied_at_us: Option<i64>,
    copy_on_its_way: bool,
    /// The copies that have arrived since the last sample, added up.
    bins: [u32; NIT_HISTOGRAM_BINS],
    /// When the first frame that is in no sample yet was counted.
    from_us: Option<i64>,
    /// When the last of the arrived copies was made. `None`: none has arrived.
    until_us: Option<i64>,
    last: Option<LightSample>,
}

impl LightMeter {
    pub(crate) fn new(device: &ID3D11Device, context: &ID3D11DeviceContext) -> Result<Self> {
        let bytes = (NIT_HISTOGRAM_BINS * std::mem::size_of::<u32>()) as u32;
        let (counts, counts_view, copy) = unsafe {
            let buf_desc = D3D11_BUFFER_DESC {
                ByteWidth: bytes,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_UNORDERED_ACCESS.0 as u32,
                MiscFlags: D3D11_RESOURCE_MISC_BUFFER_STRUCTURED.0 as u32,
                StructureByteStride: 4,
                ..Default::default()
            };
            let mut counts = None;
            device.CreateBuffer(&buf_desc, None, Some(&mut counts))?;
            let counts = counts.context("CreateBuffer returned no buffer for the counts")?;

            let mut uav_desc = D3D11_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_UNKNOWN,
                ViewDimension: D3D11_UAV_DIMENSION_BUFFER,
                ..Default::default()
            };
            uav_desc.Anonymous.Buffer = D3D11_BUFFER_UAV {
                FirstElement: 0,
                NumElements: NIT_HISTOGRAM_BINS as u32,
                Flags: 0,
            };
            let mut view = None;
            device.CreateUnorderedAccessView(&counts, Some(&uav_desc), Some(&mut view))?;

            let copy_desc = D3D11_BUFFER_DESC {
                ByteWidth: bytes,
                Usage: D3D11_USAGE_STAGING,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                StructureByteStride: 4,
                ..Default::default()
            };
            let mut copy = None;
            device.CreateBuffer(&copy_desc, None, Some(&mut copy))?;
            (
                counts,
                view.context("CreateUnorderedAccessView returned no view of the counts")?,
                copy.context("CreateBuffer returned no buffer for the copy")?,
            )
        };
        let mut meter = Self {
            context: context.clone(),
            counts,
            counts_view,
            copy,
            copied_at_us: None,
            copy_on_its_way: false,
            bins: [0; NIT_HISTOGRAM_BINS],
            from_us: None,
            until_us: None,
            last: None,
        };
        meter.clear();
        Ok(meter)
    }

    /// What the shaders count into.
    pub(crate) fn counts_view(&self) -> &ID3D11UnorderedAccessView {
        &self.counts_view
    }

    /// To be called when a shader that counts was queued. `false`: its count is fetched with the
    /// one of a later frame, if there is one.
    pub(crate) fn frame_counted(&mut self) -> bool {
        let now_us = qpc_now_us();
        self.from_us.get_or_insert(now_us);
        if self.copied_at_us.is_some_and(|at| now_us - at < FETCH_EVERY_US) {
            return false;
        }
        self.read_copy();
        if self.copy_on_its_way {
            return false;
        }
        unsafe {
            self.context.CopyResource(&self.copy, &self.counts);
            self.context.ClearUnorderedAccessViewUint(&self.counts_view, &[0; 4]);
        }
        self.copy_on_its_way = true;
        self.copied_at_us = Some(now_us);
        true
    }

    /// Adds the copy up if it has arrived. Does not wait for it.
    fn read_copy(&mut self) {
        if !self.copy_on_its_way {
            return;
        }
        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            let no_wait = D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32;
            let read = self.context.Map(&self.copy, 0, D3D11_MAP_READ, no_wait, Some(&mut mapped));
            if read.is_err() || mapped.pData.is_null() {
                return;
            }
            let counts =
                std::slice::from_raw_parts(mapped.pData as *const u32, NIT_HISTOGRAM_BINS);
            for (bin, count) in self.bins.iter_mut().zip(counts) {
                *bin = bin.saturating_add(*count);
            }
            self.context.Unmap(&self.copy, 0);
        }
        self.copy_on_its_way = false;
        self.until_us = self.copied_at_us;
    }

    /// See [`crate::ColorConvertPipeline::take_light_sample`].
    pub(crate) fn take(&mut self) -> Option<LightSample> {
        self.read_copy();
        if let (Some(from_us), Some(until_us)) = (self.from_us, self.until_us.take()) {
            self.last = Some(LightSample {
                stats: compute_light_stats_from_histogram(&self.bins),
                at_us: from_us + (until_us - from_us) / 2,
            });
            self.bins = [0; NIT_HISTOGRAM_BINS];
            self.from_us = Some(until_us);
        }
        self.last
    }

    /// Forgets every frame counted so far, also those whose counts are on their way.
    pub(crate) fn clear(&mut self) {
        unsafe { self.context.ClearUnorderedAccessViewUint(&self.counts_view, &[0; 4]) };
        self.copied_at_us = None;
        self.copy_on_its_way = false;
        self.bins = [0; NIT_HISTOGRAM_BINS];
        self.from_us = None;
        self.until_us = None;
        self.last = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cursor_overlay::test_support::software_device;
    use lumaclip_core::nits_to_hist_bin;
    use std::time::{Duration, Instant};
    use windows::Win32::Graphics::Direct3D11::D3D11_BOX;

    /// Counts a frame of this one brightness, as the shader does it. Returns whether that is on
    /// its way.
    fn count_frame(meter: &mut LightMeter, nits: f32) -> bool {
        let pixels = 1000u32;
        let at = (nits_to_hist_bin(nits) * std::mem::size_of::<u32>()) as u32;
        let bin = D3D11_BOX { left: at, right: at + 4, top: 0, bottom: 1, front: 0, back: 1 };
        unsafe {
            let data = &pixels as *const u32 as *const _;
            meter.context.UpdateSubresource(&meter.counts, 0, Some(&bin), data, 0, 0);
        }
        let is_on_its_way = meter.frame_counted();
        unsafe { meter.context.Flush() };
        is_on_its_way
    }

    fn next_sample(meter: &mut LightMeter, before: Option<LightSample>) -> LightSample {
        let started = Instant::now();
        loop {
            match meter.take() {
                Some(sample) if Some(sample) != before => return sample,
                _ => assert!(started.elapsed() < Duration::from_secs(5), "no new sample"),
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn is_about(measured: u16, nits: f32) -> bool {
        (0.85..=1.15).contains(&(f32::from(measured) / nits))
    }

    #[test]
    fn a_sample_knows_its_time_and_no_frame_is_left_out() {
        let Some((device, context)) = software_device() else {
            return eprintln!("skipped: no software Direct3D device on this machine");
        };
        let mut meter = LightMeter::new(&device, &context).expect("light meter");
        assert_eq!(meter.take(), None, "nothing measured yet");

        let begin = qpc_now_us();
        assert!(count_frame(&mut meter, 100.0));
        let first = next_sample(&mut meter, None);
        assert!(is_about(first.stats.max_cll, 100.0), "{first:?}");
        assert!((begin..=qpc_now_us()).contains(&first.at_us));

        // Too soon to be fetched: nothing is waited for, the sample before stands.
        assert!(!count_frame(&mut meter, 800.0));
        assert_eq!(meter.take(), Some(first));

        std::thread::sleep(Duration::from_micros(FETCH_EVERY_US as u64));
        assert!(count_frame(&mut meter, 100.0));
        let second = next_sample(&mut meter, Some(first));
        assert!(is_about(second.stats.max_cll, 800.0), "the flash is missing: {second:?}");
        assert!(second.at_us - first.at_us >= FETCH_EVERY_US / 2, "{first:?} {second:?}");
    }

    #[test]
    fn nothing_from_before_a_pause_is_in_the_next_sample() {
        let Some((device, context)) = software_device() else {
            return eprintln!("skipped: no software Direct3D device on this machine");
        };
        let mut meter = LightMeter::new(&device, &context).expect("light meter");
        // One frame on its way, and one that is only counted.
        count_frame(&mut meter, 800.0);
        count_frame(&mut meter, 800.0);
        meter.clear();
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(meter.take(), None);

        let resumed = qpc_now_us();
        count_frame(&mut meter, 100.0);
        let sample = next_sample(&mut meter, None);
        assert!(is_about(sample.stats.max_cll, 100.0), "{sample:?}");
        assert!(sample.at_us >= resumed);
    }
}
