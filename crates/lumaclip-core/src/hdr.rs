use serde::{Deserialize, Serialize};

/// Number of logarithmic nit bins computed on GPU for true p99.9 MaxCLL measurement.
pub const NIT_HISTOGRAM_BINS: usize = 64;

/// Mastering Display Color Volume metadata (SMPTE ST 2086 / `mdcv` box).
/// Coordinates are normalized CIE 1931 xy in `[0.0, 1.0]`; luminances are in nits (cd/m^2).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MasteringDisplayMetadata {
    pub red_primary: [f32; 2],
    pub green_primary: [f32; 2],
    pub blue_primary: [f32; 2],
    pub white_point: [f32; 2],
    pub max_luminance_nits: f32,
    pub min_luminance_nits: f32,
}

impl Default for MasteringDisplayMetadata {
    /// Rec.2020 / Display P3-class fallback if OS monitor EDID omits primaries.
    fn default() -> Self {
        Self {
            red_primary: [0.680, 0.320],
            green_primary: [0.265, 0.690],
            blue_primary: [0.150, 0.060],
            white_point: [0.3127, 0.3290],
            max_luminance_nits: 1000.0,
            min_luminance_nits: 0.005,
        }
    }
}

impl MasteringDisplayMetadata {
    /// Encodes CIE xy into SMPTE ST 2086 0.00002 units (value * 50000).
    pub fn to_st2086_primaries(&self) -> ([u16; 2], [u16; 2], [u16; 2], [u16; 2]) {
        let enc = |xy: [f32; 2]| {
            [
                (xy[0].clamp(0.0, 1.0) * 50000.0).round() as u16,
                (xy[1].clamp(0.0, 1.0) * 50000.0).round() as u16,
            ]
        };
        (
            enc(self.green_primary),
            enc(self.blue_primary),
            enc(self.red_primary),
            enc(self.white_point),
        )
    }

    /// Encodes min/max luminance into SMPTE ST 2086 0.0001 cd/m^2 units (value * 10000).
    pub fn to_st2086_luminance(&self) -> (u32, u32) {
        let max_l = (self.max_luminance_nits.clamp(1.0, 10000.0) * 10000.0).round() as u32;
        let min_l = (self.min_luminance_nits.clamp(0.0001, 5.0) * 10000.0).round() as u32;
        (max_l, min_l)
    }
}

/// Active color space epoch tagged on every GOP so SDR <-> HDR hot-switches never corrupt clips.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ColorSpaceEpoch {
    SdrRec709,
    HdrRec2020Pq {
        mastering_display: MasteringDisplayMetadata,
        /// Windows HDR Settings "SDR content brightness" level in nits (e.g., 80..480 nits).
        sdr_white_level_nits: f32,
    },
}

impl ColorSpaceEpoch {
    pub fn is_hdr(&self) -> bool {
        matches!(self, Self::HdrRec2020Pq { .. })
    }

    pub fn mastering_display(&self) -> Option<MasteringDisplayMetadata> {
        match self {
            Self::HdrRec2020Pq {
                mastering_display, ..
            } => Some(*mastering_display),
            Self::SdrRec709 => None,
        }
    }
}

/// Measured Content Light Level statistics (`clli` box) for a GOP or complete clip.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HdrLightStats {
    /// Maximum Content Light Level (p99.9 peak nits, rejecting single-pixel specular noise).
    pub max_cll: u16,
    /// Maximum Frame-Average Light Level (nits).
    pub max_fall: u16,
}

impl HdrLightStats {
    pub fn merge(&mut self, other: Self) {
        self.max_cll = self.max_cll.max(other.max_cll);
        self.max_fall = self.max_fall.max(other.max_fall);
    }
}

/// 1 Hz luminance telemetry sample persisted in SQLite to render Clip Studio's Luminance Nit Graph.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct PerSecondNitSample {
    pub sec_offset: u32,
    pub peak_nits: u16,
    pub avg_nits: u16,
}

