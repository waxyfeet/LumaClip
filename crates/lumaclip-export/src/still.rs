//! Writes one captured frame as a screenshot: a PNG every program can open and, for a frame
//! captured in HDR, a JPEG XR file that keeps what the PNG cannot hold.
//!
//! | Captured as                 | PNG                               | HDR original (`.jxr`)        |
//! |-----------------------------|-----------------------------------|------------------------------|
//! | SDR, 8 bit                  | the pixels as they are            | none                         |
//! | SDR, 10 bit                 | rounded to 8 bit                  | none                         |
//! | SDR, half float             | clamped to 0..1, sRGB encoded     | none                         |
//! | HDR, half float (scRGB)     | tone-mapped (see [`ToneMapParams`]) | the pixels as they are     |
//! | HDR, 10 bit (PQ, BT.2020)   | tone-mapped                       | converted to scRGB half float |
//!
//! The tone-map runs on the processor, in this file: a screenshot is taken in the middle of
//! a game, and must not start a second program or a second graphics pipeline to be saved.
//! It takes the same [`ToneMapParams`] as the video exports, but it is its own
//! implementation of the named curves, so a screenshot and an exported frame of the same
//! moment are close, not identical.
//!
//! Both files are written by the imaging component that ships with Windows (WIC).

use crate::tonemap::{contrast_curve, ToneMapAlgorithm, ToneMapParams};
use anyhow::{anyhow, bail, Context, Result};
use lumaclip_core::{RawFrame, RawPixelFormat};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows::core::{GUID, PCWSTR};
use windows::Win32::Foundation::{GENERIC_WRITE, RPC_E_CHANGED_MODE};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_ContainerFormatWmp,
    GUID_WICPixelFormat24bppBGR, GUID_WICPixelFormat64bppRGBAHalf, IWICBitmapFrameEncode,
    IWICImagingFactory, WICBitmapEncoderNoCache,
};
use windows::Win32::System::Com::StructuredStorage::{IPropertyBag2, PROPBAG2};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};

/// scRGB: 1.0 is 80 nits.
const SCRGB_WHITE_NITS: f32 = 80.0;
/// The brightest value the PQ curve can describe.
const PQ_MAX_NITS: f32 = 10_000.0;
/// JPEG XR quality for the HDR original. 1.0 is lossless: the file is the capture.
const HDR_ORIGINAL_QUALITY: f32 = 1.0;

/// What [`write_still`] wrote.
#[derive(Debug, Clone, PartialEq)]
pub struct WrittenStill {
    /// Whether the frame was treated as HDR (captured in HDR and not as plain 8 bit).
    pub is_hdr: bool,
    pub png_bytes: u64,
    /// Size of the HDR original, when one was asked for and written.
    pub hdr_original_bytes: Option<u64>,
    /// Brightest part of an HDR frame in nits (99.9th percentile, like the video's MaxCLL).
    pub peak_nits: Option<u16>,
}

/// Writes `frame` to `png_path` and, when the frame is HDR and `hdr_original_path` is given,
/// to that path as JPEG XR. Both are written under a temporary name first, so a file with
/// the final name is always complete.
///
/// `captured_in_hdr`: the display was in HDR mode when the frame was captured.
///
/// `sdr_white_nits`: how bright Windows showed SDR white on that display ("SDR content
/// brightness"). By that, SDR content - the desktop, an SDR game - is told from HDR, and its
/// PNG is that content as the program drew it, not a tone-mapped one (which came out dark
/// whenever the brightness was set below the tone-map's own white).
///
/// The alpha channel of `frame` is overwritten (set opaque): capture sources leave
/// anything in it.
///
/// A failure to write the HDR original does not fail the screenshot: the PNG is what the
/// user asked for. It is logged and `hdr_original_bytes` stays `None`.
pub fn write_still(
    frame: &mut RawFrame,
    captured_in_hdr: bool,
    sdr_white_nits: Option<f32>,
    tonemap: &ToneMapParams,
    png_path: &Path,
    hdr_original_path: Option<&Path>,
) -> Result<WrittenStill> {
    if !frame.is_consistent() {
        bail!(
            "screenshot frame is malformed ({} x {}, {:?}, {} bytes)",
            frame.width,
            frame.height,
            frame.format,
            frame.data.len()
        );
    }
    let _com = ComGuard::new();
    // 8-bit pixels hold no more than SDR whatever mode the display is in.
    let is_hdr = captured_in_hdr && frame.format != RawPixelFormat::Bgra8;

    if !is_hdr {
        let bgr = sdr_to_bgr8(frame);
        let png_bytes = write_png_bgr8(png_path, frame.width, frame.height, &bgr)?;
        return Ok(WrittenStill {
            is_hdr: false,
            png_bytes,
            hdr_original_bytes: None,
            peak_nits: None,
        });
    }

    let (bgr, peak_nits) = tone_map_to_bgr8(frame, tonemap, sdr_white_nits);
    let png_bytes = write_png_bgr8(png_path, frame.width, frame.height, &bgr)?;
    drop(bgr);

    let hdr_original_bytes = hdr_original_path.and_then(|path| {
        let written = match frame.format {
            RawPixelFormat::RgbaF16 => {
                set_half_alpha_opaque(&mut frame.data);
                write_jxr_rgba_half(path, frame.width, frame.height, &frame.data)
            }
            _ => {
                let half = pq10_to_scrgb_half(&frame.data);
                write_jxr_rgba_half(path, frame.width, frame.height, &half)
            }
        };
        match written {
            Ok(bytes) => Some(bytes),
            Err(e) => {
                tracing::warn!(
                    "Screenshot saved without its HDR original '{}': {e:#}",
                    path.display()
                );
                None
            }
        }
    });

    Ok(WrittenStill {
        is_hdr: true,
        png_bytes,
        hdr_original_bytes,
        peak_nits: Some(peak_nits.round().clamp(0.0, PQ_MAX_NITS) as u16),
    })
}

// ---------------------------------------------------------------------------------------
// Pixel maths
// ---------------------------------------------------------------------------------------

/// PQ (SMPTE ST 2084) signal 0..1 -> nits.
fn pq_to_nits(signal: f32) -> f32 {
    const M1: f32 = 0.159_301_76;
    const M2: f32 = 78.843_75;
    const C1: f32 = 0.835_937_5;
    const C2: f32 = 18.851_563;
    const C3: f32 = 18.6875;
    let e = signal.clamp(0.0, 1.0).powf(1.0 / M2);
    let num = (e - C1).max(0.0);
    let den = C2 - C3 * e;
    PQ_MAX_NITS * (num / den).powf(1.0 / M1)
}

/// Nits -> PQ signal 0..1.
fn nits_to_pq(nits: f32) -> f32 {
    const M1: f32 = 0.159_301_76;
    const M2: f32 = 78.843_75;
    const C1: f32 = 0.835_937_5;
    const C2: f32 = 18.851_563;
    const C3: f32 = 18.6875;
    let y = (nits / PQ_MAX_NITS).clamp(0.0, 1.0).powf(M1);
    ((C1 + C2 * y) / (1.0 + C3 * y)).powf(M2)
}

