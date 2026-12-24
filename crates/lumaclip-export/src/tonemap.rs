use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToneMapAlgorithm {
    /// Broadcast standard ITU-R BT.2390 EETF — natural highlights & shadow roll-off.
    Bt2390,
    /// Filmic — a softer curve with more contrast in the middle ([`FILMIC_CONTRAST`]).
    Aces,
    /// Mobius — preserves bright neon/HUD highlights smoothly.
    Mobius,
}

impl Default for ToneMapAlgorithm {
    fn default() -> Self {
        Self::Bt2390
    }
}

/// How an HDR picture becomes an SDR one.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ToneMapParams {
    pub algorithm: ToneMapAlgorithm,
    /// The brightness that would be white if nothing in the picture were brighter (default
    /// `203.0` nits per ITU-R BT.2408). The curve makes room above it for what is. Lower is a
    /// brighter picture.
    pub target_peak_nits: f32,
    /// All light times this, before the curve (`1.0` = neutral, range `0.5..=2.0`).
    pub exposure: f32,
    /// Saturation multiplier (`1.0` = neutral, range `0.5..=1.6`).
    pub saturation: f32,
    /// How steep the middle of the picture is (`1.0` = neutral, range `0.7..=1.4`). Black and
    /// white stay where they are, and nothing in between is cut off.
    pub contrast: f32,
}

/// The usual look: brightness and colours as they were, as far as SDR has room for them. The
/// editor's preview film has this one.
pub const LOOK_NATURAL: ToneMapParams = ToneMapParams {
    algorithm: ToneMapAlgorithm::Bt2390,
    target_peak_nits: 203.0,
    exposure: 1.0,
    saturation: 1.05,
    contrast: 1.0,
};
/// For dark scenes: the shadows and the middle come up, highlights keep their detail.
pub const LOOK_BRIGHTER: ToneMapParams = ToneMapParams { exposure: 1.8, ..LOOK_NATURAL };
/// Stronger colours and deeper shadows at about the same brightness.
pub const LOOK_VIVID: ToneMapParams =
    ToneMapParams { exposure: 1.2, saturation: 1.3, contrast: 1.2, ..LOOK_NATURAL };

/// What the filmic curve adds to the contrast that was chosen.
const FILMIC_CONTRAST: f32 = 0.12;

impl Default for ToneMapParams {
    fn default() -> Self {
        LOOK_NATURAL
    }
}