/// Maps a nit value `[0..10000]` to a logarithmic histogram bin `[0..63]`.
/// Matches the HLSL compute shader bin mapping identically:
/// `bin = clamp(floor(log2(max(nits, 1.0)) / log2(10000.0) * 63.0), 0, 63)`.
pub fn nits_to_hist_bin(nits: f32) -> usize {
    if nits <= 1.0 {
        return 0;
    }
    let norm = nits.min(10000.0).log2() / 10000.0_f32.log2();
    (norm * (NIT_HISTOGRAM_BINS - 1) as f32).floor().clamp(0.0, (NIT_HISTOGRAM_BINS - 1) as f32)
        as usize
}

/// Maps a histogram bin `[0..63]` back to its representative nit level.
pub fn hist_bin_to_nits(bin: usize) -> f32 {
    if bin == 0 {
        return 1.0;
    }
    let b = bin.min(NIT_HISTOGRAM_BINS - 1) as f32;
    2.0_f32.powf((b / (NIT_HISTOGRAM_BINS - 1) as f32) * 10000.0_f32.log2())
}

/// Computes `p99.9` MaxCLL and frame-average nits (`FALL`) from the GPU 64-bin nit histogram.
/// Rejects single-pixel 4,000-nit specular outliers that otherwise cause HDR tone-mappers
/// to over-darken the entire video.
pub fn compute_light_stats_from_histogram(bins: &[u32; NIT_HISTOGRAM_BINS]) -> HdrLightStats {
    let total: u64 = bins.iter().map(|&c| c as u64).sum();
    if total == 0 {
        return HdrLightStats::default();
    }

    // 99.9th percentile threshold
    let p999_target = ((total as f64) * 0.999).ceil() as u64;
    let mut cumulative = 0u64;
    let mut max_cll = 1.0_f32;
    let mut weighted_sum = 0.0_f64;

    for (idx, &count) in bins.iter().enumerate() {
        if count == 0 {
            continue;
        }
        let bin_nits = hist_bin_to_nits(idx);
        weighted_sum += (count as f64) * (bin_nits as f64);

        let prev = cumulative;
        cumulative += count as u64;
        if prev < p999_target && cumulative >= p999_target {
            max_cll = bin_nits;
        }
    }

    let fall = (weighted_sum / total as f64).round().clamp(1.0, 10000.0) as u16;
    let cll = max_cll.round().clamp(fall as f32, 10000.0) as u16;

    HdrLightStats {
        max_cll: cll,
        max_fall: fall,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn histogram_rejects_single_pixel_4000_nit_spike() {
        let mut bins = [0u32; NIT_HISTOGRAM_BINS];
        // 1,000,000 pixels at ~100 nits, 50,000 pixels at ~800 nits, and 5 outlier pixels at 4000 nits
        bins[nits_to_hist_bin(100.0)] = 1_000_000;
        bins[nits_to_hist_bin(800.0)] = 50_000;
        bins[nits_to_hist_bin(4000.0)] = 5;

        let stats = compute_light_stats_from_histogram(&bins);
        // p99.9 should land on the ~800-nit bin, NOT 4000 nits!
        assert!(stats.max_cll >= 650 && stats.max_cll <= 950, "got {}", stats.max_cll);
        assert!(stats.max_fall >= 100 && stats.max_fall <= 200, "got {}", stats.max_fall);
    }

    #[test]
    fn st2086_encoding_matches_spec() {
        let md = MasteringDisplayMetadata::default();
        let (g, b, r, w) = md.to_st2086_primaries();
        assert_eq!(r, [34000, 16000]);
        assert_eq!(g, [13250, 34500]);
        assert_eq!(b, [7500, 3000]);
        assert_eq!(w, [15635, 16450]);
        let (max_l, min_l) = md.to_st2086_luminance();
        assert_eq!(max_l, 10_000_000);
        assert_eq!(min_l, 50);
    }
}
