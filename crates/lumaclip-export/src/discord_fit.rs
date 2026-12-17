use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscordFitPlan {
    pub out_width: u32,
    pub out_height: u32,
    pub out_fps: u32,
    pub video_bitrate_kbps: u32,
    pub audio_bitrate_kbps: u32,
    pub estimated_size_bytes: u64,
    /// `false` when the clip is too long for this size even at the lowest usable bitrates.
    #[serde(default)]
    pub fits_limit: bool,
    /// Longest duration (seconds) that can fit this size at the lowest usable bitrates.
    #[serde(default)]
    pub max_fit_duration_secs: u32,
}

/// Below this the picture is not worth sending; a longer clip is reported as not fitting.
pub const DISCORD_FIT_MIN_VIDEO_KBPS: u32 = 250;
const DISCORD_FIT_MIN_AUDIO_KBPS: u32 = 64;
/// NVENC H.264 cannot encode frames wider than this.
pub const H264_NVENC_MAX_DIMENSION: u32 = 4096;

/// Computes a Discord size-fit plan (`10 MB`, `25 MB`, `50 MB`, `500 MB`) that targets 90% of
/// `limit_mb` (see [`DiscordFitPlan::fits_limit`] for clips that cannot fit at all; the export
/// measures the real file and re-encodes if it still overshoots) while protecting sharpness via a
/// Bits-Per-Pixel (BPP) floor: if fitting a long 4K60 clip into 10 MB would drop BPP below
/// acceptable quality, it automatically steps down resolution (`4K -> 1080p -> 720p`) and/or FPS
/// (`60 -> 30`) so the clip looks crisp instead of turning into blocky mush!
pub fn compute_discord_fit_plan(
    limit_mb: u32,
    duration_secs: f64,
    src_width: u32,
    src_height: u32,
    src_fps: u32,
    use_av1: bool,
) -> DiscordFitPlan {
    let dur = duration_secs.max(1.0);
    // Discord enforces decimal MB caps (10 MB = 10_000_000 bytes). Reserve 10% headroom for MP4 muxing/VBR.
    let budget_bytes = ((limit_mb.max(1) as f64) * 1_000_000.0 * 0.90) as u64;
    let total_kbps = ((budget_bytes as f64 * 8.0) / dur / 1000.0) as u32;

    let audio_bitrate_kbps = if total_kbps < 900 {
        DISCORD_FIT_MIN_AUDIO_KBPS
    } else if total_kbps < 2000 {
        96
    } else if total_kbps < 5000 {
        128
    } else {
        160
    };

    let max_video_kbps = if use_av1 { 16_000 } else { 20_000 };
    let min_total_kbps = DISCORD_FIT_MIN_VIDEO_KBPS + DISCORD_FIT_MIN_AUDIO_KBPS;
    let fits_limit = total_kbps >= min_total_kbps;
    let max_fit_duration_secs =
        ((budget_bytes as f64 * 8.0) / 1000.0 / min_total_kbps as f64).floor() as u32;
    let video_bitrate_kbps = total_kbps
        .saturating_sub(audio_bitrate_kbps)
        .clamp(DISCORD_FIT_MIN_VIDEO_KBPS, max_video_kbps);

    // AV1 achieves comparable perceptual sharpness at ~0.65x the BPP of H.264
    let min_bpp = if use_av1 { 0.042_f64 } else { 0.068_f64 };
    let aspect = (src_width.max(2) as f64) / (src_height.max(2) as f64);

    let mut out_h = src_height.min(2160);
    let mut out_fps = src_fps.min(60).max(24);

    // Try the native height first, then step down the tiers until BPP is healthy. (Starting
    // from the tiers alone always downscaled 16:10 sources such as 1600p/1200p/800p.)
    let native_h = src_height.min(2160);
    let height_tiers = [2160u32, 1440, 1080, 720, 540];
    let candidates: Vec<u32> = std::iter::once(native_h)
        .chain(height_tiers.into_iter().filter(|&h| h < native_h))
        .collect();
    for &h in &candidates {
        let w = align_even((h as f64 * aspect).round() as u32);
        let bpp = (video_bitrate_kbps as f64 * 1000.0) / (w as f64 * h as f64 * out_fps as f64);
        out_h = h;
        if bpp >= min_bpp {
            break;
        }
    }

    // If even at 720p60 BPP is tight, drop to 30fps and re-evaluate 1080p/720p
    let cur_w = align_even((out_h as f64 * aspect).round() as u32);
    let cur_bpp =
        (video_bitrate_kbps as f64 * 1000.0) / (cur_w as f64 * out_h as f64 * out_fps as f64);
    if cur_bpp < min_bpp && out_fps > 30 {
        out_fps = 30;
        // With 30fps we might now afford a crisper resolution
        let top_30 = src_height.min(1080);
        let candidates_30: Vec<u32> = std::iter::once(top_30)
            .chain([720u32, 540].into_iter().filter(|&h| h < top_30))
            .collect();
        for &h in &candidates_30 {
            let w = align_even((h as f64 * aspect).round() as u32);
            let bpp = (video_bitrate_kbps as f64 * 1000.0) / (w as f64 * h as f64 * out_fps as f64);
            out_h = h;
            if bpp >= min_bpp {
                break;
            }
        }
    }

    let mut out_w = align_even((out_h as f64 * aspect).round() as u32);
    let mut out_h = align_even(out_h);
    if !use_av1 && out_w > H264_NVENC_MAX_DIMENSION {
        // Super-ultrawide sources (5120x1440): H.264 NVENC cannot open above 4096 wide.
        out_w = H264_NVENC_MAX_DIMENSION;
        out_h = align_even((H264_NVENC_MAX_DIMENSION as f64 / aspect).round() as u32);
    }
    let estimated_size_bytes =
        (((video_bitrate_kbps + audio_bitrate_kbps) as f64 * 1000.0 / 8.0) * dur) as u64;

    DiscordFitPlan {
        out_width: out_w,
        out_height: out_h,
        out_fps,
        video_bitrate_kbps,
        audio_bitrate_kbps,
        estimated_size_bytes,
        fits_limit,
        max_fit_duration_secs,
    }
}