/// Linear BT.2020 -> linear BT.709 (same white point).
fn bt2020_to_bt709(rgb: [f32; 3]) -> [f32; 3] {
    [
        1.660_491 * rgb[0] - 0.587_641_1 * rgb[1] - 0.072_849_9 * rgb[2],
        -0.124_550_5 * rgb[0] + 1.132_9 * rgb[1] - 0.008_349_4 * rgb[2],
        -0.018_150_8 * rgb[0] - 0.100_578_9 * rgb[1] + 1.118_729_7 * rgb[2],
    ]
}

/// Linear 0..1 -> sRGB encoded 0..1.
fn srgb_encode(linear: f32) -> f32 {
    let l = linear.clamp(0.0, 1.0);
    if l <= 0.003_130_8 {
        12.92 * l
    } else {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    }
}

fn half_to_f32(h: u16) -> f32 {
    let sign = if h & 0x8000 != 0 { -1.0f32 } else { 1.0 };
    let exp = (h >> 10) & 0x1F;
    let frac = (h & 0x3FF) as f32;
    let magnitude = match exp {
        0 => frac * 2f32.powi(-24),
        31 => {
            if frac == 0.0 {
                f32::INFINITY
            } else {
                f32::NAN
            }
        }
        e => (1.0 + frac / 1024.0) * 2f32.powi(e as i32 - 15),
    };
    sign * magnitude
}

/// Nearest half float; values too large for one become the largest finite half.
fn f32_to_half(value: f32) -> u16 {
    if value.is_nan() {
        return 0;
    }
    let sign = if value.is_sign_negative() { 0x8000u16 } else { 0 };
    let v = value.abs();
    if v >= 65_504.0 {
        return sign | 0x7BFF;
    }
    if v < 2f32.powi(-25) {
        return sign;
    }
    let bits = v.to_bits();
    let exp = ((bits >> 23) & 0xFF) as i32 - 127;
    let mantissa = bits & 0x007F_FFFF;
    if exp < -14 {
        // Subnormal half: value = m * 2^-24.
        let m = (v * 2f32.powi(24)).round() as u16;
        return sign | m;
    }
    let mut half_exp = (exp + 15) as u16;
    let mut half_man = (mantissa >> 13) as u16;
    // Round to nearest on the 13 bits that are dropped (ties away from zero is enough here).
    if mantissa & 0x1000 != 0 {
        half_man += 1;
        if half_man == 0x400 {
            half_man = 0;
            half_exp += 1;
        }
    }
    sign | (half_exp << 10) | half_man
}

fn build_half_table() -> Vec<f32> {
    (0..=u16::MAX).map(half_to_f32).collect()
}

/// Sets the alpha of every half-float pixel to 1.0.
fn set_half_alpha_opaque(data: &mut [u8]) {
    const ONE: [u8; 2] = 0x3C00u16.to_le_bytes();
    for px in data.chunks_exact_mut(8) {
        px[6] = ONE[0];
        px[7] = ONE[1];
    }
}

/// 10-bit PQ BT.2020 pixels -> scRGB half-float pixels (opaque).
fn pq10_to_scrgb_half(data: &[u8]) -> Vec<u8> {
    let nits_of_code: Vec<f32> = (0..1024).map(|c| pq_to_nits(c as f32 / 1023.0)).collect();
    let mut out = vec![0u8; data.len() * 2];
    for (src, dst) in data.chunks_exact(4).zip(out.chunks_exact_mut(8)) {
        let v = u32::from_le_bytes([src[0], src[1], src[2], src[3]]);
        let rgb2020 = [
            nits_of_code[(v & 0x3FF) as usize],
            nits_of_code[((v >> 10) & 0x3FF) as usize],
            nits_of_code[((v >> 20) & 0x3FF) as usize],
        ];
        let rgb709 = bt2020_to_bt709(rgb2020);
        for c in 0..3 {
            let h = f32_to_half(rgb709[c] / SCRGB_WHITE_NITS).to_le_bytes();
            dst[c * 2] = h[0];
            dst[c * 2 + 1] = h[1];
        }
        dst[6] = 0x00;
        dst[7] = 0x3C;
    }
    out
}

