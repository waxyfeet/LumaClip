use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToneMapAlgorithm {
    /// Broadcast standard ITU-R BT.2390 EETF — natural highlights & shadow roll-off.
    Bt2390,
    /// ACES Filmic — punchy gaming contrast & vibrant saturation.
    Aces,
    /// Mobius — preserves bright neon/HUD highlights smoothly.
    Mobius,
}

impl Default for ToneMapAlgorithm {
    fn default() -> Self {
        Self::Bt2390
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct ToneMapParams {
    pub algorithm: ToneMapAlgorithm,
    /// Target SDR white peak reference (default `203.0` nits per ITU-R BT.2408).
    pub target_peak_nits: f32,
    /// Exposure multiplier (`1.0` = neutral, range `0.5..=2.0`).
    pub exposure: f32,
    /// Saturation multiplier (`1.0` = neutral, range `0.5..=1.6`).
    pub saturation: f32,
    /// Contrast boost (`1.0` = neutral, range `0.7..=1.5`).
    pub contrast: f32,
}

impl Default for ToneMapParams {
    fn default() -> Self {
        Self {
            algorithm: ToneMapAlgorithm::Bt2390,
            target_peak_nits: 203.0,
            exposure: 1.0,
            saturation: 1.05,
            contrast: 1.0,
        }
    }
}

fn clamp_finite(val: f32, default: f32, min: f32, max: f32) -> f32 {
    if val.is_finite() {
        val.clamp(min, max)
    } else {
        default.clamp(min, max)
    }
}

impl ToneMapParams {
    /// The filter that turns HDR pictures into SDR ones, on the graphics card or on the
    /// processor.
    pub(crate) fn filter(&self, on_card: bool, measured_max_cll: u16) -> String {
        if on_card {
            self.build_libplacebo_filter()
        } else {
            self.build_ffmpeg_filter(measured_max_cll)
        }
    }

    /// Builds a calibrated CPU `zscale` + `tonemap` HDR -> SDR filter string using the clip's
    /// real measured `MaxCLL` peak nits, outputting `nv12` BT.709 TV-range ready for NVENC.
    /// Used as the automatic fallback when Vulkan `libplacebo` is unavailable.
    pub fn build_ffmpeg_filter(&self, measured_max_cll: u16) -> String {
        let target_peak = clamp_finite(self.target_peak_nits, 203.0, 100.0, 400.0);
        let peak_norm = (measured_max_cll.max(250) as f32 / target_peak).clamp(1.2, 50.0);

        let algo = match self.algorithm {
            ToneMapAlgorithm::Bt2390 => "hable", // zscale/tonemap equivalent; libplacebo uses bt.2390
            ToneMapAlgorithm::Aces => "mobius",
            ToneMapAlgorithm::Mobius => "mobius",
        };

        // `npl` must match `target_peak` (the denominator of `peak_norm = MaxCLL / target_peak`)
        // so `zscale=t=linear` maps `target_peak` nits -> 1.0 and `MaxCLL` -> `peak_norm`
        // without double-scaling brightness.
        let mut chain = format!(
            "zscale=t=linear:npl={target_peak:.1},format=gbrpf32le,zscale=p=bt709,tonemap=tonemap={algo}:desat=0:peak={peak_norm:.2},zscale=t=bt709:m=bt709:r=tv"
        );

        let exposure = clamp_finite(self.exposure, 1.0, 0.0, 5.0);
        let brightness = ((exposure - 1.0) * 0.25).clamp(-0.4, 0.4);
        let contrast = clamp_finite(self.contrast, 1.0, 0.5, 1.8);
        let saturation = clamp_finite(self.saturation, 1.05, 0.4, 2.0);
        if brightness.abs() > 0.005
            || (saturation - 1.0).abs() > 0.005
            || (contrast - 1.0).abs() > 0.005
        {
            chain.push_str(&format!(
                ",eq=brightness={brightness:.3}:contrast={contrast:.3}:saturation={saturation:.3}"
            ));
        }

        chain.push_str(",format=nv12");
        chain
    }

    /// Builds the primary GPU Vulkan `libplacebo` filter string for maximum speed & BT.2390 fidelity.
    pub fn build_libplacebo_filter(&self) -> String {
        let algo = match self.algorithm {
            ToneMapAlgorithm::Bt2390 => "bt.2390",
            ToneMapAlgorithm::Aces => "spline",
            ToneMapAlgorithm::Mobius => "mobius",
        };
        let target_peak = clamp_finite(self.target_peak_nits, 203.0, 100.0, 400.0);
        let exposure = clamp_finite(self.exposure, 1.0, -4.0, 6.0);
        let brightness =
            ((exposure - 1.0) * 0.25 + (203.0 / target_peak).ln() * 0.08).clamp(-1.0, 1.0);
        let contrast = clamp_finite(self.contrast, 1.0, 0.0, 16.0);
        let saturation = clamp_finite(self.saturation, 1.05, 0.0, 16.0);

        format!(
            "libplacebo=tonemapping={algo}:brightness={brightness:.3}:contrast={contrast:.3}:saturation={saturation:.3}:gamut_mode=perceptual:peak_detect=true:color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv:format=nv12"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn libplacebo_filter_maps_algorithms_and_clamps_params() {
        let p = ToneMapParams {
            algorithm: ToneMapAlgorithm::Bt2390,
            target_peak_nits: 203.0,
            exposure: 1.0,
            saturation: 1.05,
            contrast: 1.0,
        };
        let f = p.build_libplacebo_filter();
        assert!(f.contains("tonemapping=bt.2390"));
        assert!(f.contains("brightness=0.000"));
        assert!(f.contains("contrast=1.000"));
        assert!(f.contains("saturation=1.050"));
        assert!(f.contains("gamut_mode=perceptual:peak_detect=true:color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv:format=nv12"));

        let extreme = ToneMapParams {
            algorithm: ToneMapAlgorithm::Aces,
            target_peak_nits: 50.0,
            exposure: 99.0,
            saturation: 50.0,
            contrast: -5.0,
        };
        let ef = extreme.build_libplacebo_filter();
        assert!(ef.contains("tonemapping=spline"));
        assert!(ef.contains("brightness=1.000"));
        assert!(ef.contains("contrast=0.000"));
        assert!(ef.contains("saturation=16.000"));

        let mobius = ToneMapParams {
            algorithm: ToneMapAlgorithm::Mobius,
            exposure: -10.0,
            ..Default::default()
        };
        let mf = mobius.build_libplacebo_filter();
        assert!(mf.contains("tonemapping=mobius"));
        assert!(mf.contains("brightness=-1.000"));
    }

    #[test]
    fn zscale_filter_uses_target_peak_npl_and_outputs_nv12() {
        let p = ToneMapParams {
            algorithm: ToneMapAlgorithm::Bt2390,
            target_peak_nits: 203.0,
            exposure: 1.0,
            saturation: 1.0,
            contrast: 1.0,
        };
        let f = p.build_ffmpeg_filter(1000);
        // 1000 / 203.0 = 4.93
        assert!(f.contains("zscale=t=linear:npl=203.0"));
        assert!(f.contains("peak=4.93"));
        assert!(f.ends_with(",format=nv12"));

        // Target peak is clamped to [100, 400]
        let clamped = ToneMapParams {
            target_peak_nits: 900.0,
            ..p
        };
        let cf = clamped.build_ffmpeg_filter(1000);
        assert!(cf.contains("npl=400.0"));
        assert!(cf.contains("peak=2.50"));
        assert!(cf.ends_with(",format=nv12"));
    }
}
