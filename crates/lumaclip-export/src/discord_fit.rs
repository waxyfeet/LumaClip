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
    /// `true` when even the smallest picture the plan may use (720p at the reduced frame
    /// rate) gets fewer bits per pixel than looks sharp. The clip still fits; it will look
    /// soft or blocky in motion.
    #[serde(default)]
    pub below_sharpness_floor: bool,
}

/// Below this the picture is not worth sending; a longer clip is reported as not fitting.
pub const DISCORD_FIT_MIN_VIDEO_KBPS: u32 = 250;
const DISCORD_FIT_MIN_AUDIO_KBPS: u32 = 64;
/// NVENC H.264 cannot encode frames wider than this.
pub const H264_NVENC_MAX_DIMENSION: u32 = 4096;
/// The smallest a clip is scaled down to, by its short side: 1280 x 720, or 720 x 1280 for
/// an upright picture. A smaller one would hold up better at very low bitrates, but nobody
/// wants to share it (decided 2026-12-18).
pub const MIN_OUTPUT_HEIGHT: u32 = 720;
/// Share of the size limit the first encode aims at. The file is measured afterwards and
/// encoded again if it is over, so this only has to make a second encode rare.
const BUDGET_SHARE: f64 = 0.96;

/// The frame rate a `src_fps` clip is reduced to when it may not exceed `cap`.
///
/// Showing every second or third frame is smooth; dropping frames in an uneven pattern
/// (144 to 60 keeps two frames, then skips two, then three) judders. So a whole fraction
/// of the source rate is used when one lies within a quarter below the cap, and not under
/// 24: 144 becomes 48 under a cap of 60 and 24 under a cap of 30, 165 becomes 55. Otherwise
/// the cap itself. A speed change is not taken into account.
pub fn reduced_fps(src_fps: u32, cap: u32) -> u32 {
    if src_fps <= cap || cap == 0 {
        return src_fps;
    }
    let lowest_smooth = (cap - cap / 4).max(24).min(cap);
    // Only the divisors that land between `lowest_smooth` and `cap` are worth trying.
    (src_fps.div_ceil(cap)..=src_fps / lowest_smooth)
        .find(|k| src_fps % k == 0)
        .map_or(cap, |k| src_fps / k)
}