/// A step in the contrast curve: `value` (0 to 1, as shown on screen) made darker below the
/// middle and brighter above it, by an amount that fades out towards black and white.
/// `strength` is 0 for no change and must stay under 1.
pub(crate) fn contrast_curve(value: f32, strength: f32) -> f32 {
    value + strength * value * (1.0 - value) * (2.0 * value - 1.0)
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

    /// The brightness in the recording, in nits, that the curve takes for SDR's white.
    pub(crate) fn white_nits(&self) -> f32 {
        clamp_finite(self.target_peak_nits, 203.0, 100.0, 400.0)
            / clamp_finite(self.exposure, 1.0, 0.25, 4.0)
    }

    /// For [`contrast_curve`]: this gives the middle the slope `contrast`.
    pub(crate) fn contrast_strength(&self) -> f32 {
        let filmic = if self.algorithm == ToneMapAlgorithm::Aces { FILMIC_CONTRAST } else { 0.0 };
        (2.0 * (clamp_finite(self.contrast, 1.0, 0.5, 1.5) + filmic - 1.0)).clamp(-0.9, 0.9)
    }

    fn saturation(&self) -> f32 {
        clamp_finite(self.saturation, 1.05, 0.0, 2.0)
    }

    /// For the processor: `zscale` and `tonemap`, with the clip's own measured peak
    /// (`MaxCLL`). Used for small pictures and where the graphics card cannot do it. FFmpeg
    /// has none of the card's curves here, so these are the nearest ones: for the usual look,
    /// measured, 5 to 8 of 255 steps off on average.
    pub fn build_ffmpeg_filter(&self, measured_max_cll: u16) -> String {
        let white = self.white_nits();
        // `npl` is what becomes 1.0, and `peak` is told in the same unit.
        let peak = (measured_max_cll.max(250) as f32 / white).clamp(1.2, 100.0);
        let curve = match self.algorithm {
            ToneMapAlgorithm::Bt2390 => "reinhard:param=0.4",
            ToneMapAlgorithm::Aces => "hable",
            ToneMapAlgorithm::Mobius => "mobius",
        };
        let mut chain = format!(
            "zscale=t=linear:npl={white:.1},format=gbrpf32le,zscale=p=bt709,tonemap=tonemap={curve}:desat=0:peak={peak:.2},zscale=t=bt709:m=bt709:r=tv"
        );
        let (strength, saturation) = (self.contrast_strength(), self.saturation());
        if strength.abs() > 0.005 {
            let x = "clip((val-16)/219,0,1)";
            chain.push_str(&format!(
                ",format=yuv420p,lutyuv=y='16+219*({x}+{strength:.3}*{x}*(1-{x})*(2*{x}-1))'"
            ));
        }
        if (saturation - 1.0).abs() > 0.005 {
            chain.push_str(&format!(",eq=saturation={saturation:.3}"));
        }
        chain.push_str(",format=nv12");
        chain
    }

    /// For the graphics card: `libplacebo`, which finds the peak of each scene itself.
    pub fn build_libplacebo_filter(&self) -> String {
        let curve = match self.algorithm {
            ToneMapAlgorithm::Bt2390 => "bt.2390",
            ToneMapAlgorithm::Aces => "spline",
            ToneMapAlgorithm::Mobius => "mobius",
        };
        let mut shader = String::new();
        // The filter's white is fixed at 203 nits, so the light is moved instead.
        let gain = 203.0 / self.white_nits();
        if (gain - 1.0).abs() > 0.005 {
            shader.push_str(&EXPOSURE_SHADER.replace("GAIN", &format!("{gain:.4}")));
        }
        let strength = self.contrast_strength();
        if strength.abs() > 0.005 {
            shader.push_str(&CONTRAST_SHADER.replace("STRENGTH", &format!("{strength:.4}")));
        }
        let mut steps = String::new();
        if !shader.is_empty() {
            // The option takes its bytes as hexadecimal numbers.
            steps.push_str(":custom_shader_bin=");
            steps.extend(shader.bytes().map(|byte| format!("{byte:02x}")));
        }
        format!(
            "libplacebo=tonemapping={curve}:saturation={:.3}:gamut_mode=perceptual:peak_detect=true:color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv:format=nv12{steps}",
            self.saturation()
        )
    }
}

/// The filter's own `brightness` and `contrast` work on the PQ signal, where adding turns
/// black into grey and multiplying only makes everything brighter. These two steps do what
/// the names say. This one turns the signal into light and back, before the peak is measured.
const EXPOSURE_SHADER: &str = "//!HOOK MAIN
//!BIND HOOKED
//!DESC exposure
vec4 hook() {
    const float m1 = 0.1593017578125, m2 = 78.84375;
    const float c1 = 0.8359375, c2 = 18.8515625, c3 = 18.6875;
    vec4 color = HOOKED_texOff(0);
    vec3 p = pow(clamp(color.rgb, 0.0, 1.0), vec3(1.0 / m2));
    vec3 light = pow(max(p - c1, 0.0) / (c2 - c3 * p), vec3(1.0 / m1));
    p = pow(min(light * GAIN, 1.0), vec3(m1));
    color.rgb = pow((c1 + c2 * p) / (1.0 + c3 * p), vec3(m2));
    return color;
}
";

/// [`contrast_curve`], on the finished SDR picture.
const CONTRAST_SHADER: &str = "//!HOOK PREOUTPUT
//!BIND HOOKED
//!DESC contrast
vec4 hook() {
    vec4 color = HOOKED_texOff(0);
    vec3 x = clamp(color.rgb, 0.0, 1.0);
    color.rgb = x + STRENGTH * x * (1.0 - x) * (2.0 * x - 1.0);
    return color;
}
";

#[cfg(test)]
mod tests {
    use super::*;

    fn with(change: impl Fn(&mut ToneMapParams)) -> ToneMapParams {
        let mut params = LOOK_NATURAL;
        change(&mut params);
        params
    }

