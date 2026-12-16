pub mod clipboard;
pub mod discord_fit;
pub mod ffmpeg;
pub mod tonemap;

pub use clipboard::{copy_file_to_clipboard, copy_png_and_dib_to_clipboard};
pub use discord_fit::{compute_discord_fit_plan, DiscordFitPlan};
pub use ffmpeg::{
    extract_audio_tracks_and_peaks, generate_filmstrip_frames, generate_preview_proxy,
    generate_tonemapped_thumbnail, grab_still_frame_to_clipboard, probe_ffmpeg_status,
    resolve_ffmpeg_binary, run_ffmpeg_with_progress, run_ffmpeg_with_progress_cancellable,
    try_load_cached_audio_tracks_and_peaks, try_load_cached_filmstrip_frames, AudioTrackPreview,
};
pub use tonemap::{ToneMapAlgorithm, ToneMapParams};

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AspectPreset {
    #[default]
    Original,
    Ratio16x9,
    Ratio9x16,
    Ratio1x1,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CropSettings {
    pub aspect: AspectPreset,
    /// Normalized horizontal pan center `0.0..=1.0` (`0.5` = centered).
    pub pan_x: f32,
    /// Normalized vertical pan center `0.0..=1.0` (`0.5` = centered).
    pub pan_y: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CutRangeMs {
    pub start_ms: u64,
    pub end_ms: u64,
}

fn default_speed_one() -> f32 {
    1.0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EditOptions {
    #[serde(default)]
    pub cut_ranges: Vec<CutRangeMs>,
    #[serde(default = "default_speed_one")]
    pub speed: f32,
    #[serde(default)]
    pub crop: Option<CropSettings>,
    #[serde(default)]
    pub audio_fade: bool,
    #[serde(default)]
    pub cut_fade: bool,
}

impl Default for EditOptions {
    fn default() -> Self {
        Self {
            cut_ranges: Vec::new(),
            speed: 1.0,
            crop: None,
            audio_fade: false,
            cut_fade: false,
        }
    }
}

/// Computes sorted, non-overlapping kept `(start_ms, end_ms)` segments after subtracting `cut_ranges`.
pub fn compute_kept_segments_ms(
    start_ms: u64,
    end_ms: u64,
    cut_ranges: &[CutRangeMs],
) -> Vec<(u64, u64)> {
    if end_ms <= start_ms {
        return Vec::new();
    }

    let mut clamped: Vec<(u64, u64)> = cut_ranges
        .iter()
        .filter_map(|c| {
            let s = c.start_ms.max(start_ms);
            let e = c.end_ms.min(end_ms);
            (e > s).then_some((s, e))
        })
        .collect();
    clamped.sort_unstable_by_key(|&(s, e)| (s, e));

    let mut merged: Vec<(u64, u64)> = Vec::with_capacity(clamped.len());
    for (s, e) in clamped {
        if let Some(last) = merged.last_mut() {
            if s <= last.1 {
                last.1 = last.1.max(e);
                continue;
            }
        }
        merged.push((s, e));
    }

    let mut kept = Vec::new();
    let mut cursor = start_ms;
    for (cs, ce) in merged {
        if cs > cursor && (cs - cursor) >= 40 {
            kept.push((cursor, cs));
        }
        cursor = cursor.max(ce);
    }
    if end_ms > cursor && (end_ms - cursor) >= 40 {
        kept.push((cursor, end_ms));
    }
    kept
}

/// Computes even-aligned `(crop_w, crop_h, x, y)` for `CropSettings` or `None` for `Original`.
pub fn compute_crop_rect(src_w: u32, src_h: u32, crop: &CropSettings) -> Option<(u32, u32, u32, u32)> {
    if src_w < 4 || src_h < 4 {
        return None;
    }
    let target_ar = match crop.aspect {
        AspectPreset::Original => return None,
        AspectPreset::Ratio16x9 => 16.0_f64 / 9.0,
        AspectPreset::Ratio9x16 => 9.0_f64 / 16.0,
        AspectPreset::Ratio1x1 => 1.0_f64,
    };
    let src_ar = (src_w as f64) / (src_h as f64);
    let (crop_w, crop_h) = if (src_ar - target_ar).abs() < 0.01 {
        return None;
    } else if src_ar > target_ar {
        let h = (src_h & !1).max(2);
        let w = (((h as f64 * target_ar).round() as u32) & !1).clamp(2, src_w & !1);
        (w, h)
    } else {
        let w = (src_w & !1).max(2);
        let h = (((w as f64 / target_ar).round() as u32) & !1).clamp(2, src_h & !1);
        (w, h)
    };

    let max_x = src_w.saturating_sub(crop_w);
    let max_y = src_h.saturating_sub(crop_h);
    let x = (((max_x as f32) * crop.pan_x.clamp(0.0, 1.0)).round() as u32 & !1).min(max_x);
    let y = (((max_y as f32) * crop.pan_y.clamp(0.0, 1.0)).round() as u32 & !1).min(max_y);
    Some((crop_w, crop_h, x, y))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrackMixSetting {
    pub track_index: u8,
    pub muted: bool,
    /// Linear gain: `1.0` = 100%, `0.0` = muted, `2.0` = 200%.
    pub gain: f32,
    /// Applies FFmpeg `arnndn` / highpass+afftdn speech noise reduction (ideal for Mic track).
    pub noise_reduction: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ExportMode {
    /// Frame-accurate Smart-Cut preserving native 10-bit HDR metadata (<1s when no re-encode needed).
    LosslessHdr,
    /// GPU Vulkan `libplacebo` HDR -> SDR tone-mapped export (`h264_nvenc` or `av1_nvenc`).
    GpuToneMapSdr {
        tonemap: ToneMapParams,
        use_av1: bool,
    },
    /// Smart BPP-aware Discord size-fitter (`10`, `25`, `50`, `500` MB) + optional auto-clipboard `CF_HDROP`.
    DiscordAutoFit {
        limit_mb: u32,
        use_av1: bool,
        tonemap: ToneMapParams,
        copy_to_clipboard: bool,
    },
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportRequest {
    pub input_path: PathBuf,
    pub output_path: PathBuf,
    pub start_ms: u64,
    pub end_ms: u64,
    pub src_width: u32,
    pub src_height: u32,
    pub src_fps: u32,
    pub src_is_hdr: bool,
    pub src_max_cll: u16,
    pub tracks: Vec<TrackMixSetting>,
    pub mode: ExportMode,
    pub normalize_loudness: bool,
    pub ffmpeg_override: Option<PathBuf>,
    #[serde(default)]
    pub edits: EditOptions,
    #[serde(default = "default_true")]
    pub supports_av1_hw: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportResult {
    pub output_path: PathBuf,
    pub file_size_bytes: u64,
    pub copied_to_clipboard: bool,
}

/// Executes a hardware-accelerated export job (Smart-Cut HDR, GPU `libplacebo` SDR, or Discord Auto-Fit)
/// with streaming `0.0..=1.0` progress callback.
pub fn run_export<F>(req: &ExportRequest, on_progress: F) -> Result<ExportResult>
where
    F: FnMut(f32),
{
    let never_cancel = AtomicBool::new(false);
    run_export_cancellable(req, &never_cancel, on_progress)
}

/// Cancellable variant of [`run_export`] that kills the underlying FFmpeg subprocess if `cancel`
/// is set to `true` and cleans up temporary files atomically.
pub fn run_export_cancellable<F>(
    req: &ExportRequest,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<ExportResult>
where
    F: FnMut(f32),
{
    if cancel.load(Ordering::Relaxed) {
        return Err(anyhow!("Export cancelled"));
    }
    if req.end_ms <= req.start_ms {
        return Err(anyhow!("Export end_ms must be greater than start_ms"));
    }

    let ffmpeg_bin = resolve_ffmpeg_binary(req.ffmpeg_override.as_deref())?;
    let kept_segments = compute_kept_segments_ms(req.start_ms, req.end_ms, &req.edits.cut_ranges);
    if kept_segments.is_empty() {
        return Err(anyhow!("All footage inside the selection was snipped out"));
    }

    let speed = req.edits.speed.clamp(0.5, 2.0);
    let crop_rect = req
        .edits
        .crop
        .as_ref()
        .and_then(|c| compute_crop_rect(req.src_width, req.src_height, c));
    let (eff_w, eff_h) = crop_rect
        .map(|(w, h, _, _)| (w, h))
        .unwrap_or((req.src_width, req.src_height));
    let needs_video_reencode =
        kept_segments.len() > 1 || (speed - 1.0).abs() > 0.01 || crop_rect.is_some();

    if let Some(parent) = req.output_path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let tmp_output = temp_mp4_path(&req.output_path);

    // For single-segment LosslessHdr Smart-Cut (without crop/speed/cuts), align start to the
    // preceding keyframe PTS via ffprobe so stream-copied video and mixed AAC audio start at t=0.
    let aligned_segments: Vec<(f64, f64)> = if kept_segments.len() == 1
        && matches!(req.mode, ExportMode::LosslessHdr)
        && !needs_video_reencode
    {
        let start_s = kept_segments[0].0 as f64 / 1000.0;
        let end_s = kept_segments[0].1 as f64 / 1000.0;
        match ffmpeg::probe_preceding_keyframe_secs(&ffmpeg_bin, &req.input_path, start_s) {
            Some(kf_s) => vec![(kf_s, end_s.max(kf_s + 0.1))],
            None => vec![(start_s, end_s)],
        }
    } else {
        kept_segments
            .iter()
            .map(|&(s, e)| (s as f64 / 1000.0, e as f64 / 1000.0))
            .collect()
    };

    let total_kept_secs: f64 = aligned_segments
        .iter()
        .map(|&(s, e)| (e - s).max(0.05))
        .sum();
    let effective_dur_secs = (total_kept_secs / speed as f64).max(0.1);

    let (copied_to_clipboard_requested, discord_fit_limit_mb, discord_initial_kbps) =
        match &req.mode {
            ExportMode::DiscordAutoFit {
                limit_mb,
                use_av1,
                copy_to_clipboard,
                ..
            } => {
                let plan = compute_discord_fit_plan(
                    *limit_mb,
                    effective_dur_secs,
                    eff_w,
                    eff_h,
                    req.src_fps,
                    *use_av1,
                );
                (*copy_to_clipboard, Some(*limit_mb), Some(plan.video_bitrate_kbps))
            }
            _ => (false, None, None),
        };

    let mut used_libplacebo = req.src_is_hdr && !matches!(req.mode, ExportMode::LosslessHdr);
    let initial_args = build_export_args_for_segments(
        req,
        &tmp_output,
        &aligned_segments,
        crop_rect,
        speed,
        used_libplacebo,
        discord_initial_kbps,
    );

    let first_res = ffmpeg::run_ffmpeg_with_progress_cancellable(
        &ffmpeg_bin,
        &initial_args,
        effective_dur_secs,
        cancel,
        &mut on_progress,
    );

    if let Err(err) = first_res {
        let _ = std::fs::remove_file(&tmp_output);
        if cancel.load(Ordering::Relaxed) || !used_libplacebo {
            return Err(err);
        }
        // Automatic retry using calibrated CPU `zscale` fallback when Vulkan `libplacebo` fails
        tracing::warn!("GPU libplacebo export failed ({err:#}), retrying with CPU zscale fallback");
        used_libplacebo = false;
        let fallback_args = build_export_args_for_segments(
            req,
            &tmp_output,
            &aligned_segments,
            crop_rect,
            speed,
            false,
            discord_initial_kbps,
        );
        if let Err(fallback_err) = ffmpeg::run_ffmpeg_with_progress_cancellable(
            &ffmpeg_bin,
            &fallback_args,
            effective_dur_secs,
            cancel,
            &mut on_progress,
        ) {
            let _ = std::fs::remove_file(&tmp_output);
            return Err(fallback_err);
        }
    }

    let mut file_size_bytes = std::fs::metadata(&tmp_output)
        .with_context(|| format!("Export output missing: {}", tmp_output.display()))?
        .len();

    // If DiscordAutoFit exceeded the decimal MB cap, perform a fast 0.85x bitrate retry.
    if let (Some(limit_mb), Some(initial_kbps)) = (discord_fit_limit_mb, discord_initial_kbps) {
        let max_bytes = (limit_mb.max(1) as u64) * 1_000_000;
        if file_size_bytes > max_bytes && !cancel.load(Ordering::Relaxed) {
            let retry_kbps = ((initial_kbps as f64) * 0.85).round().max(150.0) as u32;
            tracing::warn!(
                "DiscordAutoFit output ({} bytes) exceeded {} MB ({} bytes); retrying at {} kbps",
                file_size_bytes,
                limit_mb,
                max_bytes,
                retry_kbps
            );
            let _ = std::fs::remove_file(&tmp_output);
            let retry_args = build_export_args_for_segments(
                req,
                &tmp_output,
                &aligned_segments,
                crop_rect,
                speed,
                used_libplacebo,
                Some(retry_kbps),
            );
            if let Err(retry_err) = ffmpeg::run_ffmpeg_with_progress_cancellable(
                &ffmpeg_bin,
                &retry_args,
                effective_dur_secs,
                cancel,
                &mut on_progress,
            ) {
                let _ = std::fs::remove_file(&tmp_output);
                return Err(retry_err);
            }
            file_size_bytes = std::fs::metadata(&tmp_output)
                .with_context(|| format!("Export retry output missing: {}", tmp_output.display()))?
                .len();
        }
    }

    if cancel.load(Ordering::Relaxed) {
        let _ = std::fs::remove_file(&tmp_output);
        return Err(anyhow!("Export cancelled"));
    }

    if file_size_bytes == 0 {
        let _ = std::fs::remove_file(&tmp_output);
        return Err(anyhow!(
            "Export produced empty file: {}",
            req.output_path.display()
        ));
    }

    if req.output_path.exists() {
        let _ = std::fs::remove_file(&req.output_path);
    }
    std::fs::rename(&tmp_output, &req.output_path).with_context(|| {
        format!(
            "Failed to finalize export file {} -> {}",
            tmp_output.display(),
            req.output_path.display()
        )
    })?;

    let mut copied_to_clipboard = copied_to_clipboard_requested;
    if copied_to_clipboard {
        if let Err(e) = copy_file_to_clipboard(&req.output_path) {
            tracing::warn!("Failed to copy exported file to clipboard: {e:#}");
            copied_to_clipboard = false;
        }
    }

    on_progress(1.0);
    Ok(ExportResult {
        output_path: req.output_path.clone(),
        file_size_bytes,
        copied_to_clipboard,
    })
}

fn temp_mp4_path(dest: &Path) -> PathBuf {
    let stem = dest
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "export".to_string());
    let tmp_name = format!("{stem}.tmp.mp4");
    match dest.parent() {
        Some(parent) => parent.join(tmp_name),
        None => PathBuf::from(tmp_name),
    }
}

fn sdr_maxrate_cap_kbps(src_height: u32, src_fps: u32, use_av1: bool) -> u32 {
    let high_fps = src_fps >= 100;
    let base_av1_kbps = if src_height >= 2000 {
        if high_fps { 70_000 } else { 45_000 }
    } else if src_height >= 1350 {
        if high_fps { 45_000 } else { 28_000 }
    } else if high_fps {
        28_000
    } else {
        18_000
    };
    if use_av1 {
        base_av1_kbps
    } else {
        (base_av1_kbps * 130) / 100
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_export_args(
    req: &ExportRequest,
    output_path: &Path,
    seek_secs: f64,
    duration_secs: f64,
    use_libplacebo: bool,
    discord_video_kbps_override: Option<u32>,
) -> Vec<String> {
    let crop_rect = req
        .edits
        .crop
        .as_ref()
        .and_then(|c| compute_crop_rect(req.src_width, req.src_height, c));
    let speed = req.edits.speed.clamp(0.5, 2.0);
    build_export_args_for_segments(
        req,
        output_path,
        &[(seek_secs, seek_secs + duration_secs)],
        crop_rect,
        speed,
        use_libplacebo,
        discord_video_kbps_override,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_export_args_for_segments(
    req: &ExportRequest,
    output_path: &Path,
    segments_secs: &[(f64, f64)],
    crop_rect: Option<(u32, u32, u32, u32)>,
    speed: f32,
    use_libplacebo: bool,
    discord_video_kbps_override: Option<u32>,
) -> Vec<String> {
    let multi_segment = segments_secs.len() > 1;
    let total_kept_secs: f64 = segments_secs
        .iter()
        .map(|&(s, e)| (e - s).max(0.05))
        .sum();
    let effective_dur_secs = (total_kept_secs / speed as f64).max(0.1);
    let (eff_w, eff_h) = crop_rect
        .map(|(w, h, _, _)| (w, h))
        .unwrap_or((req.src_width, req.src_height));
    let speed_changed = (speed - 1.0).abs() > 0.01;
    let needs_video_reencode = multi_segment || speed_changed || crop_rect.is_some();
    let stream_copy_hdr = matches!(req.mode, ExportMode::LosslessHdr) && !needs_video_reencode;

    // Build audio filtergraph mixing only unmuted tracks with exact gain sliders
    let active_tracks: Vec<&TrackMixSetting> = req
        .tracks
        .iter()
        .filter(|t| !t.muted && t.gain > 0.001)
        .collect();

    let mut args: Vec<String> = vec![
        "-y".into(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-progress".into(),
        "pipe:1".into(),
    ];

    let base_seek = if multi_segment {
        segments_secs[0].0.max(0.0)
    } else {
        0.0
    };

    if !multi_segment {
        let (seek_secs, end_secs) = segments_secs[0];
        let duration_secs = (end_secs - seek_secs).max(0.1);
        if stream_copy_hdr {
            args.push("-noaccurate_seek".into());
        }
        args.extend([
            "-ss".into(),
            format!("{seek_secs:.3}"),
            "-i".into(),
            req.input_path.to_string_lossy().into_owned(),
            "-t".into(),
            format!("{duration_secs:.3}"),
        ]);
    } else {
        let span = (segments_secs.last().map(|&(_, e)| e).unwrap_or(base_seek) - base_seek)
            .max(0.1)
            + 0.25;
        args.extend([
            "-ss".into(),
            format!("{base_seek:.3}"),
            "-t".into(),
            format!("{span:.3}"),
            "-i".into(),
            req.input_path.to_string_lossy().into_owned(),
        ]);
    }

    let mut filter_parts: Vec<String> = Vec::new();
    let has_audio = !active_tracks.is_empty();

    let append_audio_post = |src_label: &str, parts: &mut Vec<String>| -> String {
        let mut ops: Vec<String> = Vec::new();
        if req.normalize_loudness {
            ops.push("loudnorm=I=-16:TP=-1.5:LRA=11".into());
        }
        if speed_changed {
            ops.push(format!("atempo={speed:.3}"));
        }
        if req.edits.audio_fade {
            let fade_d = 0.30_f64.min(effective_dur_secs * 0.4);
            let fade_out_st = (effective_dur_secs - fade_d).max(0.0);
            ops.push(format!(
                "afade=t=in:st=0:d={fade_d:.3},afade=t=out:st={fade_out_st:.3}:d={fade_d:.3}"
            ));
        }
        if ops.is_empty() {
            src_label.to_string()
        } else {
            parts.push(format!("{src_label}{}[aout]", ops.join(",")));
            "[aout]".to_string()
        }
    };

    let mixed_raw_label: Option<String> = if !has_audio {
        None
    } else {
        let mut lane_labels = Vec::new();
        for (i, t) in active_tracks.iter().enumerate() {
            let lbl = format!("a{i}");
            let mut chain = format!("[0:a:{}]volume={:.3}", t.track_index, t.gain);
            if t.noise_reduction {
                chain.push_str(",highpass=f=80,afftdn=nf=-25");
            }
            chain.push_str(&format!("[{lbl}]"));
            filter_parts.push(chain);
            lane_labels.push(format!("[{lbl}]"));
        }

        if lane_labels.len() == 1 {
            Some(lane_labels[0].clone())
        } else {
            let mix_in = lane_labels.join("");
            filter_parts.push(format!(
                "{mix_in}amix=inputs={}:duration=longest:normalize=0[amixraw]",
                lane_labels.len()
            ));
            Some("[amixraw]".into())
        }
    };

    let (video_base_label, audio_map_label): (String, Option<String>) = if multi_segment {
        let k = segments_secs.len();
        let v_splits: Vec<String> = (0..k).map(|i| format!("[vsp{i}]")).collect();
        filter_parts.push(format!("[0:v:0]split={k}{}", v_splits.join("")));

        let a_splits: Option<Vec<String>> = mixed_raw_label.as_ref().map(|amix_lbl| {
            let lbls: Vec<String> = (0..k).map(|i| format!("[asp{i}]")).collect();
            filter_parts.push(format!("{amix_lbl}asplit={k}{}", lbls.join("")));
            lbls
        });

        let mut concat_inputs = Vec::with_capacity(k * 2);
        for (i, &(s, e)) in segments_secs.iter().enumerate() {
            let rel_s = (s - base_seek).max(0.0);
            let rel_e = (e - base_seek).max(rel_s + 0.05);
            let seg_dur = (rel_e - rel_s).max(0.05);

            let mut v_chain = format!(
                "[vsp{i}]trim=start={rel_s:.3}:end={rel_e:.3},setpts=PTS-STARTPTS"
            );
            let mut a_suffix = String::new();
            if req.edits.cut_fade {
                let fade_half = 0.125_f64.min(seg_dur * 0.35);
                if i > 0 {
                    v_chain.push_str(&format!(",fade=t=in:st=0:d={fade_half:.3}"));
                    a_suffix.push_str(&format!(",afade=t=in:st=0:d={fade_half:.3}"));
                }
                if i + 1 < k {
                    let out_st = (seg_dur - fade_half).max(0.0);
                    v_chain.push_str(&format!(",fade=t=out:st={out_st:.3}:d={fade_half:.3}"));
                    a_suffix.push_str(&format!(",afade=t=out:st={out_st:.3}:d={fade_half:.3}"));
                }
            }
            v_chain.push_str(&format!("[vs{i}]"));
            filter_parts.push(v_chain);
            concat_inputs.push(format!("[vs{i}]"));
            if let Some(ref albls) = a_splits {
                filter_parts.push(format!(
                    "{}atrim=start={rel_s:.3}:end={rel_e:.3},asetpts=PTS-STARTPTS{a_suffix}[as{i}]",
                    albls[i]
                ));
                concat_inputs.push(format!("[as{i}]"));
            }
        }

        if a_splits.is_some() {
            filter_parts.push(format!(
                "{}concat=n={k}:v=1:a=1[vcat][acat]",
                concat_inputs.join("")
            ));
            let final_a = append_audio_post("[acat]", &mut filter_parts);
            ("[vcat]".into(), Some(final_a))
        } else {
            filter_parts.push(format!("{}concat=n={k}:v=1:a=0[vcat]", concat_inputs.join("")));
            ("[vcat]".into(), None)
        }
    } else {
        let final_a = mixed_raw_label
            .as_deref()
            .map(|lbl| append_audio_post(lbl, &mut filter_parts));
        ("[0:v:0]".into(), final_a)
    };

    let mut audio_bitrate_kbps = 192u32;

    if stream_copy_hdr {
        if !filter_parts.is_empty() {
            args.extend(["-filter_complex".into(), filter_parts.join(";")]);
        }
        args.extend(["-map".into(), "0:v:0".into()]);
        if let Some(ref amap) = audio_map_label {
            args.extend(["-map".into(), amap.clone()]);
        }
        args.extend([
            "-c:v".into(),
            "copy".into(),
            "-avoid_negative_ts".into(),
            "make_zero".into(),
        ]);
    } else {
        let append_crop_and_speed = |steps: &mut Vec<String>| {
            if let Some((cw, ch, cx, cy)) = crop_rect {
                steps.push(format!("crop={cw}:{ch}:{cx}:{cy}"));
            }
            if speed_changed {
                steps.push(format!("setpts=PTS/{speed:.4}"));
            }
        };

        match &req.mode {
            ExportMode::LosslessHdr => {
                // Re-encode path for edited HDR/SDR clips (snipped middle, crop, or speed change)
                let mut steps: Vec<String> = Vec::new();
                append_crop_and_speed(&mut steps);
                steps.push(if req.src_is_hdr {
                    "format=p010le".into()
                } else {
                    "format=nv12".into()
                });
                filter_parts.push(format!("{video_base_label}{}[vout]", steps.join(",")));
                args.extend(["-filter_complex".into(), filter_parts.join(";")]);
                args.extend(["-map".into(), "[vout]".into()]);
                if let Some(ref amap) = audio_map_label {
                    args.extend(["-map".into(), amap.clone()]);
                }
                let use_av1 = req.supports_av1_hw;
                let maxrate_kbps = sdr_maxrate_cap_kbps(eff_h, req.src_fps, use_av1);
                let maxrate_str = format!("{maxrate_kbps}k");
                args.extend([
                    "-c:v".into(),
                    if use_av1 { "av1_nvenc" } else { "hevc_nvenc" }.into(),
                    "-preset".into(),
                    "p5".into(),
                    "-cq".into(),
                    "24".into(),
                    "-rc".into(),
                    "vbr".into(),
                    "-b:v".into(),
                    "0".into(),
                    "-maxrate".into(),
                    maxrate_str.clone(),
                    "-bufsize".into(),
                    maxrate_str,
                    "-rc-lookahead".into(),
                    "0".into(),
                    "-spatial-aq".into(),
                    "0".into(),
                    "-temporal-aq".into(),
                    "0".into(),
                ]);
                if !use_av1 && req.src_is_hdr {
                    args.extend(["-profile:v".into(), "main10".into()]);
                }
                if req.src_is_hdr {
                    args.extend([
                        "-color_primaries".into(),
                        "bt2020".into(),
                        "-color_trc".into(),
                        "smpte2084".into(),
                        "-colorspace".into(),
                        "bt2020nc".into(),
                        "-color_range".into(),
                        "tv".into(),
                    ]);
                } else {
                    args.extend([
                        "-color_primaries".into(),
                        "bt709".into(),
                        "-color_trc".into(),
                        "bt709".into(),
                        "-colorspace".into(),
                        "bt709".into(),
                        "-color_range".into(),
                        "tv".into(),
                    ]);
                }
            }
            ExportMode::GpuToneMapSdr { tonemap, use_av1 } => {
                let mut steps: Vec<String> = Vec::new();
                if req.src_is_hdr {
                    let tm_filter = if use_libplacebo {
                        tonemap.build_libplacebo_filter()
                    } else {
                        tonemap.build_ffmpeg_filter(req.src_max_cll)
                    };
                    steps.push(tm_filter);
                }
                append_crop_and_speed(&mut steps);
                steps.push("format=nv12".into());
                filter_parts.push(format!("{video_base_label}{}[vout]", steps.join(",")));

                args.extend(["-filter_complex".into(), filter_parts.join(";")]);
                args.extend(["-map".into(), "[vout]".into()]);
                if let Some(ref amap) = audio_map_label {
                    args.extend(["-map".into(), amap.clone()]);
                }
                if *use_av1 {
                    args.extend([
                        "-c:v".into(),
                        "av1_nvenc".into(),
                        "-preset".into(),
                        "p5".into(),
                        "-cq".into(),
                        "24".into(),
                        "-rc".into(),
                        "vbr".into(),
                    ]);
                } else {
                    args.extend([
                        "-c:v".into(),
                        "h264_nvenc".into(),
                        "-preset".into(),
                        "p5".into(),
                        "-cq".into(),
                        "21".into(),
                        "-rc".into(),
                        "vbr".into(),
                        "-profile:v".into(),
                        "high".into(),
                    ]);
                }
                let maxrate_kbps = sdr_maxrate_cap_kbps(eff_h, req.src_fps, *use_av1);
                let maxrate_str = format!("{maxrate_kbps}k");
                args.extend([
                    "-b:v".into(),
                    "0".into(),
                    "-maxrate".into(),
                    maxrate_str.clone(),
                    "-bufsize".into(),
                    maxrate_str,
                    "-rc-lookahead".into(),
                    "0".into(),
                    "-spatial-aq".into(),
                    "0".into(),
                    "-temporal-aq".into(),
                    "0".into(),
                    "-color_primaries".into(),
                    "bt709".into(),
                    "-color_trc".into(),
                    "bt709".into(),
                    "-colorspace".into(),
                    "bt709".into(),
                    "-color_range".into(),
                    "tv".into(),
                ]);
            }
            ExportMode::DiscordAutoFit {
                limit_mb,
                use_av1,
                tonemap,
                ..
            } => {
                let plan = compute_discord_fit_plan(
                    *limit_mb,
                    effective_dur_secs,
                    eff_w,
                    eff_h,
                    req.src_fps,
                    *use_av1,
                );
                audio_bitrate_kbps = plan.audio_bitrate_kbps;
                let video_kbps = discord_video_kbps_override.unwrap_or(plan.video_bitrate_kbps);

                let mut steps: Vec<String> = Vec::new();
                if req.src_is_hdr {
                    let tm_filter = if use_libplacebo {
                        tonemap.build_libplacebo_filter()
                    } else {
                        tonemap.build_ffmpeg_filter(req.src_max_cll)
                    };
                    steps.push(tm_filter);
                }
                append_crop_and_speed(&mut steps);
                if plan.out_width != eff_w || plan.out_height != eff_h {
                    steps.push(format!(
                        "scale={}:{}:flags=lanczos",
                        plan.out_width, plan.out_height
                    ));
                }
                if plan.out_fps < req.src_fps {
                    steps.push(format!("fps={}", plan.out_fps));
                }
                steps.push("format=nv12".into());
                filter_parts.push(format!("{video_base_label}{}[vout]", steps.join(",")));

                args.extend(["-filter_complex".into(), filter_parts.join(";")]);
                args.extend(["-map".into(), "[vout]".into()]);
                if let Some(ref amap) = audio_map_label {
                    args.extend(["-map".into(), amap.clone()]);
                }

                let v_kbps = format!("{video_kbps}k");

                if *use_av1 {
                    args.extend(["-c:v".into(), "av1_nvenc".into()]);
                } else {
                    args.extend([
                        "-c:v".into(),
                        "h264_nvenc".into(),
                        "-profile:v".into(),
                        "high".into(),
                    ]);
                }
                args.extend([
                    "-preset".into(),
                    "p6".into(),
                    "-multipass".into(),
                    "qres".into(),
                    "-rc".into(),
                    "vbr".into(),
                    "-b:v".into(),
                    v_kbps.clone(),
                    "-maxrate".into(),
                    v_kbps.clone(),
                    "-bufsize".into(),
                    v_kbps,
                    "-rc-lookahead".into(),
                    "0".into(),
                    "-spatial-aq".into(),
                    "0".into(),
                    "-temporal-aq".into(),
                    "0".into(),
                    "-color_primaries".into(),
                    "bt709".into(),
                    "-color_trc".into(),
                    "bt709".into(),
                    "-colorspace".into(),
                    "bt709".into(),
                    "-color_range".into(),
                    "tv".into(),
                ]);
            }
        }
    }

    if audio_map_label.is_some() {
        args.extend([
            "-c:a".into(),
            "aac".into(),
            "-b:a".into(),
            format!("{audio_bitrate_kbps}k"),
            "-ac".into(),
            "2".into(),
            "-ar".into(),
            "48000".into(),
        ]);
    } else {
        args.push("-an".into());
    }

    args.extend([
        "-movflags".into(),
        "+faststart".into(),
        output_path.to_string_lossy().into_owned(),
    ]);

    args
}

pub fn delete_original_after_trim(original: &Path) -> Result<()> {
    if original.exists() {
        std::fs::remove_file(original)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_req(mode: ExportMode) -> ExportRequest {
        ExportRequest {
            input_path: PathBuf::from("in.mp4"),
            output_path: PathBuf::from("out.mp4"),
            start_ms: 1_000,
            end_ms: 11_000,
            src_width: 3840,
            src_height: 2160,
            src_fps: 60,
            src_is_hdr: true,
            src_max_cll: 1000,
            tracks: vec![TrackMixSetting {
                track_index: 0,
                muted: false,
                gain: 1.0,
                noise_reduction: false,
            }],
            mode,
            normalize_loudness: false,
            ffmpeg_override: None,
            edits: EditOptions::default(),
            supports_av1_hw: true,
        }
    }

    #[test]
    fn run_export_rejects_invalid_range() {
        let mut req = sample_req(ExportMode::LosslessHdr);
        req.start_ms = 5_000;
        req.end_ms = 5_000;
        let err = run_export(&req, |_| {}).unwrap_err();
        assert!(err.to_string().contains("end_ms"));

        req.end_ms = 2_000;
        assert!(run_export(&req, |_| {}).is_err());
    }

    #[test]
    fn run_export_cancellable_honors_pre_cancel() {
        let req = sample_req(ExportMode::LosslessHdr);
        let cancel = AtomicBool::new(true);
        let err = run_export_cancellable(&req, &cancel, |_| {}).unwrap_err();
        assert!(err.to_string().contains("cancelled"));
    }

    #[test]
    fn gpu_tonemap_sdr_uses_libplacebo_and_zero_bv_flags() {
        let req = sample_req(ExportMode::GpuToneMapSdr {
            tonemap: ToneMapParams::default(),
            use_av1: true,
        });
        let args = build_export_args(&req, &req.output_path, 1.0, 10.0, true, None);
        let joined = args.join(" ");
        assert!(joined.contains("libplacebo=tonemapping=bt.2390"));
        assert!(joined.contains("-b:v 0"));
        assert!(joined.contains("-rc-lookahead 0"));
        assert!(joined.contains("-spatial-aq 0"));
        assert!(joined.contains("-temporal-aq 0"));
        assert!(joined.contains("-maxrate 45000k"));
        assert!(joined.contains("-bufsize 45000k"));

        let fallback_args = build_export_args(&req, &req.output_path, 1.0, 10.0, false, None);
        let fallback_joined = fallback_args.join(" ");
        assert!(fallback_joined.contains("zscale=t=linear:npl=203.0"));
        assert!(fallback_joined.contains(",format=nv12"));
    }

    #[test]
    fn lossless_hdr_passes_noaccurate_seek_and_avoid_negative_ts() {
        let req = sample_req(ExportMode::LosslessHdr);
        let args = build_export_args(&req, &req.output_path, 1.0, 10.0, false, None);
        let noacc_idx = args.iter().position(|a| a == "-noaccurate_seek").unwrap();
        let input_idx = args.iter().position(|a| a == "-i").unwrap();
        assert!(noacc_idx < input_idx);
        assert!(args.windows(2).any(|w| w == ["-avoid_negative_ts", "make_zero"]));
    }

    #[test]
    fn discord_autofit_sets_exact_maxrate_and_bufsize_cap() {
        let req = sample_req(ExportMode::DiscordAutoFit {
            limit_mb: 10,
            use_av1: false,
            tonemap: ToneMapParams::default(),
            copy_to_clipboard: false,
        });
        let args = build_export_args(&req, &req.output_path, 1.0, 10.0, true, Some(5000));
        let joined = args.join(" ");
        assert!(joined.contains("-b:v 5000k -maxrate 5000k -bufsize 5000k"));
    }

    #[test]
    fn compute_kept_segments_merges_overlaps_and_splits_snipped_middle() {
        let kept = compute_kept_segments_ms(
            1_000,
            20_000,
            &[
                CutRangeMs { start_ms: 5_000, end_ms: 8_000 },
                CutRangeMs { start_ms: 7_500, end_ms: 10_000 },
                CutRangeMs { start_ms: 14_000, end_ms: 16_000 },
            ],
        );
        assert_eq!(kept, vec![(1_000, 5_000), (10_000, 14_000), (16_000, 20_000)]);
    }

    #[test]
    fn compute_crop_rect_computes_even_aligned_aspect_boxes() {
        assert_eq!(
            compute_crop_rect(3840, 2160, &CropSettings { aspect: AspectPreset::Original, pan_x: 0.5, pan_y: 0.5 }),
            None
        );
        // 9:16 portrait crop inside 3840x2160 -> 1214x2160 (2160*9/16 = 1215 rounded even)
        let portrait = compute_crop_rect(
            3840,
            2160,
            &CropSettings { aspect: AspectPreset::Ratio9x16, pan_x: 0.5, pan_y: 0.5 },
        )
        .unwrap();
        assert_eq!(portrait.0 % 2, 0);
        assert_eq!(portrait.1, 2160);
        assert_eq!(portrait.0, 1214);
        assert_eq!(portrait.2, 1312);
        assert_eq!(portrait.3, 0);

        // 1:1 square inside 1920x1080 -> 1080x1080
        let square = compute_crop_rect(
            1920,
            1080,
            &CropSettings { aspect: AspectPreset::Ratio1x1, pan_x: 0.0, pan_y: 0.5 },
        )
        .unwrap();
        assert_eq!(square, (1080, 1080, 0, 0));
    }

    #[test]
    fn edits_build_concat_speed_crop_and_audio_fade_filtergraph() {
        let mut req = sample_req(ExportMode::LosslessHdr);
        req.edits = EditOptions {
            cut_ranges: vec![CutRangeMs { start_ms: 4_000, end_ms: 6_000 }],
            speed: 2.0,
            crop: Some(CropSettings { aspect: AspectPreset::Ratio1x1, pan_x: 0.5, pan_y: 0.5 }),
            audio_fade: true,
            cut_fade: false,
        };
        let args = build_export_args_for_segments(
            &req,
            &req.output_path,
            &[(1.0, 4.0), (6.0, 11.0)],
            Some((2160, 2160, 840, 0)),
            2.0,
            false,
            None,
        );
        let joined = args.join(" ");
        assert!(joined.contains("-ss 1.000 -t 10.250 -i"));
        assert!(joined.contains("trim=start=0.000:end=3.000"));
        assert!(joined.contains("trim=start=5.000:end=10.000"));
        assert!(joined.contains("split=2[vsp0][vsp1]"));
        assert!(joined.contains("concat=n=2:v=1:a=1[vcat][acat]"));
        assert!(joined.contains("crop=2160:2160:840:0"));
        assert!(joined.contains("setpts=PTS/2.0000"));
        assert!(joined.contains("atempo=2.000"));
        assert!(joined.contains("afade=t=in:st=0:d=0.300"));
        assert!(joined.contains("afade=t=out:st=3.700:d=0.300"));
        assert!(!joined.contains(",fade=t=in"));
        assert!(!joined.contains(",fade=t=out"));
        assert!(joined.contains("av1_nvenc"));

        // RTX 20/30 GPU without AV1 NVENC seamlessly falls back to hevc_nvenc main10
        req.supports_av1_hw = false;
        let hevc_args = build_export_args_for_segments(
            &req,
            &req.output_path,
            &[(1.0, 4.0), (6.0, 11.0)],
            Some((2160, 2160, 840, 0)),
            2.0,
            false,
            None,
        );
        let hevc_joined = hevc_args.join(" ");
        assert!(hevc_joined.contains("hevc_nvenc"));
        assert!(hevc_joined.contains("-profile:v main10"));
    }

    #[test]
    fn cut_fade_adds_boundary_dip_fades_between_stitched_segments() {
        let mut req = sample_req(ExportMode::LosslessHdr);
        req.edits.cut_fade = true;
        // Include one short 0.20s middle segment to verify fade_half clamps cleanly (0.20 * 0.35 = 0.070s)
        let args = build_export_args_for_segments(
            &req,
            &req.output_path,
            &[(1.0, 4.0), (5.0, 5.20), (7.0, 10.0)],
            None,
            1.0,
            false,
            None,
        );
        let joined = args.join(" ");
        // Segment 0 (3.0s): out fade only (0.125s starting at 2.875s)
        assert!(joined.contains(
            "[vsp0]trim=start=0.000:end=3.000,setpts=PTS-STARTPTS,fade=t=out:st=2.875:d=0.125[vs0]"
        ));
        assert!(joined.contains(
            "[asp0]atrim=start=0.000:end=3.000,asetpts=PTS-STARTPTS,afade=t=out:st=2.875:d=0.125[as0]"
        ));
        // Segment 1 (0.20s): clamped 0.070s in + out fade (out at 0.130s)
        assert!(joined.contains(
            "[vsp1]trim=start=4.000:end=4.200,setpts=PTS-STARTPTS,fade=t=in:st=0:d=0.070,fade=t=out:st=0.130:d=0.070[vs1]"
        ));
        assert!(joined.contains(
            "[asp1]atrim=start=4.000:end=4.200,asetpts=PTS-STARTPTS,afade=t=in:st=0:d=0.070,afade=t=out:st=0.130:d=0.070[as1]"
        ));
        // Segment 2 (3.0s): in fade only
        assert!(joined.contains(
            "[vsp2]trim=start=6.000:end=9.000,setpts=PTS-STARTPTS,fade=t=in:st=0:d=0.125[vs2]"
        ));
        assert!(joined.contains(
            "[asp2]atrim=start=6.000:end=9.000,asetpts=PTS-STARTPTS,afade=t=in:st=0:d=0.125[as2]"
        ));
    }
}