/// Video bitrate for the next attempt after an encode came out at `actual_bytes` > `max_bytes`:
/// scaled by the measured overshoot (aiming 4% under the cap) and always at least 8% lower.
pub(crate) fn discord_retry_video_kbps(
    current_video_kbps: u32,
    actual_bytes: u64,
    max_bytes: u64,
    audio_bitrate_kbps: u32,
    duration_secs: f64,
) -> u32 {
    let audio_bytes = audio_bitrate_kbps as f64 * 125.0 * duration_secs.max(0.1);
    let actual = actual_bytes as f64;
    let target = max_bytes as f64 * 0.96;
    let video_actual = (actual - audio_bytes).max(actual * 0.25);
    let video_target = (target - audio_bytes).max(target * 0.25);
    let scaled = current_video_kbps as f64 * video_target / video_actual;
    scaled.min(current_video_kbps as f64 * 0.92).round().max(80.0) as u32
}

fn align_even(v: u32) -> u32 {
    (v & !1).max(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sixteen_by_ten_sources_keep_native_height_when_the_budget_allows() {
        for (w, h) in [(2560u32, 1600u32), (1920, 1200), (1280, 800)] {
            let p = compute_discord_fit_plan(500, 20.0, w, h, 60, false);
            assert_eq!((p.out_width, p.out_height), (w, h), "{w}x{h} should not be resampled");
            assert!(p.fits_limit);
        }
    }

    #[test]
    fn clip_too_long_for_the_limit_is_reported_instead_of_silently_overshooting() {
        // 10 MB = 9 MB budget; at 314 kbps minimum that is ~229 s.
        let ok = compute_discord_fit_plan(10, 200.0, 1920, 1080, 60, false);
        assert!(ok.fits_limit);
        let too_long = compute_discord_fit_plan(10, 600.0, 1920, 1080, 60, false);
        assert!(!too_long.fits_limit);
        assert!(too_long.estimated_size_bytes > 10_000_000);
        assert!((225..=232).contains(&too_long.max_fit_duration_secs));
    }

    #[test]
    fn h264_plan_never_exceeds_the_nvenc_width_limit() {
        // 30 fps source with a large budget: the plan would otherwise keep 5120x1440.
        let h264 = compute_discord_fit_plan(500, 10.0, 5120, 1440, 30, false);
        assert_eq!((h264.out_width, h264.out_height), (4096, 1152));
        let av1 = compute_discord_fit_plan(500, 10.0, 5120, 1440, 30, true);
        assert_eq!(av1.out_width, 5120);
    }

    #[test]
    fn retry_bitrate_follows_the_measured_overshoot() {
        // 12 MB produced for a 10 MB cap over 60 s with 96 kbps audio (0.72 MB).
        let next = discord_retry_video_kbps(1_200, 12_000_000, 10_000_000, 96, 60.0);
        // video share must shrink from 11.28 MB to 8.88 MB -> ~0.787x
        assert!((930..=960).contains(&next), "got {next}");
        // A tiny overshoot still steps down by at least 8%.
        assert!(discord_retry_video_kbps(1_000, 10_050_000, 10_000_000, 96, 60.0) <= 920);
    }

    #[test]
    fn fits_15s_4k_clip_into_10mb_cleanly() {
        let p = compute_discord_fit_plan(10, 15.0, 3840, 2160, 60, false);
        assert!(p.estimated_size_bytes <= (10_000_000_f64 * 0.90) as u64 + 16_384);
        assert!(p.estimated_size_bytes < 10_000_000);
        assert!(p.out_height <= 1080);
    }

    #[test]
    fn long_90s_clip_in_10mb_drops_to_30fps_and_stays_under_cap() {
        let p = compute_discord_fit_plan(10, 90.0, 3840, 2160, 60, false);
        assert!(p.estimated_size_bytes < 10_000_000);
        assert_eq!(p.out_fps, 30);
        assert!(p.out_height <= 720);
    }

    #[test]
    fn av1_allows_higher_resolution_than_h264_for_same_budget() {
        let h264 = compute_discord_fit_plan(10, 20.0, 2560, 1440, 60, false);
        let av1 = compute_discord_fit_plan(10, 20.0, 2560, 1440, 60, true);
        assert!(av1.out_height >= h264.out_height);
    }

    #[test]
    fn clamps_max_video_bitrate_for_h264_and_av1() {
        // Short 2s clips or large caps stay within sane bitrate ceilings (16 Mbps AV1 / 20 Mbps H.264)
        let h264 = compute_discord_fit_plan(500, 2.0, 3840, 2160, 60, false);
        let av1 = compute_discord_fit_plan(500, 2.0, 3840, 2160, 60, true);
        assert_eq!(h264.video_bitrate_kbps, 20_000);
        assert_eq!(av1.video_bitrate_kbps, 16_000);

        let short_10mb = compute_discord_fit_plan(10, 2.0, 3840, 2160, 60, false);
        assert!(short_10mb.video_bitrate_kbps <= 20_000);
        assert!(short_10mb.estimated_size_bytes < 5_500_000);
    }
}
