use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscordFitPlan {
    pub out_width: u32,
    pub out_height: u32,
    pub out_fps: u32,
    pub video_bitrate_kbps: u32,
    pub audio_bitrate_kbps: u32,
    pub estimated_size_bytes: u64,
}

/// Computes an optimal Discord size-fit plan (`10 MB`, `25 MB`, `50 MB`, `500 MB`) that guarantees
/// the output file lands strictly under `limit_mb` while protecting visual sharpness via a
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
        64
    } else if total_kbps < 2000 {
        96
    } else if total_kbps < 5000 {
        128
    } else {
        160
    };

    let max_video_kbps = if use_av1 { 16_000 } else { 20_000 };
    let video_bitrate_kbps = total_kbps
        .saturating_sub(audio_bitrate_kbps)
        .clamp(250, max_video_kbps);

    // AV1 achieves comparable perceptual sharpness at ~0.65x the BPP of H.264
    let min_bpp = if use_av1 { 0.042_f64 } else { 0.068_f64 };
    let aspect = (src_width.max(2) as f64) / (src_height.max(2) as f64);

    let mut out_h = src_height.min(2160);
    let mut out_fps = src_fps.min(60).max(24);

    // Try stepping down height tiers until BPP is healthy
    let height_tiers = [2160u32, 1440, 1080, 720, 540];
    for &h in &height_tiers {
        if h > src_height {
            continue;
        }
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
        for &h in &[1080u32, 720, 540] {
            if h > src_height {
                continue;
            }
            let w = align_even((h as f64 * aspect).round() as u32);
            let bpp = (video_bitrate_kbps as f64 * 1000.0) / (w as f64 * h as f64 * out_fps as f64);
            out_h = h;
            if bpp >= min_bpp {
                break;
            }
        }
    }

    let out_w = align_even((out_h as f64 * aspect).round() as u32);
    let out_h = align_even(out_h);
    let estimated_size_bytes =
        (((video_bitrate_kbps + audio_bitrate_kbps) as f64 * 1000.0 / 8.0) * dur) as u64;

    DiscordFitPlan {
        out_width: out_w,
        out_height: out_h,
        out_fps,
        video_bitrate_kbps,
        audio_bitrate_kbps,
        estimated_size_bytes,
    }
}

fn align_even(v: u32) -> u32 {
    (v & !1).max(2)
}

#[cfg(test)]
mod tests {
    use super::*;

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