    #[test]
    fn the_window_offers_the_same_three_looks() {
        // The window's own test reads this file too (apps/lumaclip-studio/tests/editor.test.mjs).
        let file = include_str!("../tests/data/looks.json");
        let looks: std::collections::BTreeMap<String, ToneMapParams> = serde_json::from_str(file).unwrap();
        let named = |name: &str| looks[name];
        assert_eq!(looks.len(), 3);
        assert_eq!(named("Natural"), LOOK_NATURAL);
        assert_eq!(named("Brighter"), LOOK_BRIGHTER);
        assert_eq!(named("Vivid"), LOOK_VIVID);
    }

    #[test]
    fn the_usual_look_needs_no_extra_steps() {
        let card = LOOK_NATURAL.build_libplacebo_filter();
        assert_eq!(card, "libplacebo=tonemapping=bt.2390:saturation=1.050:gamut_mode=perceptual:peak_detect=true:color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv:format=nv12");
        let processor = LOOK_NATURAL.build_ffmpeg_filter(1000);
        assert_eq!(processor, "zscale=t=linear:npl=203.0,format=gbrpf32le,zscale=p=bt709,tonemap=tonemap=reinhard:param=0.4:desat=0:peak=4.93,zscale=t=bt709:m=bt709:r=tv,eq=saturation=1.050,format=nv12");
    }

    #[test]
    fn exposure_and_target_peak_move_the_same_white_on_both_paths() {
        // Twice the light and half the target are the same picture.
        let (brighter, lower) = (with(|p| p.exposure = 2.0), with(|p| p.target_peak_nits = 101.5));
        assert_eq!(brighter.white_nits(), 101.5);
        assert_eq!(brighter.build_libplacebo_filter(), lower.build_libplacebo_filter());
        assert_eq!(brighter.build_ffmpeg_filter(1000), lower.build_ffmpeg_filter(1000));
        assert!(brighter.build_ffmpeg_filter(1000).contains("npl=101.5"));
        assert!(brighter.build_ffmpeg_filter(1000).contains("peak=9.85"));
        let hex: String = "light * 2.0000".bytes().map(|b| format!("{b:02x}")).collect();
        assert!(brighter.build_libplacebo_filter().contains(&hex));
    }

    #[test]
    fn contrast_never_cuts_off_shadows_or_highlights() {
        for contrast in [0.0, 0.5, 0.7, 1.0, 1.2, 1.5, 99.0, f32::NAN] {
            for algorithm in [ToneMapAlgorithm::Bt2390, ToneMapAlgorithm::Aces] {
                let strength = with(|p| (p.contrast, p.algorithm) = (contrast, algorithm)).contrast_strength();
                let shown: Vec<f32> = (0..=255).map(|v| contrast_curve(v as f32 / 255.0, strength)).collect();
                assert_eq!((shown[0], shown[255]), (0.0, 1.0));
                assert!(shown.is_sorted_by(|a, b| a < b), "contrast {contrast}");
            }
        }
        let middle = |params: ToneMapParams| {
            let strength = params.contrast_strength();
            (contrast_curve(0.51, strength) - contrast_curve(0.49, strength)) / 0.02
        };
        assert!((middle(with(|p| p.contrast = 1.2)) - 1.2).abs() < 0.01);
        assert!((middle(with(|p| p.algorithm = ToneMapAlgorithm::Aces)) - 1.12).abs() < 0.01);
    }

    #[test]
    fn senseless_settings_are_brought_into_range() {
        let odd = ToneMapParams {
            algorithm: ToneMapAlgorithm::Mobius,
            target_peak_nits: f32::INFINITY,
            exposure: -10.0,
            saturation: 50.0,
            contrast: f32::NAN,
        };
        assert_eq!(odd.white_nits(), 203.0 / 0.25);
        let card = odd.build_libplacebo_filter();
        assert!(card.contains("tonemapping=mobius") && card.contains("saturation=2.000"), "{card}");
        assert!(odd.build_ffmpeg_filter(0).contains("tonemap=mobius:desat=0:peak=1.20"));
    }
}