/// Computes a size-fit plan for any limit in MB that targets 96% of `limit_mb` (see
/// [`DiscordFitPlan::fits_limit`] for clips that cannot fit at all; the export measures the
/// real file and re-encodes if it still overshoots) while protecting sharpness via a
/// Bits-Per-Pixel (BPP) floor: if fitting a long 4K60 clip into 10 MB would drop BPP below
/// acceptable quality, it steps down resolution (`4K -> 1440p -> 1080p -> 720p`, never below
/// [`MIN_OUTPUT_HEIGHT`]) and then the frame rate (see [`reduced_fps`]). A clip that is still
/// short of bits at 720p is exported at 720p and flagged
/// ([`DiscordFitPlan::below_sharpness_floor`]). The steps go by the short side: an upright
/// 1080 x 1920 picture is a 1080p picture.
pub fn compute_discord_fit_plan(
    limit_mb: u32,
    duration_secs: f64,
    src_width: u32,
    src_height: u32,
    src_fps: u32,
    use_av1: bool,
) -> DiscordFitPlan {
    let dur = duration_secs.max(1.0);
    // Discord enforces decimal MB caps (10 MB = 10_000_000 bytes).
    let budget_bytes = ((limit_mb.max(1) as f64) * 1_000_000.0 * BUDGET_SHARE) as u64;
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
    let (short, long) = (src_width.min(src_height).max(2), src_width.max(src_height).max(2));
    let size = |lines: u32| (align_even(lines), long_side(lines, short, long));
    let bpp_at = |lines: u32, fps: u32| {
        let (short, long) = size(lines);
        (video_bitrate_kbps as f64 * 1000.0) / (short as f64 * long as f64 * fps as f64)
    };
    // The picture's own size first, then down the steps until there are enough bits for it.
    // (Starting from the steps alone always downscaled 16:10 sources such as 1600p/1200p/800p.)
    let largest_with = |fps: u32, top: u32| {
        std::iter::once(top)
            .chain([2160, 1440, 1080, MIN_OUTPUT_HEIGHT].into_iter().filter(|&lines| lines < top))
            .find(|&lines| bpp_at(lines, fps) >= min_bpp)
    };
    let smallest = short.min(MIN_OUTPUT_HEIGHT);
    let fps = reduced_fps(src_fps, 60).max(24);
    let low_fps = reduced_fps(src_fps, 30).max(24);
    let (lines, out_fps) = match largest_with(fps, short.min(2160)) {
        Some(lines) => (lines, fps),
        None if fps <= 30 => (smallest, fps),
        // At half the frame rate a sharper picture may be possible again.
        None => (largest_with(low_fps, short.min(1080)).unwrap_or(smallest), low_fps),
    };
    let below_sharpness_floor = bpp_at(lines, out_fps) < min_bpp;

    let (mut out_short, mut out_long) = size(lines);
    if !use_av1 && out_long > H264_NVENC_MAX_DIMENSION {
        // Super-ultrawide sources (5120x1440): H.264 NVENC cannot open above 4096 wide.
        out_short = align_even(
            (H264_NVENC_MAX_DIMENSION as f64 * short as f64 / long as f64).round() as u32,
        );
        out_long = H264_NVENC_MAX_DIMENSION;
    }
    let (out_width, out_height) =
        if src_height > src_width { (out_short, out_long) } else { (out_long, out_short) };
    let estimated_size_bytes =
        (((video_bitrate_kbps + audio_bitrate_kbps) as f64 * 1000.0 / 8.0) * dur) as u64;

    DiscordFitPlan {
        out_width,
        out_height,
        out_fps,
        video_bitrate_kbps,
        audio_bitrate_kbps,
        estimated_size_bytes,
        fits_limit,
        max_fit_duration_secs,
        below_sharpness_floor,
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

/// The long side of a `short` x `long` picture that is scaled to `lines` on its short one.
fn long_side(lines: u32, short: u32, long: u32) -> u32 {
    let exact = lines as f64 * long as f64 / short as f64;
    // A crop is cut to even numbers, which makes a 9:16 one of a 4K picture 1214 x 2160.
    // Scaled down by that it would miss a phone's 1080 x 1920 by two lines.
    let sixteen_by_nine = lines as f64 * 16.0 / 9.0;
    let meant = if lines != short && (exact - sixteen_by_nine).abs() < 3.0 { sixteen_by_nine } else { exact };
    align_even(meant.round() as u32)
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
    fn upright_and_square_clips_keep_720_lines_on_their_short_side() {
        // 9:16 and 1:1 cut out of 1440p and 4K, 30 s, at the free limit and at twice that.
        for (w, h, limit_mb, wanted) in [
            (810, 1440, 10, (810, 1440, 30)),
            (810, 1440, 20, (810, 1440, 60)),
            (1214, 2160, 10, (720, 1280, 30)),
            (1214, 2160, 20, (720, 1280, 60)),
            (1440, 1440, 10, (720, 720, 60)),
            (1440, 1440, 20, (1080, 1080, 60)),
        ] {
            let p = compute_discord_fit_plan(limit_mb, 30.0, w, h, 60, false);
            assert_eq!((p.out_width, p.out_height, p.out_fps), wanted, "{w}x{h} at {limit_mb} MB");
            assert!(p.fits_limit && !p.below_sharpness_floor);
        }
        // However long they are.
        for (w, h) in [(810, 1440), (1214, 2160), (1080, 1080), (1440, 2560)] {
            for secs in [60.0, 120.0, 240.0] {
                let p = compute_discord_fit_plan(10, secs, w, h, 60, false);
                assert!(p.out_width.min(p.out_height) >= 720, "{w}x{h}, {secs} s: {p:?}");
            }
        }
        // A picture that is smaller to begin with is not blown up.
        let p = compute_discord_fit_plan(10, 60.0, 540, 960, 60, false);
        assert_eq!((p.out_width, p.out_height), (540, 960));
    }

    #[test]
    fn an_upright_clip_gets_the_plan_of_the_same_clip_on_its_side() {
        for secs in 1..240 {
            for (w, h) in [(2560, 1440), (3840, 2160), (1920, 1200), (5120, 1440), (1280, 720)] {
                for av1 in [false, true] {
                    let wide = compute_discord_fit_plan(10, secs as f64, w, h, 60, av1);
                    let tall = compute_discord_fit_plan(10, secs as f64, h, w, 60, av1);
                    let turned = DiscordFitPlan {
                        out_width: tall.out_height,
                        out_height: tall.out_width,
                        ..tall
                    };
                    assert_eq!(wide, turned, "{w}x{h}, {secs} s");
                }
            }
        }
    }

    #[test]
    fn clip_too_long_for_the_limit_is_reported_instead_of_silently_overshooting() {
        // 10 MB = 9.6 MB budget; at 314 kbps minimum that is ~244 s.
        let ok = compute_discord_fit_plan(10, 200.0, 1920, 1080, 60, false);
        assert!(ok.fits_limit);
        let too_long = compute_discord_fit_plan(10, 600.0, 1920, 1080, 60, false);
        assert!(!too_long.fits_limit);
        assert!(too_long.estimated_size_bytes > 10_000_000);
        assert!((240..=248).contains(&too_long.max_fit_duration_secs));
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
        assert!(p.estimated_size_bytes <= (10_000_000_f64 * 0.96) as u64);
        assert!(p.estimated_size_bytes > 9_400_000, "the budget is used: {}", p.estimated_size_bytes);
        assert!(p.estimated_size_bytes < 10_000_000);
        assert!(p.out_height <= 1080);
    }

    #[test]
    fn long_90s_clip_in_10mb_drops_to_30fps_and_stays_under_cap() {
        let p = compute_discord_fit_plan(10, 90.0, 3840, 2160, 60, false);
        assert!(p.estimated_size_bytes < 10_000_000);
        assert_eq!(p.out_fps, 30);
        assert_eq!(p.out_height, 720);
        assert!(p.below_sharpness_floor, "789 kbps is not enough for 720p30 in H.264");
    }

    #[test]
    fn the_picture_is_never_scaled_below_720p() {
        // Clips this long used to go down to 540p. Whatever the limit, length, codec or
        // source, the plan stops at 720p and says when that is not sharp.
        for limit_mb in [10u32, 20, 25, 50, 100] {
            for secs in [5.0, 30.0, 90.0, 240.0, 900.0] {
                for (w, h, fps) in [(3840u32, 2160u32, 60u32), (2560, 1440, 144), (1920, 1080, 60), (1280, 720, 30)] {
                    for av1 in [false, true] {
                        let p = compute_discord_fit_plan(limit_mb, secs, w, h, fps, av1);
                        assert!(p.out_height >= 720, "{limit_mb} MB, {secs} s, {w}x{h}: {}", p.out_height);
                        assert!(p.out_height <= h && p.out_fps <= fps);
                    }
                }
            }
        }
        // A source smaller than 720p is not enlarged.
        let small = compute_discord_fit_plan(10, 120.0, 960, 540, 60, false);
        assert_eq!((small.out_width, small.out_height), (960, 540));
        // A healthy plan is not flagged.
        assert!(!compute_discord_fit_plan(50, 20.0, 1920, 1080, 60, false).below_sharpness_floor);
    }

    #[test]
    fn frame_rates_are_reduced_by_whole_fractions_when_one_is_close() {
        // Nothing to reduce.
        assert_eq!(reduced_fps(60, 60), 60);
        assert_eq!(reduced_fps(30, 60), 30);
        // Every second, third or sixth frame.
        assert_eq!(reduced_fps(120, 60), 60);
        assert_eq!(reduced_fps(240, 60), 60);
        assert_eq!(reduced_fps(144, 60), 48);
        assert_eq!(reduced_fps(165, 60), 55);
        assert_eq!(reduced_fps(100, 60), 50);
        assert_eq!(reduced_fps(60, 30), 30);
        assert_eq!(reduced_fps(50, 30), 25);
        assert_eq!(reduced_fps(144, 30), 24);
        assert_eq!(reduced_fps(90, 30), 30);
        // No whole fraction near the cap: the cap, as before.
        assert_eq!(reduced_fps(75, 60), 60);
        assert_eq!(reduced_fps(165, 30), 30);
        // 46 / 2 is 23, under the 24 the plan would raise it to anyway: the cap.
        assert_eq!(reduced_fps(46, 30), 30);
        // Nothing sensible to do, and nothing slow: no loop over every number up to the rate.
        assert_eq!(reduced_fps(0, 60), 0);
        assert_eq!(reduced_fps(60, 0), 60);
        assert_eq!(reduced_fps(4_294_967_291, 60), 60);
        for src in 1..=1000u32 {
            for cap in 1..=240u32 {
                let out = reduced_fps(src, cap);
                assert!(out <= src && (src <= cap || out <= cap), "{src} under {cap}: {out}");
            }
        }

        // A 144 fps clip is planned at 48, and at 24 when bits are short.
        assert_eq!(compute_discord_fit_plan(100, 10.0, 2560, 1440, 144, false).out_fps, 48);
        assert_eq!(compute_discord_fit_plan(10, 90.0, 2560, 1440, 144, false).out_fps, 24);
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