fn to_u8(encoded: f32) -> u8 {
    (encoded.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

/// An SDR frame as packed 8-bit blue, green, red.
fn sdr_to_bgr8(frame: &RawFrame) -> Vec<u8> {
    let px = frame.width as usize * frame.height as usize;
    let mut out = vec![0u8; px * 3];
    match frame.format {
        RawPixelFormat::Bgra8 => {
            for (src, dst) in frame.data.chunks_exact(4).zip(out.chunks_exact_mut(3)) {
                dst.copy_from_slice(&src[..3]);
            }
        }
        RawPixelFormat::Rgb10A2 => {
            let to8 = |c: u32| ((c * 255 + 511) / 1023) as u8;
            for (src, dst) in frame.data.chunks_exact(4).zip(out.chunks_exact_mut(3)) {
                let v = u32::from_le_bytes([src[0], src[1], src[2], src[3]]);
                dst[0] = to8((v >> 20) & 0x3FF);
                dst[1] = to8((v >> 10) & 0x3FF);
                dst[2] = to8(v & 0x3FF);
            }
        }
        RawPixelFormat::RgbaF16 => {
            let half = build_half_table();
            let ch = |b: &[u8]| to_u8(srgb_encode(half[u16::from_le_bytes([b[0], b[1]]) as usize]));
            for (src, dst) in frame.data.chunks_exact(8).zip(out.chunks_exact_mut(3)) {
                dst[0] = ch(&src[4..6]);
                dst[1] = ch(&src[2..4]);
                dst[2] = ch(&src[0..2]);
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------------------
// Tone-map
// ---------------------------------------------------------------------------------------

/// BT.2390 EETF: brightness `nits` of a picture whose brightest part is `source_peak`,
/// brought into 0..`target` nits. Below the knee nothing changes; above it the curve rolls
/// off so that `source_peak` lands exactly on `target`.
fn curve_bt2390(nits: f32, source_peak: f32, target: f32) -> f32 {
    if source_peak <= target * 1.0001 {
        return nits.min(target);
    }
    let pq_peak = nits_to_pq(source_peak);
    let e1 = (nits_to_pq(nits) / pq_peak).min(1.0);
    let max_lum = nits_to_pq(target) / pq_peak;
    let knee = 1.5 * max_lum - 0.5;
    let e2 = if e1 < knee {
        e1
    } else {
        let t = (e1 - knee) / (1.0 - knee);
        let (t2, t3) = (t * t, t * t * t);
        (2.0 * t3 - 3.0 * t2 + 1.0) * knee
            + (t3 - 2.0 * t2 + t) * (1.0 - knee)
            + (-2.0 * t3 + 3.0 * t2) * max_lum
    };
    pq_to_nits(e2 * pq_peak).min(target)
}

/// Mobius: linear up to 30 % of `target`, then a smooth curve that puts `source_peak` on
/// `target`.
fn curve_mobius(nits: f32, source_peak: f32, target: f32) -> f32 {
    let x = nits / target;
    let peak = source_peak / target;
    if peak <= 1.0001 {
        return nits.min(target);
    }
    const J: f32 = 0.3;
    if x <= J {
        return nits;
    }
    let a = -J * J * (peak - 1.0) / (J * J - 2.0 * J + peak);
    let b = (J * J - 2.0 * J * peak + peak) / (peak - 1.0);
    let y = (b * b + 2.0 * b * J + J * J) / (b - a) * (x + a) / (x + b);
    y.clamp(0.0, 1.0) * target
}

/// The widely used fitted ACES filmic curve (Narkowicz), with its usual 0.6 input scale.
/// It does not look at the picture's peak.
fn curve_aces(nits: f32, target: f32) -> f32 {
    let x = (nits / target) * 0.6;
    let y = (x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14);
    y.clamp(0.0, 1.0) * target
}

/// The tone-map of one frame: which curve, how bright the frame is, and the user's
/// adjustments, prepared once so each pixel costs a table lookup.
struct ToneMapper {
    /// For brightness `m` nits (largest of red, green, blue): the factor that turns the
    /// pixel's nits into linear 0..1 output. Indexed by `(m / 10000)^(1/4)`, which gives
    /// the dark end, where the eye sees small differences, most of the entries.
    gain: Vec<f32>,
    srgb: Vec<u8>,
    /// For [`contrast_curve`].
    contrast: f32,
    saturation: f32,
}

const GAIN_STEPS: usize = 8192;
const SRGB_STEPS: usize = 16384;

fn finite_or(value: f32, fallback: f32, min: f32, max: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        fallback
    }
}

impl ToneMapper {
    fn new(params: &ToneMapParams, frame_peak_nits: f32) -> Self {
        let target = finite_or(params.target_peak_nits, 203.0, 100.0, 400.0);
        let exposure = finite_or(params.exposure, 1.0, 0.25, 4.0);
        let source_peak = (frame_peak_nits * exposure).clamp(target, PQ_MAX_NITS);

        let gain = (0..GAIN_STEPS)
            .map(|i| {
                let root = i as f32 / (GAIN_STEPS - 1) as f32;
                let m = root.powi(4) * PQ_MAX_NITS;
                if m <= 0.0 {
                    // The limit of out / m for m -> 0 of the two curves that start as a
                    // straight line. (ACES starts flatter; black times any gain is black.)
                    return exposure / target;
                }
                let lit = m * exposure;
                let out = match params.algorithm {
                    ToneMapAlgorithm::Bt2390 => curve_bt2390(lit, source_peak, target),
                    ToneMapAlgorithm::Mobius => curve_mobius(lit, source_peak, target),
                    ToneMapAlgorithm::Aces => curve_aces(lit, target),
                };
                out / (m * target)
            })
            .collect();

        Self {
            gain,
            srgb: Self::srgb_table(),
            contrast: params.contrast_strength(),
            saturation: finite_or(params.saturation, 1.05, 0.0, 2.0),
        }
    }

    /// For SDR content shown on an HDR display: `white_nits` becomes white and nothing
    /// else is changed, which gives the picture back as the program drew it.
    fn sdr_content(white_nits: f32) -> Self {
        Self {
            gain: vec![1.0 / white_nits; GAIN_STEPS],
            srgb: Self::srgb_table(),
            contrast: 0.0,
            saturation: 1.0,
        }
    }

    fn srgb_table() -> Vec<u8> {
        (0..SRGB_STEPS)
            .map(|i| to_u8(srgb_encode(i as f32 / (SRGB_STEPS - 1) as f32)))
            .collect()
    }

    /// Linear BT.709 nits -> 8-bit sRGB `[b, g, r]`.
    fn map(&self, nits: [f32; 3]) -> [u8; 3] {
        // A colour outside BT.709 has a negative component; it is cut to the nearest one inside.
        let rgb = [nits[0].max(0.0), nits[1].max(0.0), nits[2].max(0.0)];
        let m = rgb[0].max(rgb[1]).max(rgb[2]);
        let gain = self.gain_for(m);
        let enc = |c: f32| {
            let idx = ((c * gain).clamp(0.0, 1.0) * (SRGB_STEPS - 1) as f32 + 0.5) as usize;
            self.srgb[idx.min(SRGB_STEPS - 1)] as f32 / 255.0
        };
        let mut e = [enc(rgb[0]), enc(rgb[1]), enc(rgb[2])];
        if self.contrast.abs() > 0.001 {
            for c in &mut e {
                *c = contrast_curve(*c, self.contrast);
            }
        }
        if (self.saturation - 1.0).abs() > 0.001 {
            let luma = 0.2126 * e[0] + 0.7152 * e[1] + 0.0722 * e[2];
            for c in &mut e {
                *c = luma + (*c - luma) * self.saturation;
            }
        }
        [to_u8(e[2]), to_u8(e[1]), to_u8(e[0])]
    }

    fn gain_for(&self, m: f32) -> f32 {
        let root = (m / PQ_MAX_NITS).clamp(0.0, 1.0).sqrt().sqrt();
        let pos = root * (GAIN_STEPS - 1) as f32;
        let i = (pos as usize).min(GAIN_STEPS - 2);
        let f = pos - i as f32;
        self.gain[i] + (self.gain[i + 1] - self.gain[i]) * f
    }
}

/// Reads HDR pixels as linear BT.709 nits, whichever of the two HDR formats they are in.
struct HdrReader {
    format: RawPixelFormat,
    half_nits: Vec<f32>,
    pq_nits: Vec<f32>,
}

impl HdrReader {
    fn new(format: RawPixelFormat) -> Self {
        let (half_nits, pq_nits) = match format {
            RawPixelFormat::RgbaF16 => (
                build_half_table()
                    .into_iter()
                    .map(|v| if v.is_finite() { v * SCRGB_WHITE_NITS } else { 0.0 })
                    .collect(),
                Vec::new(),
            ),
            _ => (
                Vec::new(),
                (0..1024).map(|c| pq_to_nits(c as f32 / 1023.0)).collect(),
            ),
        };
        Self {
            format,
            half_nits,
            pq_nits,
        }
    }

    fn bytes_per_pixel(&self) -> usize {
        self.format.bytes_per_pixel()
    }

    #[inline]
    fn nits(&self, px: &[u8]) -> [f32; 3] {
        match self.format {
            RawPixelFormat::RgbaF16 => [
                self.half_nits[u16::from_le_bytes([px[0], px[1]]) as usize],
                self.half_nits[u16::from_le_bytes([px[2], px[3]]) as usize],
                self.half_nits[u16::from_le_bytes([px[4], px[5]]) as usize],
            ],
            _ => {
                let v = u32::from_le_bytes([px[0], px[1], px[2], px[3]]);
                bt2020_to_bt709([
                    self.pq_nits[(v & 0x3FF) as usize],
                    self.pq_nits[((v >> 10) & 0x3FF) as usize],
                    self.pq_nits[((v >> 20) & 0x3FF) as usize],
                ])
            }
        }
    }
}

/// The 99.9th percentile of the pixels' brightness (largest of red, green, blue) in nits:
/// the frame's peak without the few stray pixels that would otherwise set it.
fn frame_peak_nits(frame: &RawFrame, reader: &HdrReader) -> f32 {
    const BINS: usize = 2048;
    let mut hist = vec![0u32; BINS];
    for px in frame.data.chunks_exact(reader.bytes_per_pixel()) {
        let n = reader.nits(px);
        let m = n[0].max(n[1]).max(n[2]).max(0.0);
        let root = (m / PQ_MAX_NITS).min(1.0).sqrt().sqrt();
        hist[((root * (BINS - 1) as f32) as usize).min(BINS - 1)] += 1;
    }
    let total: u64 = hist.iter().map(|&c| c as u64).sum();
    let above_allowed = total / 1000;
    let mut above = 0u64;
    for (i, &count) in hist.iter().enumerate().rev() {
        above += count as u64;
        if above > above_allowed {
            // Upper edge of the bin, so the peak is not understated.
            let root = (i + 1) as f32 / (BINS - 1) as f32;
            return (root.min(1.0).powi(4) * PQ_MAX_NITS).min(PQ_MAX_NITS);
        }
    }
    0.0
}

/// How far a frame's peak may be off the display's SDR white and still be that white: the
/// peak is read from a histogram, and 10-bit PQ rounds.
const SDR_WHITE_TOLERANCE: f32 = 0.05;

/// Whether a frame is SDR content that Windows put on an HDR display. Its brightest part is
/// then SDR white. A dark picture may have no white in it, and a dark HDR scene is not SDR
/// because it is dark, so with less than that the colours decide.
fn is_sdr_content(frame: &RawFrame, reader: &HdrReader, peak: f32, white_nits: f32) -> bool {
    peak <= white_nits * (1.0 + SDR_WHITE_TOLERANCE)
        && (peak >= white_nits * (1.0 - SDR_WHITE_TOLERANCE)
            || drawn_in_sdr_steps(frame, reader, white_nits))
}

/// Whether the colours are the 256 steps of a program that draws in SDR: Windows only makes
/// them brighter, all by the same factor. An HDR game's lie anywhere in between. `false` when
/// there is too little to tell by, and always for 10-bit PQ, which is too coarse to show it.
fn drawn_in_sdr_steps(frame: &RawFrame, reader: &HdrReader, white_nits: f32) -> bool {
    if frame.format != RawPixelFormat::RgbaF16 {
        return false;
    }
    let pixels = frame.data.chunks_exact(reader.bytes_per_pixel());
    let every = (pixels.len() / 4096).max(1);
    let (mut on_a_step, mut looked_at) = (0u32, 0u32);
    for nits in pixels.step_by(every).flat_map(|px| reader.nits(px)) {
        let step = srgb_encode((nits / white_nits).clamp(0.0, 1.0)) * 255.0;
        // Near black everything is close to a step.
        if (8.0..=250.0).contains(&step) {
            looked_at += 1;
            on_a_step += u32::from((step - step.round()).abs() < 0.1);
        }
    }
    // By chance it is every fifth.
    looked_at >= 100 && on_a_step * 10 > looked_at * 6
}

/// An HDR frame as packed 8-bit blue, green, red, and the frame's peak in nits. Tone-mapped,
/// unless it is SDR content shown at `sdr_white_nits` (see [`write_still`]).
fn tone_map_to_bgr8(
    frame: &RawFrame,
    params: &ToneMapParams,
    sdr_white_nits: Option<f32>,
) -> (Vec<u8>, f32) {
    let reader = HdrReader::new(frame.format);
    let peak = frame_peak_nits(frame, &reader);
    // Windows offers 80 to 480 nits; anything far outside is not a reading to trust.
    let sdr_white = sdr_white_nits.filter(|w| w.is_finite() && (40.0..=1000.0).contains(w));
    let mapper = match sdr_white {
        Some(white) if is_sdr_content(frame, &reader, peak, white) => ToneMapper::sdr_content(white),
        _ => ToneMapper::new(params, peak),
    };
    let px = frame.width as usize * frame.height as usize;
    let mut out = vec![0u8; px * 3];
    for (src, dst) in frame
        .data
        .chunks_exact(reader.bytes_per_pixel())
        .zip(out.chunks_exact_mut(3))
    {
        dst.copy_from_slice(&mapper.map(reader.nits(src)));
    }
    (out, peak)
}

// ---------------------------------------------------------------------------------------
// Files
// ---------------------------------------------------------------------------------------

/// COM for the current thread, for as long as the guard lives. A thread that already runs
/// COM in the other threading mode keeps it; that works for the imaging component too.
struct ComGuard {
    initialised: bool,
}

impl ComGuard {
    fn new() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self {
            initialised: hr.is_ok() && hr != RPC_E_CHANGED_MODE,
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.initialised {
            unsafe { CoUninitialize() };
        }
    }
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

fn temp_sibling(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".part");
    path.with_file_name(name)
}

struct ImageSpec<'a> {
    container: GUID,
    pixel_format: GUID,
    bytes_per_pixel: u32,
    /// `ImageQuality` encoder option, for the formats that have one.
    quality: Option<f32>,
    width: u32,
    height: u32,
    pixels: &'a [u8],
}

/// Encodes `spec` into `path` (complete or not at all) and returns the file's size.
fn write_image(path: &Path, spec: &ImageSpec<'_>) -> Result<u64> {
    let stride = spec
        .width
        .checked_mul(spec.bytes_per_pixel)
        .ok_or_else(|| anyhow!("image too wide"))?;
    if spec.pixels.len() as u64 != stride as u64 * spec.height as u64 {
        bail!("image buffer does not match {} x {}", spec.width, spec.height);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("could not create '{}'", parent.display()))?;
    }
    let tmp = temp_sibling(path);
    let encoded = encode_to(&tmp, spec, stride);
    if let Err(e) = encoded {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.context(format!("could not write '{}'", path.display())));
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(anyhow!(e).context(format!("could not write '{}'", path.display())));
    }
    Ok(std::fs::metadata(path).map(|m| m.len()).unwrap_or(0))
}

fn encode_to(tmp: &Path, spec: &ImageSpec<'_>, stride: u32) -> Result<()> {
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .context("Windows imaging component unavailable")?;
        let stream = factory.CreateStream()?;
        let tmp_w = wide(tmp);
        stream
            .InitializeFromFilename(PCWSTR(tmp_w.as_ptr()), GENERIC_WRITE.0)
            .context("could not open the file for writing")?;
        let encoder = factory
            .CreateEncoder(&spec.container, std::ptr::null())
            .context("no encoder for this image format")?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;

        let mut frame: Option<IWICBitmapFrameEncode> = None;
        let mut options: Option<IPropertyBag2> = None;
        encoder.CreateNewFrame(&mut frame, &mut options)?;
        let frame = frame.ok_or_else(|| anyhow!("encoder returned no frame"))?;
        if let (Some(quality), Some(bag)) = (spec.quality, options.as_ref()) {
            let name: Vec<u16> = "ImageQuality\0".encode_utf16().collect();
            let prop = PROPBAG2 {
                pstrName: windows::core::PWSTR(name.as_ptr() as *mut u16),
                ..Default::default()
            };
            let value = windows::core::VARIANT::from(quality);
            bag.Write(1, &prop, &value)
                .context("could not set the image quality")?;
        }
        frame.Initialize(options.as_ref())?;
        frame.SetSize(spec.width, spec.height)?;
        let mut format = spec.pixel_format;
        frame.SetPixelFormat(&mut format)?;
        if format != spec.pixel_format {
            // The encoder would store something else than it is given; the rows below would
            // be misread.
            bail!("the encoder does not take this pixel format");
        }
        frame.WritePixels(spec.height, stride, spec.pixels)?;
        frame.Commit()?;
        encoder.Commit()?;
    }
    Ok(())
}

fn write_png_bgr8(path: &Path, width: u32, height: u32, bgr: &[u8]) -> Result<u64> {
    write_image(
        path,
        &ImageSpec {
            container: GUID_ContainerFormatPng,
            pixel_format: GUID_WICPixelFormat24bppBGR,
            bytes_per_pixel: 3,
            quality: None,
            width,
            height,
            pixels: bgr,
        },
    )
}

fn write_jxr_rgba_half(path: &Path, width: u32, height: u32, rgba_half: &[u8]) -> Result<u64> {
    write_image(
        path,
        &ImageSpec {
            container: GUID_ContainerFormatWmp,
            pixel_format: GUID_WICPixelFormat64bppRGBAHalf,
            bytes_per_pixel: 8,
            quality: Some(HDR_ORIGINAL_QUALITY),
            width,
            height,
            pixels: rgba_half,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::GENERIC_READ;
    use windows::Win32::Graphics::Imaging::{
        GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom,
        WICDecodeMetadataCacheOnDemand,
    };

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "lumaclip_still_{tag}_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Reads an image back through Windows, converted to `format`.
    fn read_image(path: &Path, format: GUID, bytes_per_pixel: u32) -> (u32, u32, Vec<u8>) {
        let _com = ComGuard::new();
        unsafe {
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).unwrap();
            let w = wide(path);
            let decoder = factory
                .CreateDecoderFromFilename(
                    PCWSTR(w.as_ptr()),
                    None,
                    GENERIC_READ,
                    WICDecodeMetadataCacheOnDemand,
                )
                .unwrap();
            let frame = decoder.GetFrame(0).unwrap();
            let conv = factory.CreateFormatConverter().unwrap();
            conv.Initialize(
                &frame,
                &format,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .unwrap();
            let (mut width, mut height) = (0u32, 0u32);
            conv.GetSize(&mut width, &mut height).unwrap();
            let mut buf = vec![0u8; (width * height * bytes_per_pixel) as usize];
            conv.CopyPixels(std::ptr::null(), width * bytes_per_pixel, &mut buf)
                .unwrap();
            (width, height, buf)
        }
    }

    fn half_px(r: f32, g: f32, b: f32, a: f32) -> [u8; 8] {
        let mut px = [0u8; 8];
        for (i, v) in [r, g, b, a].into_iter().enumerate() {
            px[i * 2..i * 2 + 2].copy_from_slice(&f32_to_half(v).to_le_bytes());
        }
        px
    }

    fn pq10_px(r_nits: f32, g_nits: f32, b_nits: f32) -> [u8; 4] {
        let code = |n: f32| (nits_to_pq(n) * 1023.0).round() as u32;
        (code(r_nits) | (code(g_nits) << 10) | (code(b_nits) << 20) | (3 << 30)).to_le_bytes()
    }

    #[test]
    fn pq_curve_matches_the_standard_and_inverts() {
        // ST 2084 reference points: signal 0.5081 is 100 nits, 0.7518 is 1000 nits.
        assert!((pq_to_nits(0.508_078) - 100.0).abs() < 0.5);
        assert!((pq_to_nits(0.751_827) - 1000.0).abs() < 3.0);
        assert!((pq_to_nits(1.0) - 10_000.0).abs() < 1.0);
        assert_eq!(pq_to_nits(0.0), 0.0);
        for nits in [0.0f32, 0.5, 80.0, 203.0, 1000.0, 4000.0, 10_000.0] {
            let back = pq_to_nits(nits_to_pq(nits));
            assert!((back - nits).abs() <= nits * 0.002 + 0.01, "{nits} -> {back}");
        }
    }

    #[test]
    fn half_floats_convert_both_ways() {
        for (bits, value) in [
            (0x0000u16, 0.0f32),
            (0x3C00, 1.0),
            (0xBC00, -1.0),
            (0x4000, 2.0),
            (0x3800, 0.5),
            (0x7BFF, 65504.0),
            (0x0001, 5.960_464_5e-8),
        ] {
            assert_eq!(half_to_f32(bits), value, "{bits:#06x}");
            assert_eq!(f32_to_half(value), bits, "{value}");
        }
        assert_eq!(f32_to_half(1.0e9), 0x7BFF, "too large becomes the largest half");
        assert_eq!(f32_to_half(f32::NAN), 0);
        // Every finite half survives a round trip through f32.
        for bits in 0..=u16::MAX {
            let v = half_to_f32(bits);
            if v.is_finite() && bits != 0x8000 {
                assert_eq!(f32_to_half(v), bits, "{bits:#06x}");
            }
        }
        // Rounds to the nearest half, not down.
        let just_under_one = 1.0 - 2f32.powi(-13);
        assert_eq!(f32_to_half(just_under_one), 0x3C00);
    }

    #[test]
    fn bt2020_white_is_bt709_white() {
        let w = bt2020_to_bt709([100.0, 100.0, 100.0]);
        for c in w {
            assert!((c - 100.0).abs() < 0.01, "{w:?}");
        }
        // Pure BT.2020 green lies outside BT.709: red and blue go negative.
        let g = bt2020_to_bt709([0.0, 100.0, 0.0]);
        assert!(g[0] < 0.0 && g[1] > 100.0 && g[2] < 0.0);
    }

    #[test]
    fn every_curve_rises_and_stays_in_range() {
        let target = 203.0;
        for peak in [250.0f32, 600.0, 1000.0, 4000.0, 10_000.0] {
            let curves: [(&str, Box<dyn Fn(f32) -> f32>); 3] = [
                ("bt2390", Box::new(move |n| curve_bt2390(n, peak, target))),
                ("mobius", Box::new(move |n| curve_mobius(n, peak, target))),
                ("aces", Box::new(move |n| curve_aces(n, target))),
            ];
            for (name, curve) in curves {
                assert!(curve(0.0).abs() < 1e-3, "{name} at 0");
                let mut prev = 0.0f32;
                for step in 0..=2000 {
                    let nits = peak * step as f32 / 2000.0;
                    let out = curve(nits);
                    assert!(out.is_finite(), "{name} peak {peak} at {nits}");
                    assert!(out >= prev - 0.02, "{name} peak {peak} falls at {nits}: {prev} -> {out}");
                    assert!(out <= target + 0.01, "{name} peak {peak} exceeds the target at {nits}: {out}");
                    prev = out;
                }
                if name != "aces" {
                    let top = curve(peak);
                    assert!((top - target).abs() < target * 0.02, "{name}: peak {peak} lands on {top}");
                }
            }
        }
    }

    #[test]
    fn bt2390_leaves_the_dark_part_alone_and_a_dim_frame_untouched() {
        // Below the knee the output is the input.
        for nits in [1.0f32, 10.0, 50.0] {
            let out = curve_bt2390(nits, 1000.0, 203.0);
            assert!((out - nits).abs() < nits * 0.01 + 0.05, "{nits} -> {out}");
        }
        // A frame no brighter than the target is not compressed at all.
        assert!((curve_bt2390(150.0, 203.0, 203.0) - 150.0).abs() < 0.01);
        assert_eq!(curve_bt2390(500.0, 203.0, 203.0), 203.0);
    }

    #[test]
    fn frame_peak_ignores_a_handful_of_stray_pixels() {
        // 100 x 100 at 200 nits with five pixels at 5000: fewer than 0.1 %.
        let mut data = Vec::new();
        for i in 0..10_000 {
            let v = if i < 5 { 5000.0 } else { 200.0 } / SCRGB_WHITE_NITS;
            data.extend_from_slice(&half_px(v, v, v, 1.0));
        }
        let frame = RawFrame {
            width: 100,
            height: 100,
            format: RawPixelFormat::RgbaF16,
            data,
        };
        let reader = HdrReader::new(frame.format);
        let peak = frame_peak_nits(&frame, &reader);
        assert!((200.0..215.0).contains(&peak), "{peak}");
    }

    #[test]
    fn tone_map_keeps_grey_neutral_and_orders_brightness() {
        let neutral = ToneMapParams {
            saturation: 1.0,
            ..ToneMapParams::default()
        };
        let mapper = ToneMapper::new(&neutral, 1000.0);
        let mut prev = 0u8;
        for nits in [0.0f32, 1.0, 10.0, 50.0, 100.0, 203.0, 500.0, 1000.0] {
            let [b, g, r] = mapper.map([nits, nits, nits]);
            assert!(b == g && g == r, "grey {nits} nits became {b},{g},{r}");
            assert!(g >= prev, "{nits} nits is darker than a dimmer grey");
            prev = g;
        }
        assert_eq!(mapper.map([0.0, 0.0, 0.0]), [0, 0, 0]);
        assert!(mapper.map([1000.0, 1000.0, 1000.0])[0] >= 253, "the frame's peak is white");
        // In the untouched range the value is the sRGB encoding of nits / target.
        let [_, g, _] = mapper.map([50.0, 50.0, 50.0]);
        let want = to_u8(srgb_encode(50.0 / 203.0));
        assert!((g as i32 - want as i32).abs() <= 1, "{g} vs {want}");
        // A saturated colour keeps its hue: the largest channel stays the largest.
        let [b, g, r] = mapper.map([800.0, 100.0, 20.0]);
        assert!(r > g && g > b);
        // A colour outside BT.709 does not wrap around.
        assert_eq!(mapper.map([-50.0, 300.0, -10.0])[0], 0);
    }

    #[test]
    fn exposure_brightens_and_saturation_spreads_the_channels() {
        let base = ToneMapper::new(&ToneMapParams { saturation: 1.0, ..Default::default() }, 1000.0);
        let brighter = ToneMapper::new(
            &ToneMapParams { saturation: 1.0, exposure: 2.0, ..Default::default() },
            1000.0,
        );
        assert!(brighter.map([40.0, 40.0, 40.0])[1] > base.map([40.0, 40.0, 40.0])[1]);

        let vivid = ToneMapper::new(&ToneMapParams { saturation: 1.5, ..Default::default() }, 1000.0);
        let [b0, _, r0] = base.map([120.0, 60.0, 30.0]);
        let [b1, _, r1] = vivid.map([120.0, 60.0, 30.0]);
        assert!(r1 > r0 && b1 < b0);

        // Values that are not numbers fall back instead of poisoning the picture.
        let broken = ToneMapParams {
            exposure: f32::NAN,
            contrast: f32::INFINITY,
            saturation: f32::NAN,
            target_peak_nits: f32::NAN,
            ..Default::default()
        };
        let m = ToneMapper::new(&broken, 1000.0);
        assert!(m.map([100.0, 100.0, 100.0])[0] > 0);
    }

    #[test]
    fn an_sdr_frame_is_written_as_it_is() {
        let dir = temp_dir("sdr");
        // 3 x 2, each pixel different, alpha 0 (as window captures deliver it).
        let pixels: [[u8; 4]; 6] = [
            [255, 0, 0, 0],
            [0, 255, 0, 0],
            [0, 0, 255, 0],
            [10, 20, 30, 0],
            [200, 100, 50, 0],
            [255, 255, 255, 0],
        ];
        let mut frame = RawFrame {
            width: 3,
            height: 2,
            format: RawPixelFormat::Bgra8,
            data: pixels.concat(),
        };
        let png = dir.join("shot.png");
        let jxr = dir.join("shot.jxr");
        // Even on an HDR display 8-bit pixels are SDR: no HDR original.
        let res = write_still(&mut frame, true, None, &ToneMapParams::default(), &png, Some(&jxr)).unwrap();
        assert!(!res.is_hdr && res.hdr_original_bytes.is_none() && res.peak_nits.is_none());
        assert!(res.png_bytes > 0 && !jxr.exists());
        assert!(!temp_sibling(&png).exists(), "the temporary file is gone");

        let (w, h, back) = read_image(&png, GUID_WICPixelFormat32bppBGRA, 4);
        assert_eq!((w, h), (3, 2));
        for (i, px) in back.chunks_exact(4).enumerate() {
            assert_eq!(&px[..3], &pixels[i][..3], "pixel {i}");
            assert_eq!(px[3], 255, "the PNG is opaque although the capture's alpha was 0");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ten_bit_and_float_sdr_frames_become_eight_bit() {
        let dir = temp_dir("sdr_deep");
        // 10 bit: 1023 -> 255, 512 -> 128, 0 -> 0 (red, green, blue).
        let v: u32 = 1023 | (512 << 10);
        let mut frame = RawFrame {
            width: 1,
            height: 1,
            format: RawPixelFormat::Rgb10A2,
            data: v.to_le_bytes().to_vec(),
        };
        let png = dir.join("ten.png");
        write_still(&mut frame, false, None, &ToneMapParams::default(), &png, None).unwrap();
        let (_, _, back) = read_image(&png, GUID_WICPixelFormat32bppBGRA, 4);
        assert_eq!(&back[..3], &[0, 128, 255]);

        // Half float on an SDR display: linear 1.0 is white, 0.214 is sRGB 128, above 1 clips.
        let mut frame = RawFrame {
            width: 2,
            height: 1,
            format: RawPixelFormat::RgbaF16,
            data: [half_px(1.0, 0.214, 0.0, 0.0), half_px(4.0, -1.0, 0.0, 0.0)].concat(),
        };
        let png = dir.join("float.png");
        write_still(&mut frame, false, None, &ToneMapParams::default(), &png, None).unwrap();
        let (_, _, back) = read_image(&png, GUID_WICPixelFormat32bppBGRA, 4);
        assert_eq!(back[2], 255);
        assert!((back[1] as i32 - 128).abs() <= 1, "{}", back[1]);
        assert_eq!(back[0], 0);
        assert_eq!(&back[4..7], &[0, 0, 255]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_hdr_frame_gets_a_tone_mapped_png_and_a_lossless_original() {
        let dir = temp_dir("hdr");
        // 4 x 2 scRGB: black, 80-nit white, 1000-nit white, a bright orange, and values a
        // game really produces (alpha left at 0 by the capture).
        let src: [[f32; 3]; 8] = [
            [0.0, 0.0, 0.0],
            [1.0, 1.0, 1.0],
            [12.5, 12.5, 12.5],
            [9.0, 3.0, 0.25],
            [0.01, 0.02, 0.03],
            [2.5, 2.5, 2.5],
            [0.5, 0.25, 0.125],
            [-0.05, 1.5, -0.01],
        ];
        let mut frame = RawFrame {
            width: 4,
            height: 2,
            format: RawPixelFormat::RgbaF16,
            data: src.iter().flat_map(|p| half_px(p[0], p[1], p[2], 0.0)).collect(),
        };
        let png = dir.join("shot.png");
        let jxr = dir.join("shot.jxr");
        let res = write_still(&mut frame, true, None, &ToneMapParams::default(), &png, Some(&jxr)).unwrap();
        assert!(res.is_hdr);
        assert!(res.hdr_original_bytes.unwrap() > 0);
        assert!(res.peak_nits.unwrap() >= 900, "{:?}", res.peak_nits);

        // The original holds the captured values exactly, now opaque.
        let (w, h, back) = read_image(&jxr, GUID_WICPixelFormat64bppRGBAHalf, 8);
        assert_eq!((w, h), (4, 2));
        for (i, px) in back.chunks_exact(8).enumerate() {
            let want = half_px(src[i][0], src[i][1], src[i][2], 1.0);
            assert_eq!(px, &want, "pixel {i} of the HDR original");
        }

        // The PNG: black stays black, brighter stays brighter, nothing is blown out to
        // garbage, and the orange is still orange.
        let (_, _, sdr) = read_image(&png, GUID_WICPixelFormat32bppBGRA, 4);
        let px = |i: usize| [sdr[i * 4 + 2], sdr[i * 4 + 1], sdr[i * 4]]; // r, g, b
        assert_eq!(px(0), [0, 0, 0]);
        assert!(px(1)[1] > 100 && px(1)[1] < 230, "80-nit white: {:?}", px(1));
        assert!(px(5)[1] > px(1)[1] && px(2)[1] > px(5)[1], "brightness order");
        assert!(px(2)[1] >= 250, "the peak is white: {:?}", px(2));
        let orange = px(3);
        assert!(orange[0] > orange[1] && orange[1] > orange[2], "{orange:?}");
        assert_eq!(px(7)[0], 0, "out-of-gamut red is cut, not wrapped");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_pq_frame_matches_the_same_picture_in_scrgb() {
        let dir = temp_dir("pq");
        // The same greys in both HDR formats must give the same PNG.
        let greys = [0.0f32, 40.0, 203.0, 1000.0];
        let mut pq = RawFrame {
            width: 4,
            height: 1,
            format: RawPixelFormat::Rgb10A2,
            data: greys.iter().flat_map(|&n| pq10_px(n, n, n)).collect(),
        };
        let mut sc = RawFrame {
            width: 4,
            height: 1,
            format: RawPixelFormat::RgbaF16,
            data: greys
                .iter()
                .flat_map(|&n| half_px(n / 80.0, n / 80.0, n / 80.0, 1.0))
                .collect(),
        };
        let (png_pq, png_sc, jxr_pq) = (dir.join("pq.png"), dir.join("sc.png"), dir.join("pq.jxr"));
        let tm = ToneMapParams::default();
        write_still(&mut pq, true, None, &tm, &png_pq, Some(&jxr_pq)).unwrap();
        write_still(&mut sc, true, None, &tm, &png_sc, None).unwrap();
        let (_, _, a) = read_image(&png_pq, GUID_WICPixelFormat32bppBGRA, 4);
        let (_, _, b) = read_image(&png_sc, GUID_WICPixelFormat32bppBGRA, 4);
        for (i, (x, y)) in a.iter().zip(b.iter()).enumerate() {
            assert!((*x as i32 - *y as i32).abs() <= 2, "byte {i}: {x} vs {y}");
        }
        // And its original is scRGB: 203 nits is 2.5375.
        let (_, _, orig) = read_image(&jxr_pq, GUID_WICPixelFormat64bppRGBAHalf, 8);
        let g = half_to_f32(u16::from_le_bytes([orig[2 * 8 + 2], orig[2 * 8 + 3]]));
        assert!((g - 203.0 / 80.0).abs() < 0.03, "{g}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Greys cannot tell red from blue: pure BT.2020 red and blue must come out as red and
    /// blue, in the PNG and in the original.
    #[test]
    fn a_pq_frame_keeps_red_red_and_blue_blue() {
        let dir = temp_dir("pqcolour");
        let mut pq = RawFrame {
            width: 2,
            height: 1,
            format: RawPixelFormat::Rgb10A2,
            data: [pq10_px(100.0, 0.0, 0.0), pq10_px(0.0, 0.0, 100.0)].concat(),
        };
        let (png, jxr) = (dir.join("c.png"), dir.join("c.jxr"));
        write_still(&mut pq, true, None, &ToneMapParams::default(), &png, Some(&jxr)).unwrap();

        // PNG read back as blue, green, red, alpha.
        let (_, _, p) = read_image(&png, GUID_WICPixelFormat32bppBGRA, 4);
        assert!(p[2] > 150 && p[0] == 0 && p[1] == 0, "red pixel: {:?}", &p[..3]);
        assert!(p[4] > 150 && p[6] == 0 && p[5] == 0, "blue pixel: {:?}", &p[4..7]);

        // Original: red, green, blue, alpha as half floats; 100 nits of BT.2020 red is
        // 1.6605 x 100 / 80 of BT.709 red, and blue 1.1187 x 100 / 80 of blue.
        let (_, _, o) = read_image(&jxr, GUID_WICPixelFormat64bppRGBAHalf, 8);
        let half = |px: usize, ch: usize| {
            half_to_f32(u16::from_le_bytes([o[px * 8 + ch * 2], o[px * 8 + ch * 2 + 1]]))
        };
        assert!((half(0, 0) - 2.0756).abs() < 0.03 && half(0, 2) < 0.0, "{} {}", half(0, 0), half(0, 2));
        assert!((half(1, 2) - 1.3984).abs() < 0.03 && half(1, 0) < 0.0, "{} {}", half(1, 2), half(1, 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// SDR content on an HDR display (the desktop, an SDR game) sits at the display's SDR
    /// white. Its screenshot is that content again, whatever the brightness is set to;
    /// tone-mapping it gave a grey "white" at low settings.
    #[test]
    fn sdr_content_on_an_hdr_display_comes_back_as_it_was_drawn() {
        let dir = temp_dir("sdrinhdr");
        // What Windows does with sRGB content: decode, then scale so 1.0 is the SDR white.
        let decode = |v: u8| {
            let e = v as f32 / 255.0;
            if e <= 0.04045 { e / 12.92 } else { ((e + 0.055) / 1.055).powf(2.4) }
        };
        let drawn: [[u8; 3]; 5] = [[255, 255, 255], [128, 128, 128], [200, 30, 90], [12, 3, 1], [0, 0, 0]];
        for white in [80.0f32, 120.0, 240.0, 480.0] {
            let scale = white / 80.0;
            let lin = |v: u8| decode(v) * scale;
            let mut sc = RawFrame {
                width: 5,
                height: 1,
                format: RawPixelFormat::RgbaF16,
                data: drawn.iter().flat_map(|c| half_px(lin(c[0]), lin(c[1]), lin(c[2]), 0.0)).collect(),
            };
            // The same greys as 10-bit PQ (grey has the same numbers in both sets of primaries).
            let greys = [255u8, 128, 64, 12, 0];
            let mut pq = RawFrame {
                width: 5,
                height: 1,
                format: RawPixelFormat::Rgb10A2,
                data: greys.iter().flat_map(|&g| { let n = decode(g) * white; pq10_px(n, n, n) }).collect(),
            };
            let (png_sc, png_pq) = (dir.join("sc.png"), dir.join("pq.png"));
            let res = write_still(&mut sc, true, Some(white), &ToneMapParams::default(), &png_sc, None).unwrap();
            assert!(res.is_hdr, "still a capture made in HDR");
            assert!((res.peak_nits.unwrap() as f32 - white).abs() <= white * 0.02 + 1.0, "{res:?} at {white}");
            write_still(&mut pq, true, Some(white), &ToneMapParams::default(), &png_pq, None).unwrap();

            let (_, _, back) = read_image(&png_sc, GUID_WICPixelFormat32bppBGRA, 4);
            for (i, c) in drawn.iter().enumerate() {
                let got = [back[i * 4 + 2], back[i * 4 + 1], back[i * 4]];
                for ch in 0..3 {
                    assert!((got[ch] as i32 - c[ch] as i32).abs() <= 1, "white {white}: drew {c:?}, got {got:?}");
                }
            }
            let (_, _, back) = read_image(&png_pq, GUID_WICPixelFormat32bppBGRA, 4);
            for (i, &g) in greys.iter().enumerate() {
                // 10-bit PQ is coarser than 8-bit sRGB in the darks.
                assert!((back[i * 4] as i32 - g as i32).abs() <= 3, "white {white}: grey {g} came back {}", back[i * 4]);
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Anything brighter than SDR white makes it an HDR picture: tone-mapped as before, and
    /// so is every frame when the display's SDR white is not known.
    #[test]
    fn a_frame_with_highlights_is_still_tone_mapped() {
        let params = ToneMapParams::default();
        let frame = |peak_nits: f32| RawFrame {
            width: 100,
            height: 1,
            format: RawPixelFormat::RgbaF16,
            data: (0..100)
                .flat_map(|i| {
                    // A tenth of the picture is highlight, the rest white at 80 nits.
                    let v = if i < 10 { peak_nits / 80.0 } else { 1.0 };
                    half_px(v, v, v, 1.0)
                })
                .collect(),
        };
        let hdr = frame(1000.0);
        let (mapped, peak) = tone_map_to_bgr8(&hdr, &params, Some(80.0));
        assert!(peak > 900.0);
        assert_eq!(mapped, tone_map_to_bgr8(&hdr, &params, None).0, "same as without a reading");
        assert!(mapped[99 * 3] < 230, "80-nit white next to highlights is not full white");

        // Unknown or nonsensical SDR white: tone-mapped as well.
        let sdr = frame(80.0);
        let plain = tone_map_to_bgr8(&sdr, &params, None).0;
        assert!(plain[0] < 230);
        for bad in [f32::NAN, 0.0, -80.0, 5000.0] {
            assert_eq!(tone_map_to_bgr8(&sdr, &params, Some(bad)).0, plain, "{bad}");
        }
        // Known: restored.
        assert_eq!(tone_map_to_bgr8(&sdr, &params, Some(80.0)).0[0], 255);
        // Just off the SDR white (rounding) still counts as SDR content; clearly off does not.
        assert_eq!(tone_map_to_bgr8(&frame(83.0), &params, Some(80.0)).0[99 * 3], 255);
        assert!(tone_map_to_bgr8(&frame(100.0), &params, Some(80.0)).0[99 * 3] < 255);
    }

    #[test]
    fn a_dark_scene_is_sdr_or_hdr_by_its_colours_and_not_by_being_dark() {
        let params = ToneMapParams::default();
        // 600 pixels without any white, in the steps of an SDR program or between them.
        let frame = |white: f32, off_step: f32| RawFrame {
            width: 600,
            height: 1,
            format: RawPixelFormat::RgbaF16,
            data: (0..600)
                .flat_map(|i| {
                    let drawn = |v: i32| {
                        let e = (v as f32 + off_step * (v % 7) as f32 / 7.0) / 255.0;
                        ((e + 0.055) / 1.055).powf(2.4) * white / 80.0
                    };
                    half_px(drawn(20 + i % 130), drawn(12 + i % 90), drawn(15 + i % 50), 1.0)
                })
                .collect(),
        };
        for white in [120.0, 200.0, 480.0] {
            // A night scene of an SDR game comes back as it was drawn.
            let (mapped, peak) = tone_map_to_bgr8(&frame(white, 0.0), &params, Some(white));
            assert!(peak < 0.5 * white);
            assert!((mapped[100 * 3 + 2] as i32 - 120).abs() <= 1, "{white}: {}", mapped[100 * 3 + 2]);
            // One of an HDR game looks the same whatever Windows' slider says.
            let hdr = frame(white, 1.0);
            let plain = tone_map_to_bgr8(&hdr, &params, None).0;
            assert_eq!(tone_map_to_bgr8(&hdr, &params, Some(white)).0, plain, "{white}");
        }
    }

    /// Not a check: prints how long a 4K screenshot takes and how large its files are.
    /// `cargo test -p lumaclip-export --release -- --ignored --nocapture timing_of_a_4k`
    #[test]
    #[ignore]
    fn timing_of_a_4k_screenshot() {
        let dir = temp_dir("timing");
        let (w, h) = (3840u32, 2160u32);
        // A picture with detail: gradients plus noise, so the files are not unrealistically small.
        let mut seed = 0x2545_F491u32;
        let mut noise = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed >> 8) as f32 / 16_777_216.0
        };
        let mut hdr = Vec::with_capacity((w * h * 8) as usize);
        let mut sdr = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let (fx, fy) = (x as f32 / w as f32, y as f32 / h as f32);
                let n = noise() * 0.06;
                let (r, g, b) = (fx + n, fy + n, (1.0 - fx) * fy + n);
                hdr.extend_from_slice(&half_px(r * 6.0, g * 4.0, b * 3.0, 0.0));
                sdr.extend_from_slice(&[to_u8(b), to_u8(g), to_u8(r), 0]);
            }
        }
        let tm = ToneMapParams::default();
        let mut frame = RawFrame { width: w, height: h, format: RawPixelFormat::RgbaF16, data: hdr };
        let t = std::time::Instant::now();
        let res = write_still(&mut frame, true, None, &tm, &dir.join("hdr.png"), Some(&dir.join("hdr.jxr"))).unwrap();
        println!(
            "4K HDR: {:?} total, PNG {:.1} MB, JXR {:.1} MB, peak {:?} nits",
            t.elapsed(),
            res.png_bytes as f64 / 1e6,
            res.hdr_original_bytes.unwrap() as f64 / 1e6,
            res.peak_nits
        );
        let t = std::time::Instant::now();
        let _ = tone_map_to_bgr8(&frame, &tm, None);
        println!("  of which tone-map: {:?}", t.elapsed());
        let mut frame = RawFrame { width: w, height: h, format: RawPixelFormat::Bgra8, data: sdr };
        let t = std::time::Instant::now();
        let res = write_still(&mut frame, false, None, &tm, &dir.join("sdr.png"), None).unwrap();
        println!("4K SDR: {:?} total, PNG {:.1} MB", t.elapsed(), res.png_bytes as f64 / 1e6);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_frame_that_does_not_fit_its_size_is_refused_and_leaves_no_file() {
        let dir = temp_dir("bad");
        let mut frame = RawFrame {
            width: 4,
            height: 4,
            format: RawPixelFormat::Bgra8,
            data: vec![0u8; 10],
        };
        let png = dir.join("shot.png");
        assert!(write_still(&mut frame, false, None, &ToneMapParams::default(), &png, None).is_err());
        assert!(!png.exists() && !temp_sibling(&png).exists());

        // A folder that cannot be created: an error, not a panic.
        let mut ok = RawFrame {
            width: 1,
            height: 1,
            format: RawPixelFormat::Bgra8,
            data: vec![0u8; 4],
        };
        let blocker = dir.join("file");
        std::fs::write(&blocker, b"x").unwrap();
        let under_file = blocker.join("shot.png");
        assert!(write_still(&mut ok, false, None, &ToneMapParams::default(), &under_file, None).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
