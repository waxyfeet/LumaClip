pub mod clipboard;
pub mod discord_fit;
pub mod ffmpeg;
#[cfg(test)]
mod cut_tests;
#[cfg(test)]
mod picture_tests;
mod drive;
mod frame_rate;
mod mp4_index;
mod pictures;
mod process;
pub mod shrink;
pub mod still;
pub mod tonemap;

pub use clipboard::{copy_file_to_clipboard, copy_files_to_clipboard, copy_png_and_dib_to_clipboard};
pub use discord_fit::{compute_discord_fit_plan, reduced_fps, DiscordFitPlan, MIN_OUTPUT_HEIGHT};
pub use ffmpeg::{
    count_audio_streams, extract_audio_tracks_and_peaks, generate_preview_proxy,
    probe_ffmpeg_status, probe_video_codec_name, resolve_ffmpeg_binary, run_ffmpeg_with_progress,
    run_ffmpeg_with_progress_cancellable, try_load_cached_audio_tracks_and_peaks,
    AudioTrackPreview,
};
pub use pictures::{
    generate_filmstrip_frames, generate_filmstrip_part, generate_image_thumbnail,
    generate_tonemapped_thumbnail, grab_still_frame_to_clipboard, render_sdr_still,
    try_load_cached_filmstrip_frames, StripFrame,
};
pub use still::{write_still, WrittenStill};
pub use tonemap::{
    ToneMapAlgorithm, ToneMapParams, LOOK_BRIGHTER, LOOK_NATURAL, LOOK_VIVID,
};

use anyhow::{anyhow, Context, Result};
use ffmpeg::Evened;
use lumaclip_core::ClipCodec;
use mp4_index::{Mp4Index, Track};
pub use lumaclip_core::{ExportCodec, ExportQuality, OutputOptions};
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
/// Width over height of a crop preset. `None` for no crop.
fn aspect_ratio(aspect: AspectPreset) -> Option<f64> {
    match aspect {
        AspectPreset::Original => None,
        AspectPreset::Ratio16x9 => Some(16.0 / 9.0),
        AspectPreset::Ratio9x16 => Some(9.0 / 16.0),
        AspectPreset::Ratio1x1 => Some(1.0),
    }
}

pub fn compute_crop_rect(src_w: u32, src_h: u32, crop: &CropSettings) -> Option<(u32, u32, u32, u32)> {
    if src_w < 4 || src_h < 4 {
        return None;
    }
    let target_ar = aspect_ratio(crop.aspect)?;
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
    /// Speech noise reduction (highpass and afftdn), for a microphone. Only when asked for:
    /// it changes the sound, and the editor cannot play what it does.
    #[serde(default)]
    pub noise_reduction: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ExportMode {
    /// Smart-Cut preserving native 10-bit HDR metadata. A plain trim is a stream copy that
    /// plays from the exact frame (see [`ExportResult::hidden_lead_ms`]); edits re-encode.
    LosslessHdr,
    /// GPU Vulkan `libplacebo` HDR -> SDR tone-mapped export (`h264_nvenc` or `av1_nvenc`).
    GpuToneMapSdr {
        tonemap: ToneMapParams,
        use_av1: bool,
    },
    /// Smart BPP-aware size-fitter for any limit in MB + optional auto-clipboard `CF_HDROP`.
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

/// Share of the bitrate ceiling a quality setting may use.
///
/// A quality setting sets two things. The encoder's quality target ([`sdr_cq`]) decides the
/// calm parts of a clip. The bitrate ceiling decides the busy parts, where every quality
/// target asks for more than the ceiling allows: Best may use all of what the recording's
/// busiest second takes, Balanced three quarters, Smaller half.
fn ceiling_share(quality: ExportQuality) -> f64 {
    match quality {
        ExportQuality::Smaller => 0.5,
        ExportQuality::Balanced => 0.75,
        ExportQuality::Best => 1.0,
    }
}

/// What is known of the video that an export keeps of its source file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceVideo {
    /// Bitrate of the busiest second of the kept footage.
    pub peak_kbps: u32,
    pub codec: ClipCodec,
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
    /// Keep every unmuted audio lane as its own output audio stream instead of mixing them
    /// down to a single stereo track. Used when the output stays in the Library (Save as New
    /// Clip / Overwrite Original) so the per-lane mixer keeps working on the result.
    #[serde(default)]
    pub preserve_audio_tracks: bool,
    /// The Export tab's choices. `None`: see [`OutputOptions`].
    #[serde(default)]
    pub output: Option<OutputOptions>,
    /// The caller replaces or deletes the input once the export has succeeded. Then nothing
    /// may be missing from the new file: a part that cannot be read makes the export fail,
    /// where a mere copy would skip over it as a player does.
    #[serde(default)]
    pub replaces_original: bool,
    /// Measured by the export itself when `output` is set; a caller leaves it `None`.
    #[serde(skip)]
    pub src_video: Option<SourceVideo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportResult {
    pub output_path: PathBuf,
    pub file_size_bytes: u64,
    pub copied_to_clipboard: bool,
    /// Real duration of the written file, read back from it.
    #[serde(default)]
    pub duration_ms: u64,
    /// Source ranges that actually ended up in the output: the requested ones, moved by less
    /// than a frame so that each starts with the frame that was on screen.
    #[serde(default)]
    pub kept_segments_ms: Vec<(u64, u64)>,
    /// How much of the recording from before the start is still inside the file. Players
    /// skip it and nothing LumaClip makes from the file shows it, but it can be dug out:
    /// worth a word when such a file leaves the PC. At most the distance between two key
    /// frames (3 s), pictures only, and `0` whenever the picture was encoded again.
    #[serde(default)]
    pub hidden_lead_ms: u64,
    /// Playback speed applied to the kept ranges.
    #[serde(default = "default_speed_one")]
    pub speed: f32,
    /// `true` when the video stream was copied bit-exact (no re-encode).
    #[serde(default)]
    pub video_stream_copied: bool,
    /// `true` when an HDR clip was tone-mapped by the CPU (`zscale`) fallback because the
    /// first attempt, with the GPU tone-mapper (`libplacebo`), failed. The two do not use the
    /// same curves, so the picture differs from a GPU export of the same clip; the user is
    /// told (see [`Self::tonemap_fallback_notice`]).
    #[serde(default)]
    pub tonemap_cpu_fallback: bool,
    /// Why the first attempt failed, as far as FFmpeg's output tells. `None` without a
    /// fallback.
    #[serde(default)]
    pub tonemap_fallback_cause: Option<TonemapFallbackCause>,
    /// The FFmpeg video encoder that wrote the file (`h264_nvenc`, `hevc_nvenc`,
    /// `av1_nvenc`), or `copy` when the video stream was copied.
    #[serde(default)]
    pub video_encoder: Option<String>,
}

/// The `-c:v` value of an FFmpeg command line: its video encoder, or `copy`.
fn video_encoder_of(args: &[String]) -> Option<String> {
    let flag = args.iter().rposition(|arg| arg == "-c:v")?;
    args.get(flag + 1).cloned()
}

/// Why an HDR -> SDR export ended up on the CPU tone-mapper. Only what FFmpeg's output
/// says for certain is told apart: whether a failure will repeat cannot be read from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TonemapFallbackCause {
    /// FFmpeg reported that it has no `libplacebo` filter: this FFmpeg build cannot
    /// tone-map on the GPU at all.
    FilterMissing,
    /// The attempt with the GPU tone-mapper failed in some other way: the graphics driver,
    /// video memory in use by a game, the encoder, or anything else.
    AttemptFailed,
}

/// Shown when the attempt with the GPU tone-mapper failed and the CPU one was used. Also
/// the text for results saved before the cause was recorded.
pub const TONEMAP_CPU_FALLBACK_NOTICE: &str = "The export with the GPU tone-mapper failed, so this clip was tone-mapped on the CPU instead. It uses a different tone curve, so brightness and colour can differ from a GPU export of the same clip. If this was a one-off (for example a game was using all the video memory), exporting again gives the normal result; if it happens every time, GPU tone-mapping does not work with this PC's graphics driver.";

/// Shown when the FFmpeg in use has no GPU tone-mapper.
pub const TONEMAP_FILTER_MISSING_NOTICE: &str = "The FFmpeg that LumaClip is using has no GPU tone-mapper (the libplacebo filter), so this clip was tone-mapped on the CPU instead. It uses a different tone curve, so brightness and colour can differ from an export made with an FFmpeg that has it.";

/// Reads the cause of a failed GPU tone-map attempt out of FFmpeg's error output.
fn classify_tonemap_failure(error_text: &str) -> TonemapFallbackCause {
    // FFmpeg: "[AVFilterGraph @ 0x...] No such filter: 'libplacebo'". Both on one line,
    // so that a file path which happens to contain the word decides nothing. An FFmpeg
    // without Vulkan altogether says "Invalid device specification "vulkan=...": unknown
    // device type".
    let filter_missing = error_text.lines().any(|line| {
        let line = line.to_ascii_lowercase();
        line.contains("no such filter") && line.contains("libplacebo")
            || line.contains("unknown device type") && line.contains("vulkan")
    });
    if filter_missing {
        TonemapFallbackCause::FilterMissing
    } else {
        TonemapFallbackCause::AttemptFailed
    }
}

/// Whether the finished export was tone-mapped by the CPU fallback: the source is HDR, the
/// output is SDR, and the GPU tone-mapper is not what produced it.
fn tonemap_fell_back_to_cpu(src_is_hdr: bool, mode: &ExportMode, used_libplacebo: bool) -> bool {
    src_is_hdr && !matches!(mode, ExportMode::LosslessHdr) && !used_libplacebo
}

impl ExportResult {
    /// What to tell the user about a CPU tone-map fallback, if there was one.
    pub fn tonemap_fallback_notice(&self) -> Option<&'static str> {
        if !self.tonemap_cpu_fallback {
            return None;
        }
        Some(match self.tonemap_fallback_cause {
            Some(TonemapFallbackCause::FilterMissing) => TONEMAP_FILTER_MISSING_NOTICE,
            Some(TonemapFallbackCause::AttemptFailed) | None => TONEMAP_CPU_FALLBACK_NOTICE,
        })
    }

    /// Maps a timestamp of the source clip to its position in the exported file, or `None`
    /// when that moment was trimmed or snipped out.
    pub fn map_source_ms(&self, source_ms: u64) -> Option<u64> {
        map_source_ms_to_output_ms(&self.kept_segments_ms, self.speed, source_ms)
    }
}

/// Maps `source_ms` through sorted, non-overlapping kept `(start_ms, end_ms)` ranges played at
/// `speed`. Returns `None` if `source_ms` falls outside every kept range.
pub fn map_source_ms_to_output_ms(
    kept_segments_ms: &[(u64, u64)],
    speed: f32,
    source_ms: u64,
) -> Option<u64> {
    let speed = if speed.is_finite() && speed > 0.0 { speed as f64 } else { 1.0 };
    let mut elapsed_ms = 0u64;
    for &(s, e) in kept_segments_ms {
        if source_ms >= s && source_ms <= e {
            let kept = elapsed_ms + (source_ms - s);
            return Some((kept as f64 / speed).round() as u64);
        }
        elapsed_ms += e.saturating_sub(s);
    }
    None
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
///
/// The new file is read back, compared with the recording and written out to the drive before
/// it gets its name: a file that is cut short is an error, never a result.
pub fn run_export_cancellable<F>(
    req: &ExportRequest,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<ExportResult>
where
    F: FnMut(f32),
{
    let tmp_output = temp_mp4_path(&req.output_path);
    let result = export_through(req, &tmp_output, cancel, &mut on_progress);
    if result.is_err() {
        drive::remove(&tmp_output);
    }
    result
}

/// Writes `tmp_output` and moves it into place. On an error the caller removes it.
fn export_through<F>(
    req: &ExportRequest,
    tmp_output: &Path,
    cancel: &AtomicBool,
    on_progress: &mut F,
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

    let source = match Mp4Index::read(&req.input_path) {
        Ok(source) => Some(source),
        Err(err) if req.replaces_original => {
            // Whether everything came across could not be told afterwards.
            tracing::warn!("Not replacing {}: {err:#}", req.input_path.display());
            return Err(anyhow!(
                "LumaClip could not read this clip well enough to replace it, so it was left as it is. You can still save the part you want as a new clip."
            ));
        }
        Err(err) => {
            tracing::warn!("Exporting without the index of the recording: {err:#}");
            None
        }
    };
    let segments = match &source {
        Some(source) => whole_pictures(source, &kept_segments),
        None => kept_segments
            .iter()
            .map(|&(s, e)| (s as f64 / 1000.0, e as f64 / 1000.0))
            .collect(),
    };

    // An SDR export with the Export tab's choices does not spend more per second than the
    // busiest second of the footage it keeps takes up in the source, so that is measured
    // first. If it cannot be, the export goes ahead without that ceiling.
    let measured;
    let req = if req.output.is_some()
        && req.src_video.is_none()
        && matches!(req.mode, ExportMode::GpuToneMapSdr { .. })
    {
        let src_video =
            source.as_ref().and_then(|source| measure_source_video(&source.video, &segments));
        if src_video.is_none() {
            tracing::warn!("Could not measure the source's bitrate; exporting without the source ceiling");
        }
        measured = ExportRequest { src_video, ..req.clone() };
        &measured
    } else {
        req
    };

    let total_kept_secs: f64 = segments.iter().map(|&(s, e)| (e - s).max(0.05)).sum();
    let effective_dur_secs = (total_kept_secs / speed as f64).max(0.1);
    let video_stream_copied = matches!(req.mode, ExportMode::LosslessHdr) && !needs_video_reencode;

    let (copied_to_clipboard_requested, discord_fit_limit_mb, discord_plan) = match &req.mode {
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
                *use_av1 && req.supports_av1_hw,
            );
            if !plan.fits_limit {
                // Refuse before encoding: the result could only be an over-limit file.
                return Err(anyhow!(
                    "This selection is too long to fit in {limit_mb} MB: about {} is the most that fits. Shorten the selection or pick a larger size.",
                    format_secs_for_humans(plan.max_fit_duration_secs)
                ));
            }
            (*copy_to_clipboard, Some(*limit_mb), Some(plan))
        }
        _ => (false, None, None),
    };

    // Runs FFmpeg once. Returns the command line that wrote the file, and what was done to
    // keep to a frame rate.
    let mut encode = |route: Route, discord_kbps: Option<u32>| -> Result<(Vec<String>, Evened)> {
        // From the try before this one, which another program may be looking at by now.
        drive::remove(tmp_output);
        let mut args = route.options();
        args.extend(build_export_args_for_segments(
            req,
            tmp_output,
            &segments,
            crop_rect,
            source.as_ref(),
            route.card_tonemaps,
            discord_kbps,
        ));
        let evened =
            ffmpeg::run_ffmpeg(&ffmpeg_bin, &args, effective_dur_secs, cancel, on_progress)?;
        Ok((args, evened))
    };

    let mut route = Route {
        card_decodes: !video_stream_copied,
        card_tonemaps: req.src_is_hdr && !matches!(req.mode, ExportMode::LosslessHdr),
    };
    let mut fallback_cause = None;
    let (mut written_by, mut evened) = loop {
        let err = match encode(route, discord_plan.map(|p| p.video_bitrate_kbps)) {
            Ok(done) => break done,
            Err(err) if cancel.load(Ordering::Relaxed) => return Err(err),
            Err(err) => err,
        };
        let said = format!("{err:#}");
        tracing::warn!("Export with {route:?} failed: {said}");
        let Some(next) = route.after(&said) else {
            return Err(route.known_failure(&said).map_or(err, |why| anyhow!(why)));
        };
        if route.card_tonemaps && !next.card_tonemaps {
            fallback_cause = Some(classify_tonemap_failure(&said));
        }
        route = next;
    };

    // If DiscordAutoFit exceeded the decimal MB cap, re-encode at a bitrate derived from the
    // measured overshoot (at most twice). A file that is still over the cap is never handed
    // over as a success: it could not be posted anyway.
    if let (Some(limit_mb), Some(plan)) = (discord_fit_limit_mb, discord_plan) {
        let max_bytes = (limit_mb.max(1) as u64) * 1_000_000;
        let mut current_kbps = plan.video_bitrate_kbps;
        let mut retries = 0u32;
        loop {
            let file_size_bytes = file_len(tmp_output)?;
            if file_size_bytes <= max_bytes {
                break;
            }
            if retries == 2 {
                return Err(anyhow!(
                    "Could not get this clip under {limit_mb} MB (closest attempt: {:.1} MB). Shorten the selection or pick a larger size.",
                    file_size_bytes as f64 / 1_000_000.0
                ));
            }
            retries += 1;
            let retry_kbps = discord_fit::discord_retry_video_kbps(
                current_kbps,
                file_size_bytes,
                max_bytes,
                plan.audio_bitrate_kbps,
                effective_dur_secs,
            );
            tracing::warn!(
                "DiscordAutoFit output ({file_size_bytes} bytes) exceeded {limit_mb} MB ({max_bytes} bytes); retry {retries} at {retry_kbps} kbps"
            );
            (written_by, evened) = encode(route, Some(retry_kbps))?;
            current_kbps = retry_kbps;
        }
    }

    let wanted = Wanted::from_recording(req, source.as_ref(), &segments, speed, &written_by);
    let read_back = || {
        Mp4Index::read(tmp_output).map_err(|err| {
            tracing::warn!("The new file cannot be read back: {err:#}");
            anyhow!("The new file could not be read back, so it was not kept. The clip is as it was.")
        })
    };
    let mut written = read_back()?;
    // An encoder can store a picture before others that are shown earlier but built on it.
    // FFmpeg copies what is needed for the last one, and then a few from after the end play.
    if video_stream_copied && wanted.pictures.is_some_and(|wanted| written.video.shown().len() > wanted) {
        let (start, end) = segments[0];
        if let Err(err) = mp4_index::end_picture_at(tmp_output, end - start) {
            tracing::warn!("The new file ends a little late: {err:#}");
        }
        written = read_back()?;
    }
    let file_size_bytes = file_len(tmp_output)?;
    wanted.check(&written, file_size_bytes, &segments, speed)?;
    if let Some(missing) = wanted.missing_pictures(&written, evened) {
        tracing::warn!("{missing} pictures did not make it into {}", req.output_path.display());
        if req.replaces_original {
            return Err(anyhow!(PART_UNREADABLE));
        }
    }
    drive::flush(tmp_output)?;

    // Checking and flushing take a moment, and the caller may be about to replace the
    // recording: a cancel that arrived since the last encode still counts.
    if cancel.load(Ordering::Relaxed) {
        return Err(anyhow!("Export cancelled"));
    }
    replace_file_with_rollback(tmp_output, &req.output_path)?;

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
        duration_ms: ((written.ends_at() * 1000.0).round() as u64).max(1),
        kept_segments_ms: segments
            .iter()
            .map(|&(s, e)| ((s * 1000.0).round() as u64, (e * 1000.0).round() as u64))
            .collect(),
        hidden_lead_ms: (written.video.hidden_lead_secs() * 1000.0).round() as u64,
        speed,
        video_stream_copied,
        tonemap_cpu_fallback: tonemap_fell_back_to_cpu(req.src_is_hdr, &req.mode, route.card_tonemaps),
        tonemap_fallback_cause: fallback_cause,
        video_encoder: video_encoder_of(&written_by),
    })
}

/// What the graphics card does besides encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Route {
    card_decodes: bool,
    /// Only for an HDR clip that becomes SDR.
    card_tonemaps: bool,
}

impl Route {
    /// For small pictures. The card is slower to start than the processor is to finish.
    const PROCESSOR: Self = Self { card_decodes: false, card_tonemaps: false };

    /// These go in front of FFmpeg's other arguments.
    fn options(self) -> Vec<String> {
        let threads = process::threads().to_string();
        let mut options = vec!["-filter_complex_threads", &threads];
        if self.card_tonemaps {
            // Without this the filter starts Vulkan by itself, twice, half a second each.
            options.extend(["-init_hw_device", "vulkan=card:NVIDIA", "-filter_hw_device", "card"]);
        }
        // The processor has better things to do while a game runs, so the card's own decoder
        // is used where it can be; one thread is enough to feed that.
        if self.card_decodes {
            options.extend(["-hwaccel", "cuda", "-threads", "1"]);
        } else {
            options.extend(["-threads", &threads]);
        }
        options.into_iter().map(String::from).collect()
    }

    /// What to try after a failure: less on the card, as long as that can cure it. An export
    /// that failed for want of disk space would only take three times as long to fail.
    fn after(self, said: &str) -> Option<Self> {
        if self.known_failure(said).is_some() {
            return None;
        }
        let said = said.to_ascii_lowercase();
        let tonemapper_blamed = said.contains("libplacebo") || said.contains("vulkan");
        if self.card_tonemaps && (tonemapper_blamed || !self.card_decodes) {
            Some(Self { card_tonemaps: false, ..self })
        } else if self.card_decodes {
            Some(Self { card_decodes: false, ..self })
        } else {
            None
        }
    }

    /// What to tell the user about a failure that would only repeat itself, read from
    /// FFmpeg's own words. `None`: anything else.
    fn known_failure(self, said: &str) -> Option<&'static str> {
        let has = |text: &str| said.contains(text);
        // "[h264_nvenc @ 0x...] ..." starts every line of the encoder. Running out of
        // graphics memory is not here: doing less on the card can cure that.
        let encoder_says =
            |text: &str| said.lines().any(|line| line.contains("nvenc") && line.contains(text));
        if has("No space left on device") || has("not enough space on the disk") {
            Some(drive::FULL)
        } else if has("Error during demuxing")
            || has("corrupt input packet")
            // The card's decoder can refuse what the processor's reads.
            || (has("Error submitting packet to decoder") && !self.card_decodes)
        {
            Some(PART_UNREADABLE)
        } else if has("Permission denied") {
            Some("Windows did not let LumaClip open a file it needs. Close other programs that use this clip, and check that the folder for the new file is not read-only.")
        } else if has("No such file or directory") {
            Some(drive::GONE)
        } else if ["No capable devices found", "unsupported device", "incompatible client key", "Cannot load", "driver", "Driver"]
            .iter()
            .any(|text| encoder_says(text))
        {
            Some("The graphics card's video encoder could not be started. Close other programs that record or stream, or update the NVIDIA driver, and try again.")
        } else {
            None
        }
    }
}

const PART_UNREADABLE: &str = "Part of this clip cannot be read, so the new file was not kept. The clip is as it was. You can still save the part that plays as a new clip.";

/// The kept ranges (milliseconds) in seconds, moved to the pictures they show: each starts
/// with the one that is on screen at its first moment and ends where its last one does. So
/// the new file opens with the picture the editor showed, and is as long as its pictures.
fn whole_pictures(source: &Mp4Index, kept_ms: &[(u64, u64)]) -> Vec<(f64, f64)> {
    // A picture that stood still for longer than this (nothing was captured for a while)
    // does not pull the range along with it.
    const STILL_SECS: f64 = 0.1;
    let mut pieces: Vec<(f64, f64)> = Vec::with_capacity(kept_ms.len());
    for &(start, end) in kept_ms {
        let (start, end) = (start as f64 / 1000.0, (end as f64 / 1000.0).min(source.ends_at()));
        let mut from = match source.video.on_screen(start) {
            Some(first) if (first.at - start).abs() < STILL_SECS => first.at,
            _ => start,
        };
        let to = match source.video.last_before(end) {
            Some(last) if (last.at + last.secs - end).abs() < STILL_SECS => last.at + last.secs,
            _ => end,
        };
        // Two pieces with less than a picture between them must not show it twice.
        if let Some(&(_, before)) = pieces.last() {
            from = from.max(before);
        }
        if to > from {
            pieces.push((from, to));
        }
    }
    if pieces.is_empty() {
        // The selection lies after the last picture. FFmpeg finds nothing there either, and
        // that is what gets reported.
        pieces.extend(kept_ms.first().map(|&(s, e)| (s as f64 / 1000.0, e as f64 / 1000.0)));
    }
    pieces
}

/// How far a new file may be off the length it should have.
const LENGTH_TOLERANCE_SECS: f64 = 0.5;

/// What a new file has to hold, worked out from the recording it was made from. Times are
/// seconds of the new file.
#[derive(Debug, Clone, PartialEq)]
struct Wanted {
    /// When its last picture appears.
    last_picture: f64,
    /// Until when each of its sound tracks plays, at least.
    sound: Vec<f64>,
    /// The most it can last.
    longest: f64,
    /// How many pictures it has, if the speed and the frame rate are the recording's.
    pictures: Option<usize>,
}

impl Wanted {
    fn from_recording(
        req: &ExportRequest,
        source: Option<&Mp4Index>,
        segments: &[(f64, f64)],
        speed: f32,
        args: &[String],
    ) -> Self {
        let speed = speed as f64;
        let &(start, end) = segments.last().expect("an export has at least one piece");
        let before: f64 = segments[..segments.len() - 1].iter().map(|&(s, e)| e - s).sum();
        let in_new_file = |at: f64| (before + (at - start).max(0.0)) / speed;
        let sound = sound_tracks(req, source, segments);
        let Some(source) = source else {
            return Self {
                last_picture: in_new_file(end),
                sound: vec![0.0; sound.len()],
                longest: f64::INFINITY,
                pictures: None,
            };
        };
        let last = source.video.between(start, end).last();
        let lane_end = |lane: &&TrackMixSetting| {
            source.audio.get(lane.track_index as usize).map_or(0.0, |track| track.ends_at().min(end))
        };
        let same_pace = !speed_changed(req) && !args.iter().any(|arg| arg.contains("fps="));
        Self {
            last_picture: in_new_file(last.map_or(end, |f| f.at)),
            sound: sound
                .iter()
                .map(|track| in_new_file(track.lanes.iter().map(lane_end).fold(0.0, f64::max)))
                .collect(),
            // The last picture of a copied stream stays as long as it did in the recording.
            longest: in_new_file(last.map_or(end, |f| end.max(f.at + f.secs))),
            pictures: same_pace
                .then(|| segments.iter().map(|&(s, e)| source.video.between(s, e).len()).sum()),
        }
    }

    /// Fails unless `written`, a file of `file_len` bytes, holds all of that.
    fn check(&self, written: &Mp4Index, file_len: u64, segments: &[(f64, f64)], speed: f32) -> Result<()> {
        if written.bytes_needed > file_len {
            return Err(anyhow!("The new file is not complete, so it was not kept. The clip is as it was."));
        }
        if written.audio.len() != self.sound.len() {
            return Err(anyhow!(
                "The new file has {} sound tracks where {} were asked for, so it was not kept. The clip is as it was.",
                written.audio.len(),
                self.sound.len()
            ));
        }
        let mut stops_at = None::<f64>;
        let tracks = std::iter::once((written.video.ends_at(), self.last_picture))
            .chain(written.audio.iter().map(Track::ends_at).zip(self.sound.iter().copied()));
        for (ends_at, needed) in tracks {
            if ends_at < needed - LENGTH_TOLERANCE_SECS {
                stops_at = Some(stops_at.map_or(ends_at, |earliest| earliest.min(ends_at)));
            }
        }
        if let Some(stops_at) = stops_at {
            return Err(anyhow!(
                "This clip can only be read up to {}, so the new file was not kept. The clip is as it was. To save the part before that, end the selection there.",
                clock(place_in_recording(segments, speed, stops_at))
            ));
        }
        if written.ends_at() > self.longest + LENGTH_TOLERANCE_SECS {
            return Err(anyhow!("The new file came out longer than the selection, so it was not kept. The clip is as it was."));
        }
        Ok(())
    }

    /// How many pictures of the recording are not in `written`. A decoder leaves out what it
    /// cannot make sense of, and the file is as long as it should be nevertheless.
    fn missing_pictures(&self, written: &Mp4Index, evened: Evened) -> Option<usize> {
        let missing = self.pictures?.saturating_sub(evened.decoded(written.video.shown().len()));
        // One may fall to rounding at the end.
        (missing > 1).then_some(missing)
    }
}

/// The second of the recording that plays at `at` seconds of the new file.
fn place_in_recording(segments: &[(f64, f64)], speed: f32, at: f64) -> f64 {
    let mut left = at * speed as f64;
    for &(start, end) in segments {
        if left < end - start {
            return start + left;
        }
        left -= end - start;
    }
    segments.last().map_or(0.0, |&(_, end)| end)
}

/// `65.42` as the editor shows it: "1:05.4".
fn clock(secs: f64) -> String {
    let tenths = (secs.max(0.0) * 10.0).round() as u64;
    format!("{}:{:02}.{}", tenths / 600, tenths / 10 % 60, tenths % 10)
}

fn file_len(path: &Path) -> Result<u64> {
    let len = std::fs::metadata(path)
        .with_context(|| format!("The new file is missing: {}", path.display()))?
        .len();
    if len == 0 {
        return Err(anyhow!("The new file came out empty, so it was not kept."));
    }
    Ok(len)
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

fn format_secs_for_humans(secs: u32) -> String {
    if secs >= 60 {
        format!("{} min {} s", secs / 60, secs % 60)
    } else {
        format!("{secs} s")
    }
}

/// SDR export encoder. H.264 is the most compatible, but NVENC H.264 cannot open above
/// 4096 px in either dimension (5120x1440 super-ultrawide), so those fall back to AV1 or HEVC.
fn sdr_video_encoder(
    want_av1: bool,
    supports_av1_hw: bool,
    width: u32,
    height: u32,
) -> &'static str {
    let too_big_for_h264 = width > discord_fit::H264_NVENC_MAX_DIMENSION
        || height > discord_fit::H264_NVENC_MAX_DIMENSION;
    if want_av1 && supports_av1_hw {
        "av1_nvenc"
    } else if !too_big_for_h264 {
        "h264_nvenc"
    } else if supports_av1_hw {
        "av1_nvenc"
    } else {
        "hevc_nvenc"
    }
}

/// Bitrate a codec needs for the same picture, relative to H.264. Rules of thumb, not
/// measurements: they only decide how far above or below the source's bitrate the ceiling of
/// an export in another format is set.
fn codec_bitrate_weight(codec: ClipCodec) -> f64 {
    match codec {
        ClipCodec::H264 => 1.0,
        ClipCodec::Hevc10Bit => 0.7,
        ClipCodec::Av110Bit => 0.6,
    }
}

fn codec_of_encoder(encoder: &str) -> ClipCodec {
    match encoder {
        "av1_nvenc" => ClipCodec::Av110Bit,
        "hevc_nvenc" => ClipCodec::Hevc10Bit,
        _ => ClipCodec::H264,
    }
}

/// The busiest second of the `kept` ranges (seconds) of a recording and its codec, or `None`
/// when the codec is not one LumaClip records or too little is kept to tell.
fn measure_source_video(video: &Track, kept: &[(f64, f64)]) -> Option<SourceVideo> {
    Some(SourceVideo { peak_kbps: video.busiest_second_kbps(kept)?, codec: video.codec()? })
}

/// How long NVENC's opening burst lasts, in seconds of the ceiling's bitrate: measured,
/// an encode spends 0.5 to 0.7 s worth more than its ceiling times its length.
const NVENC_OPENING_BURST_SECS: f64 = 0.6;

/// The bitrate ceiling (`-maxrate`) above which an export would spend more on a second of
/// picture than the busiest second of its source holds.
///
/// NVENC applies the ceiling to every second or so, not to the file as a whole, so it has
/// to come from the source's busiest second: a ceiling at the source's average starves the
/// busy parts of a clip that is partly calm. Converted from there:
/// - for the other codec ([`codec_bitrate_weight`]);
/// - for a smaller picture: `pixel_ratio` (output over source) to the power of 0.75, since
///   half the pixels need more than half the bits;
/// - for the frames shown per second: in proportion, `out_fps` over `src_fps`;
/// - for frames that lie further apart in the recording than they did (a lower frame rate,
///   or a speed-up): each costs more, by the fourth root of how much further. Together with
///   the line above, half the frame rate needs 0.5^0.75 of the bits, a slow-motion export at
///   half the frame rate exactly half, and a double-speed export 1.19 times as much;
/// - for a short clip, the opening burst is taken off ([`NVENC_OPENING_BURST_SECS`]);
/// - 5 % off, because the ceiling is not exact: measured, AV1 came out up to 6 % above it.
fn source_matched_maxrate_kbps(
    src: SourceVideo,
    encoder: &str,
    pixel_ratio: f64,
    src_fps: u32,
    out_fps: u32,
    speed: f32,
    out_secs: f64,
) -> u32 {
    let codec = codec_bitrate_weight(codec_of_encoder(encoder)) / codec_bitrate_weight(src.codec);
    let size = pixel_ratio.clamp(0.01, 1.0).powf(0.75);
    let (src_fps, out_fps) = (src_fps.max(1) as f64, out_fps.max(1) as f64);
    let further_apart = (speed as f64 * src_fps / out_fps).max(1.0);
    let frames = out_fps / src_fps * further_apart.powf(0.25);
    let burst = out_secs.max(1.0) / (out_secs.max(1.0) + NVENC_OPENING_BURST_SECS);
    ((src.peak_kbps as f64) * codec * size * frames * burst * 0.95).round().max(500.0) as u32
}

/// NVENC's quality target (`-cq`, lower is better) for an SDR export. Balanced at 1080p is
/// what every export used before there was a choice (21 for H.264, 23 HEVC, 24 AV1). A larger
/// picture gets a slightly higher number: the same number on more pixels is finer than the
/// eye needs, and costs size.
fn sdr_cq(encoder: &str, out_height: u32, quality: ExportQuality) -> u32 {
    let by_codec = match encoder {
        "av1_nvenc" => 24,
        "hevc_nvenc" => 23,
        _ => 21,
    };
    let by_size = match out_height {
        0..=1080 => 0,
        1081..=1440 => 1,
        _ => 2,
    };
    match quality {
        ExportQuality::Smaller => by_codec + by_size + 4,
        ExportQuality::Balanced => by_codec + by_size,
        ExportQuality::Best => by_codec + by_size - 3,
    }
}

/// Everything about the video of an SDR export that the command line needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SdrVideoPlan {
    encoder: &'static str,
    cq: u32,
    /// `Some` when the picture is scaled down.
    scale_to: Option<(u32, u32)>,
    /// `Some` when the frame rate is reduced.
    fps: Option<u32>,
    maxrate_kbps: u32,
    bufsize_kbps: u32,
}

/// The video plan of an SDR export of a picture of `eff_w` x `eff_h` (after cropping).
/// `mode_wants_av1` is the mode's own switch, used when the request has no
/// [`OutputOptions`].
fn sdr_video_plan(
    req: &ExportRequest,
    eff_w: u32,
    eff_h: u32,
    mode_wants_av1: bool,
    speed: f32,
    out_secs: f64,
) -> SdrVideoPlan {
    let Some(out) = req.output else {
        let encoder = sdr_video_encoder(mode_wants_av1, req.supports_av1_hw, eff_w, eff_h);
        let maxrate_kbps = sdr_maxrate_cap_kbps(eff_h, req.src_fps, encoder == "av1_nvenc");
        return SdrVideoPlan {
            encoder,
            cq: sdr_cq(encoder, 1080, ExportQuality::Balanced),
            scale_to: None,
            fps: None,
            maxrate_kbps,
            bufsize_kbps: maxrate_kbps,
        };
    };

    // The shape of a cropped picture is the crop's own ratio. The crop box is cut to even
    // numbers and is slightly off it (a 9:16 box in a 4K picture is 1214 x 2160), so scaling
    // by the box's shape would give 1078 x 1920 where 1080 x 1920 is meant.
    let crop_ratio = req
        .edits
        .crop
        .as_ref()
        .filter(|crop| compute_crop_rect(req.src_width, req.src_height, crop).is_some())
        .and_then(|crop| aspect_ratio(crop.aspect));
    // An upright picture must not get narrower than a wide one gets low.
    let lowest = match eff_h > eff_w {
        true => (MIN_OUTPUT_HEIGHT as f64 * eff_h as f64 / eff_w.max(1) as f64).round() as u32,
        false => MIN_OUTPUT_HEIGHT,
    };
    let (out_w, out_h) = match out.max_height.map(|h| h.max(lowest)) {
        Some(max_h) if eff_h > max_h => {
            let h = max_h & !1;
            let w = match crop_ratio {
                Some(ratio) => {
                    (((h as f64 * ratio) / 2.0).round() as u32 * 2).clamp(2, eff_w.max(2))
                }
                None => {
                    ((eff_w as f64 * h as f64 / eff_h.max(1) as f64).round() as u32).max(2) & !1
                }
            };
            (w, h)
        }
        _ => (eff_w, eff_h),
    };
    // In slow motion fewer frames a second reach the encoder than the source has. FFmpeg
    // would still tell NVENC the source's rate, and NVENC would spend half its ceiling
    // (measured), so the real rate is stated with an `fps` step. A speed-up needs none:
    // FFmpeg drops the surplus frames itself and the rate stays the source's.
    let played_fps = if speed < 0.99 {
        ((req.src_fps as f32 * speed).round() as u32).max(1)
    } else {
        req.src_fps
    };
    let out_fps = out
        .max_fps
        .filter(|&cap| cap > 0)
        .map_or(played_fps, |cap| reduced_fps(played_fps, cap));
    let encoder = match out.codec {
        ExportCodec::Hevc => "hevc_nvenc",
        ExportCodec::Av1 => sdr_video_encoder(true, req.supports_av1_hw, out_w, out_h),
        ExportCodec::Auto | ExportCodec::H264 => {
            sdr_video_encoder(false, req.supports_av1_hw, out_w, out_h)
        }
    };

    // Quality and the ceiling for the picture size go by the short side: an upright
    // 1080 x 1920 picture is a 1080p picture, not a 4K one.
    let size_tier = out_w.min(out_h);
    let table_cap = sdr_maxrate_cap_kbps(size_tier, out_fps, encoder == "av1_nvenc");
    let source_cap = req.src_video.map(|src| {
        let pixels = |w: u32, h: u32| w as f64 * h as f64;
        source_matched_maxrate_kbps(
            src,
            encoder,
            pixels(out_w, out_h) / pixels(req.src_width, req.src_height).max(1.0),
            req.src_fps,
            out_fps,
            speed,
            out_secs,
        )
    });
    let ceiling = source_cap.map_or(table_cap, |cap| cap.min(table_cap));
    let maxrate_kbps = (ceiling as f64 * ceiling_share(out.quality)).round() as u32;
    SdrVideoPlan {
        encoder,
        cq: sdr_cq(encoder, size_tier, out.quality),
        scale_to: ((out_w, out_h) != (eff_w, eff_h)).then_some((out_w, out_h)),
        fps: (out_fps != req.src_fps).then_some(out_fps),
        maxrate_kbps,
        // Measured: with a quality target the buffer size changes nothing in NVENC's output.
        bufsize_kbps: maxrate_kbps,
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
    build_export_args_for_segments(
        req,
        output_path,
        &[(seek_secs, seek_secs + duration_secs)],
        crop_rect,
        None,
        use_libplacebo,
        discord_video_kbps_override,
    )
}

/// Seconds between two key frames in a file that stays in the Library: as in a recording, so
/// that the next trim of it hides no more than a trim of a recording does.
const GOP_SECS: u32 = 3;

fn speed_changed(req: &ExportRequest) -> bool {
    (req.edits.speed.clamp(0.5, 2.0) - 1.0).abs() > 0.01
}

/// One sound track of the new file.
#[derive(Debug, Clone)]
struct SoundTrack<'a> {
    /// The lanes that are mixed into it.
    lanes: Vec<&'a TrackMixSetting>,
    /// It is one lane as it is in the recording, so its packets are taken over as they are.
    /// Encoding them again would wear the sound out a little with every trim of a trim.
    copied: bool,
}

/// The sound tracks of the new file: one for every audible lane when the lanes stay apart,
/// else one with all of them mixed.
fn sound_tracks<'a>(
    req: &'a ExportRequest,
    source: Option<&Mp4Index>,
    segments_secs: &[(f64, f64)],
) -> Vec<SoundTrack<'a>> {
    let audible: Vec<&TrackMixSetting> =
        req.tracks.iter().filter(|t| !t.muted && t.gain > 0.001).collect();
    let lanes_per_track = if req.preserve_audio_tracks { 1 } else { audible.len().max(1) };
    let unchanged = segments_secs.len() == 1
        && !speed_changed(req)
        && !req.edits.audio_fade
        && (!req.normalize_loudness || req.preserve_audio_tracks)
        // In a clip for Discord the sound makes room for the picture.
        && !matches!(req.mode, ExportMode::DiscordAutoFit { .. });
    let (start, end) = segments_secs[0];
    let can_be_copied = |lane: &TrackMixSetting| {
        let Some(track) = source.and_then(|source| source.audio.get(lane.track_index as usize))
        else {
            return false;
        };
        // An SDR copy goes to other people's players, so it gets sound all of them know.
        let plays_everywhere =
            &track.format == b"mp4a" || matches!(req.mode, ExportMode::LosslessHdr);
        // A lane that is silent for the whole selection has no packets to copy.
        let has_sound = track.ends_at().min(end) - track.starts_at().max(start) > 0.05;
        plays_everywhere && has_sound
    };
    audible
        .chunks(lanes_per_track)
        .map(|lanes| SoundTrack {
            lanes: lanes.to_vec(),
            copied: match lanes {
                &[lane] => {
                    unchanged
                        && (lane.gain - 1.0).abs() <= 0.001
                        && !lane.noise_reduction
                        && can_be_copied(lane)
                }
                _ => false,
            },
        })
        .collect()
}

/// `source` is the index of the recording, `None` when it cannot be read. Everything about
/// the sound is encoded then, and the file is taken to start at 0.
pub(crate) fn build_export_args_for_segments(
    req: &ExportRequest,
    output_path: &Path,
    segments_secs: &[(f64, f64)],
    crop_rect: Option<(u32, u32, u32, u32)>,
    source: Option<&Mp4Index>,
    use_libplacebo: bool,
    discord_video_kbps_override: Option<u32>,
) -> Vec<String> {
    let speed = req.edits.speed.clamp(0.5, 2.0);
    let multi_segment = segments_secs.len() > 1;
    let total_kept_secs: f64 = segments_secs
        .iter()
        .map(|&(s, e)| (e - s).max(0.05))
        .sum();
    let effective_dur_secs = (total_kept_secs / speed as f64).max(0.1);
    let (eff_w, eff_h) = crop_rect
        .map(|(w, h, _, _)| (w, h))
        .unwrap_or((req.src_width, req.src_height));
    let speed_changed = speed_changed(req);
    let needs_video_reencode = multi_segment || speed_changed || crop_rect.is_some();
    let stream_copy_hdr = matches!(req.mode, ExportMode::LosslessHdr) && !needs_video_reencode;
    let sound = sound_tracks(req, source, segments_secs);

    let mut args: Vec<String> = vec![
        "-y".into(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-progress".into(),
        "pipe:1".into(),
    ];
    if req.replaces_original {
        // FFmpeg passes over what it cannot read or decode, and reports success. That is fine
        // for a copy, but not for a file that takes the place of the recording.
        args.push("-xerror".into());
    }

    // The times are printed exactly: a picture that is missed by a fraction of a millisecond
    // is missed. FFmpeg counts them from the start of the file, which is not always 0.
    let base_seek = segments_secs[0].0;
    let end_secs = segments_secs.last().map_or(base_seek, |&(_, end)| end);
    let seek = format!("{:.6}", (base_seek - source.map_or(0.0, Mp4Index::starts_at)).max(0.0));
    // A little less, so that the picture that appears where the range ends stays out.
    let length = format!("{:.6}", (end_secs - base_seek - 0.0002).max(0.1));
    let input = req.input_path.to_string_lossy().into_owned();
    args.extend(["-ss".into(), seek]);
    if stream_copy_hdr {
        // The new file holds everything from the key frame before the start. Its edit list
        // tells players where to begin, so they show the exact picture.
        args.extend(["-i".into(), input, "-t".into(), length]);
    } else if !multi_segment {
        // Filtered path: `-t` MUST be an input option (before `-i`). As an output option it
        // is applied after `setpts`/`atempo`, i.e. in sped-up/slowed-down output time, which
        // exported the wrong amount of footage (2x ran past the out-point, 0.5x stopped at
        // half the selection).
        args.extend(["-t".into(), length, "-i".into(), input]);
    } else {
        // The pieces are cut out by filters; reading only has to go a little past the last.
        let span = (end_secs - base_seek).max(0.1) + 0.25;
        args.extend(["-t".into(), format!("{span:.3}"), "-i".into(), input]);
    }

    let mut filter_parts: Vec<String> = Vec::new();

    // Loudness normalisation is a mixdown feature: applied to each lane separately it would
    // wreck the balance between them. So it belongs to exports only. A save that keeps the
    // lanes (Save Trimmed, Overwrite Original) never normalises, whatever the number of
    // audible lanes: it used to when exactly one lane was left, so the same click changed the
    // volume of some clips and not of others.
    let apply_loudnorm = req.normalize_loudness && !req.preserve_audio_tracks;

    let append_audio_post = |src_label: &str, out_label: &str, parts: &mut Vec<String>| -> String {
        let mut ops: Vec<String> = Vec::new();
        if apply_loudnorm {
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
            parts.push(format!("{src_label}{}[{out_label}]", ops.join(",")));
            format!("[{out_label}]")
        }
    };

    // Audio streams entering the cut/concat stage: one mixed stream, or one per lane.
    let mut pre_cut_labels: Vec<String> = Vec::new();
    for (i, track) in sound.iter().enumerate().filter(|(_, track)| !track.copied) {
        let mut lane_labels = String::new();
        for (j, lane) in track.lanes.iter().enumerate() {
            let lbl = format!("[a{}]", i + j);
            let mut chain = format!("[0:a:{}]", lane.track_index);
            // A lane that starts late or stops early is made as long as the others. Mixing
            // and joining go by what comes first, not by the time, so it would move; and with
            // no sound at all in the selection it would stop the whole export.
            let plays_throughout = source.is_none_or(|source| {
                source.audio.get(lane.track_index as usize).is_some_and(|track| {
                    track.starts_at() < base_seek + 0.001 && track.ends_at() > end_secs - 0.05
                })
            });
            if !plays_throughout {
                chain.push_str("aresample=async=1:first_pts=0,");
            }
            chain.push_str(&format!("volume={:.3}", lane.gain));
            if lane.noise_reduction {
                chain.push_str(",highpass=f=80,afftdn=nf=-25");
            }
            if !plays_throughout {
                chain.push_str(&format!(",apad=whole_dur={:.3}", end_secs - base_seek));
            }
            chain.push_str(&lbl);
            filter_parts.push(chain);
            lane_labels.push_str(&lbl);
        }
        if track.lanes.len() > 1 {
            filter_parts.push(format!(
                "{lane_labels}amix=inputs={}:duration=longest:normalize=0[amixraw]",
                track.lanes.len()
            ));
            lane_labels = "[amixraw]".into();
        }
        pre_cut_labels.push(lane_labels);
    }
    let n_audio = pre_cut_labels.len();
    // Label helpers keep the historical single-stream names (`[asp0]`, `[acat]`, `[aout]`) and
    // add a lane index only when several lanes are carried through.
    let seg_tag = |t: usize| if n_audio > 1 { format!("{t}_") } else { String::new() };
    let lane_tag = |t: usize| if n_audio > 1 { t.to_string() } else { String::new() };

    let (video_base_label, encoded_labels): (String, Vec<String>) = if multi_segment {
        let k = segments_secs.len();
        let v_splits: Vec<String> = (0..k).map(|i| format!("[vsp{i}]")).collect();
        filter_parts.push(format!("[0:v:0]split={k}{}", v_splits.join("")));

        for (t, src_lbl) in pre_cut_labels.iter().enumerate() {
            let lbls: Vec<String> = (0..k).map(|i| format!("[asp{}{i}]", seg_tag(t))).collect();
            filter_parts.push(format!("{src_lbl}asplit={k}{}", lbls.join("")));
        }

        let mut concat_inputs = Vec::with_capacity(k * (1 + n_audio));
        for (i, &(s, e)) in segments_secs.iter().enumerate() {
            let rel_s = (s - base_seek).max(0.0);
            let rel_e = (e - base_seek).max(rel_s + 0.05);
            let seg_dur = (rel_e - rel_s).max(0.05);

            let mut v_chain = format!(
                "[vsp{i}]trim=start={rel_s:.6}:end={rel_e:.6},setpts=PTS-STARTPTS"
            );
            let mut a_suffix = String::new();
            if req.edits.cut_fade {
                // Fades are applied before the speed change, so scale them in source time to
                // keep the dip at 0.25 s of *output* time at any speed.
                let fade_half = (0.125_f64 * speed as f64).min(seg_dur * 0.35);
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
            for t in 0..n_audio {
                let tag = seg_tag(t);
                filter_parts.push(format!(
                    "[asp{tag}{i}]atrim=start={rel_s:.6}:end={rel_e:.6},asetpts=PTS-STARTPTS{a_suffix}[as{tag}{i}]"
                ));
                concat_inputs.push(format!("[as{tag}{i}]"));
            }
        }

        let cat_labels: Vec<String> = (0..n_audio)
            .map(|t| format!("[acat{}]", lane_tag(t)))
            .collect();
        filter_parts.push(format!(
            "{}concat=n={k}:v=1:a={n_audio}[vcat]{}",
            concat_inputs.join(""),
            cat_labels.join("")
        ));
        let final_labels: Vec<String> = cat_labels
            .iter()
            .enumerate()
            .map(|(t, lbl)| {
                append_audio_post(lbl, &format!("aout{}", lane_tag(t)), &mut filter_parts)
            })
            .collect();
        ("[vcat]".into(), final_labels)
    } else {
        let final_labels: Vec<String> = pre_cut_labels
            .iter()
            .enumerate()
            .map(|(t, lbl)| {
                append_audio_post(lbl, &format!("aout{}", lane_tag(t)), &mut filter_parts)
            })
            .collect();
        ("[0:v:0]".into(), final_labels)
    };
    let mut encoded_labels = encoded_labels.into_iter();
    let audio_map_labels: Vec<String> = sound
        .iter()
        .filter_map(|track| match track.copied {
            true => Some(format!("0:a:{}", track.lanes[0].track_index)),
            false => encoded_labels.next(),
        })
        .collect();

    let mut audio_bitrate_kbps = 192u32;

    if stream_copy_hdr {
        if !filter_parts.is_empty() {
            args.extend(["-filter_complex".into(), filter_parts.join(";")]);
        }
        args.extend(["-map".into(), "0:v:0".into()]);
        for amap in &audio_map_labels {
            args.extend(["-map".into(), amap.clone()]);
        }
        args.extend(["-c:v".into(), "copy".into()]);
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
                if req.src_is_hdr {
                    // The options further down are only heard for what the pictures do not say.
                    steps.push(
                        "setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc:range=tv"
                            .into(),
                    );
                }
                // As many bits as the recording has: an SDR recording can have ten as well.
                steps.push("format=p010le|nv12".into());
                filter_parts.push(format!("{video_base_label}{}[vout]", steps.join(",")));
                args.extend(["-filter_complex".into(), filter_parts.join(";")]);
                args.extend(["-map".into(), "[vout]".into()]);
                for amap in &audio_map_labels {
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
                // The new clip can be trimmed again, so it gets key frames like a recording.
                args.extend(["-g".into(), (req.src_fps.max(1) * GOP_SECS).to_string()]);
                if !use_av1 {
                    // The recording's own mark for HEVC. FFmpeg's (`hev1`) is one that Apple's
                    // players do not open.
                    args.extend(["-tag:v".into(), "hvc1".into()]);
                    if req.src_is_hdr {
                        args.extend(["-profile:v".into(), "main10".into()]);
                    }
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
                    steps.push(tonemap.filter(use_libplacebo, req.src_max_cll));
                }
                append_crop_and_speed(&mut steps);
                let plan = sdr_video_plan(req, eff_w, eff_h, *use_av1, speed, effective_dur_secs);
                if let Some((w, h)) = plan.scale_to {
                    // Square pixels are stated: the scaled shape can differ from the
                    // source's by a pixel, and a player would otherwise stretch it back.
                    steps.push(format!("scale={w}:{h}:flags=lanczos"));
                    steps.push("setsar=1".into());
                }
                if let Some(fps) = plan.fps {
                    steps.push(format!("fps={fps}"));
                }
                steps.push("format=nv12".into());
                filter_parts.push(format!("{video_base_label}{}[vout]", steps.join(",")));

                args.extend(["-filter_complex".into(), filter_parts.join(";")]);
                args.extend(["-map".into(), "[vout]".into()]);
                for amap in &audio_map_labels {
                    args.extend(["-map".into(), amap.clone()]);
                }
                args.extend(["-c:v".into(), plan.encoder.into(), "-preset".into(), "p5".into()]);
                args.extend(["-cq".into(), plan.cq.to_string()]);
                match plan.encoder {
                    "av1_nvenc" => {}
                    "hevc_nvenc" => args.extend(["-tag:v".into(), "hvc1".into()]),
                    _ => args.extend(["-profile:v".into(), "high".into()]),
                }
                args.extend(["-rc".into(), "vbr".into()]);
                args.extend([
                    "-b:v".into(),
                    "0".into(),
                    "-maxrate".into(),
                    format!("{}k", plan.maxrate_kbps),
                    "-bufsize".into(),
                    format!("{}k", plan.bufsize_kbps),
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
                // Never ask for AV1 on a GPU that cannot encode it (RTX 20/30).
                let use_av1 = *use_av1 && req.supports_av1_hw;
                let plan = compute_discord_fit_plan(
                    *limit_mb,
                    effective_dur_secs,
                    eff_w,
                    eff_h,
                    req.src_fps,
                    use_av1,
                );
                audio_bitrate_kbps = plan.audio_bitrate_kbps;
                let video_kbps = discord_video_kbps_override.unwrap_or(plan.video_bitrate_kbps);

                let mut steps: Vec<String> = Vec::new();
                if req.src_is_hdr {
                    steps.push(tonemap.filter(use_libplacebo, req.src_max_cll));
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
                for amap in &audio_map_labels {
                    args.extend(["-map".into(), amap.clone()]);
                }

                let v_kbps = format!("{video_kbps}k");

                if use_av1 {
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

    let evened_out = filter_parts.last().is_some_and(|picture| picture.contains("fps="));
    if !stream_copy_hdr && !evened_out {
        // In slow motion fewer pictures a second come than FFmpeg says. That would leave a
        // copy for Discord half as large as it may be; the ceilings of the other copies are
        // meant for the recording's own rate.
        let slowed = (speed as f64).min(1.0);
        let expected = if matches!(req.mode, ExportMode::DiscordAutoFit { .. }) { slowed } else { 1.0 };
        let told_wrong = source.map(|source| &source.video).filter(|video| {
            !frame_rate::is_right(video, segments_secs, req.src_fps, expected)
        });
        if let Some(video) = told_wrong {
            let fps = frame_rate::to_state(video, segments_secs, req.src_fps) * slowed;
            args.extend(["-fps_mode".into(), "cfr".into(), "-r".into(), format!("{fps:.3}")]);
        } else if speed <= 1.01 {
            // Every picture keeps the time it has in the recording. Left to itself, FFmpeg
            // puts them on an even grid, and a picture that does not fit there is lost.
            args.extend([
                "-fps_mode".into(),
                "passthrough".into(),
                "-enc_time_base".into(),
                "1:90000".into(),
            ]);
        }
    }

    if sound.iter().any(|track| !track.copied) {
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
    } else if sound.is_empty() {
        args.push("-an".into());
    }
    for (i, _) in sound.iter().enumerate().filter(|(_, track)| track.copied) {
        args.extend([
            format!("-c:a:{i}"),
            "copy".into(),
            format!("-bsf:a:{i}"),
            copied_sound_filter(end_secs - base_seek),
        ]);
    }

    // The new file starts at 0 for a player, whatever it holds from before that.
    args.extend([
        "-avoid_negative_ts".into(),
        "disabled".into(),
        "-use_editlist".into(),
        "1".into(),
        "-movflags".into(),
        "+faststart".into(),
        output_path.to_string_lossy().into_owned(),
    ]);

    args
}

/// Cuts copied sound to the `secs` that are wanted. A packet lasts 21 ms, so a copy starts
/// with the one that is playing at the start and the decoder needs the one before it: these
/// two stay in the file, hidden, and none of what was said up to three seconds earlier. The
/// last packet is told to end with the picture: some players show a stale one for as long as
/// the sound goes on.
fn copied_sound_filter(secs: f64) -> String {
    format!("noise=drop='lt(pts*tb,-0.045)',setts=duration='min(DURATION,{secs:.6}/TB-PTS)'")
}

/// Replaces `dest` with `replacement` without ever leaving `dest` missing.
///
/// A plain rename-over is tried first (atomic on NTFS), for up to a second. If that is
/// refused, the original is parked next to itself, the replacement is moved in, and the parked
/// original is restored should that second step fail. On any error `dest` still holds its
/// original content and `replacement` is left in place for the caller to clean up.
pub fn replace_file_with_rollback(replacement: &Path, dest: &Path) -> Result<()> {
    if !replacement.is_file() {
        return Err(anyhow!(
            "Replacement file is missing: {}",
            replacement.display()
        ));
    }
    drive::flush(replacement)?;
    let direct_err = match drive::rename(replacement, dest) {
        Ok(()) => return Ok(()),
        Err(e) if !dest.exists() => return Err(drive::not_finished(e)),
        Err(e) => e,
    };

    let mut parked = dest.as_os_str().to_owned();
    parked.push(".lumaclip-old");
    let parked = PathBuf::from(parked);
    drive::remove(&parked);
    drive::rename(dest, &parked).map_err(|e| {
        tracing::warn!("'{}' was not replaced: {direct_err}", dest.display());
        match drive::is_in_use(&e) {
            true => anyhow::Error::new(e).context("Another program has this clip open, so it was not replaced. Close that program and try again. The clip is as it was."),
            false => drive::not_finished(e),
        }
    })?;
    // Tried once: it had its second above, and until this is done there is no clip here.
    if let Err(e) = std::fs::rename(replacement, dest) {
        // Put the original back so the clip is never lost.
        return Err(match drive::rename(&parked, dest) {
            Ok(()) => drive::not_finished(e),
            Err(restore_err) => anyhow!(
                "The new file could not be moved into place ({e}), and the clip could not be put back ({restore_err}). Nothing is lost: the clip is now called {}",
                parked.display()
            ),
        });
    }
    drive::remove(&parked);
    Ok(())
}

pub fn delete_original_after_trim(original: &Path) -> Result<()> {
    match drive::patiently(|| std::fs::remove_file(original)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(anyhow::Error::new(e)
            .context("The new clip is saved, but the old one could not be deleted. Another program may have it open.")),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_req(mode: ExportMode) -> ExportRequest {
        ExportRequest {
            replaces_original: false,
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
            preserve_audio_tracks: false,
            output: None,
            src_video: None,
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
    fn a_cpu_tonemap_fallback_is_reported_only_when_it_changed_the_picture() {
        let sdr = ExportMode::GpuToneMapSdr {
            tonemap: ToneMapParams::default(),
            use_av1: false,
        };
        // HDR -> SDR that ended up on the CPU path: the user is told.
        assert!(tonemap_fell_back_to_cpu(true, &sdr, false));
        // The GPU path worked.
        assert!(!tonemap_fell_back_to_cpu(true, &sdr, true));
        // Nothing was tone-mapped: an SDR source, or HDR kept as HDR.
        assert!(!tonemap_fell_back_to_cpu(false, &sdr, false));
        assert!(!tonemap_fell_back_to_cpu(true, &ExportMode::LosslessHdr, false));
        // An older saved result without the field reads as "no fallback".
        let old: ExportResult = serde_json::from_str(
            r#"{"output_path":"a.mp4","file_size_bytes":1,"copied_to_clipboard":false}"#,
        )
        .unwrap();
        assert!(!old.tonemap_cpu_fallback);
        assert_eq!(old.tonemap_fallback_notice(), None);
    }

    #[test]
    fn the_video_encoder_is_read_from_the_command_line_that_wrote_the_file() {
        let sdr = sample_req(ExportMode::GpuToneMapSdr {
            tonemap: ToneMapParams::default(),
            use_av1: false,
        });
        let args = build_export_args(&sdr, &sdr.output_path, 1.0, 10.0, true, None);
        assert_eq!(video_encoder_of(&args).as_deref(), Some("h264_nvenc"));
        // The CPU tone-map fallback of the same export uses the same encoder.
        let args = build_export_args(&sdr, &sdr.output_path, 1.0, 10.0, false, None);
        assert_eq!(video_encoder_of(&args).as_deref(), Some("h264_nvenc"));

        let sdr_av1 = sample_req(ExportMode::GpuToneMapSdr {
            tonemap: ToneMapParams::default(),
            use_av1: true,
        });
        let args = build_export_args(&sdr_av1, &sdr_av1.output_path, 1.0, 10.0, true, None);
        assert_eq!(video_encoder_of(&args).as_deref(), Some("av1_nvenc"));

        // A plain trim of an HDR clip copies the stream.
        let trim = sample_req(ExportMode::LosslessHdr);
        let args = build_export_args(&trim, &trim.output_path, 1.0, 10.0, false, None);
        assert_eq!(video_encoder_of(&args).as_deref(), Some("copy"));

        assert_eq!(video_encoder_of(&["-i".to_string(), "a.mp4".to_string()]), None);
        // Results saved before the field existed read as "not known".
        let old: ExportResult = serde_json::from_str(
            r#"{"output_path":"a.mp4","file_size_bytes":1,"copied_to_clipboard":false}"#,
        )
        .unwrap();
        assert_eq!(old.video_encoder, None);
    }

    #[test]
    fn the_fallback_notice_says_the_filter_is_missing_only_when_ffmpeg_says_so() {
        use TonemapFallbackCause::{AttemptFailed, FilterMissing};
        assert_eq!(
            classify_tonemap_failure(
                "FFmpeg exited with exit code: 1: [AVFilterGraph @ 000001f4] No such filter: 'libplacebo'\nError initializing complex filters."
            ),
            FilterMissing
        );
        for text in [
            // The filter exists and failed, a driver problem, the encoder, no output at all.
            "[Parsed_libplacebo_2 @ 000001] Failed creating VkInstance",
            "Error initializing filter 'libplacebo' with args 'tonemapping=bt.2390'",
            "[h264_nvenc @ 0000] OpenEncodeSessionEx failed: out of memory (10): (no details)",
            "FFmpeg exited with exit code: 0xc0000005: ",
            // Another filter is missing; a path that contains the word decides nothing.
            "No such filter: 'zscale'",
            "D:\\Clips\\libplacebo test\\a.mp4: Permission denied\nNo such filter: 'zscale'",
        ] {
            assert_eq!(classify_tonemap_failure(text), AttemptFailed, "{text}");
        }

        let mut res: ExportResult = serde_json::from_str(
            r#"{"output_path":"a.mp4","file_size_bytes":1,"copied_to_clipboard":false,"tonemap_cpu_fallback":true}"#,
        )
        .unwrap();
        // A result saved before the cause was recorded gets the text that fits every cause.
        assert_eq!(res.tonemap_fallback_notice(), Some(TONEMAP_CPU_FALLBACK_NOTICE));
        res.tonemap_fallback_cause = Some(AttemptFailed);
        assert_eq!(res.tonemap_fallback_notice(), Some(TONEMAP_CPU_FALLBACK_NOTICE));
        res.tonemap_fallback_cause = Some(FilterMissing);
        assert_eq!(res.tonemap_fallback_notice(), Some(TONEMAP_FILTER_MISSING_NOTICE));
        assert_eq!(serde_json::to_value(FilterMissing).unwrap(), "filter_missing");
        assert_eq!(serde_json::to_value(AttemptFailed).unwrap(), "attempt_failed");
        // Neither text claims to know that the tone-mapper is broken on this PC.
        for notice in [TONEMAP_CPU_FALLBACK_NOTICE, TONEMAP_FILTER_MISSING_NOTICE] {
            assert!(!notice.contains("did not work on this PC"), "{notice}");
            assert!(notice.contains("tone-mapped on the CPU"), "{notice}");
        }
        res.tonemap_cpu_fallback = false;
        assert_eq!(res.tonemap_fallback_notice(), None);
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
            None,
            false,
            None,
        );
        let joined = args.join(" ");
        assert!(joined.contains("-ss 1.000000 -t 10.250 -i"));
        assert!(joined.contains("trim=start=0.000000:end=3.000000"));
        assert!(joined.contains("trim=start=5.000000:end=10.000000"));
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
            None,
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
            None,
            false,
            None,
        );
        let joined = args.join(" ");
        // Segment 0 (3.0s): out fade only (0.125s starting at 2.875s)
        assert!(joined.contains(
            "[vsp0]trim=start=0.000000:end=3.000000,setpts=PTS-STARTPTS,fade=t=out:st=2.875:d=0.125[vs0]"
        ));
        assert!(joined.contains(
            "[asp0]atrim=start=0.000000:end=3.000000,asetpts=PTS-STARTPTS,afade=t=out:st=2.875:d=0.125[as0]"
        ));
        // Segment 1 (0.20s): clamped 0.070s in + out fade (out at 0.130s)
        assert!(joined.contains(
            "[vsp1]trim=start=4.000000:end=4.200000,setpts=PTS-STARTPTS,fade=t=in:st=0:d=0.070,fade=t=out:st=0.130:d=0.070[vs1]"
        ));
        assert!(joined.contains(
            "[asp1]atrim=start=4.000000:end=4.200000,asetpts=PTS-STARTPTS,afade=t=in:st=0:d=0.070,afade=t=out:st=0.130:d=0.070[as1]"
        ));
        // Segment 2 (3.0s): in fade only
        assert!(joined.contains(
            "[vsp2]trim=start=6.000000:end=9.000000,setpts=PTS-STARTPTS,fade=t=in:st=0:d=0.125[vs2]"
        ));
        assert!(joined.contains(
            "[asp2]atrim=start=6.000000:end=9.000000,asetpts=PTS-STARTPTS,afade=t=in:st=0:d=0.125[as2]"
        ));
    }

    fn two_lane_req(mode: ExportMode) -> ExportRequest {
        let mut req = sample_req(mode);
        req.tracks = vec![
            TrackMixSetting { track_index: 0, muted: false, gain: 1.0, noise_reduction: false },
            TrackMixSetting { track_index: 1, muted: true, gain: 1.0, noise_reduction: false },
            TrackMixSetting { track_index: 2, muted: false, gain: 0.5, noise_reduction: true },
        ];
        req
    }

    fn arg_index(args: &[String], needle: &str) -> usize {
        args.iter()
            .position(|a| a == needle)
            .unwrap_or_else(|| panic!("missing {needle} in {args:?}"))
    }

    /// Regression: `-t` after `-i` is an output option applied AFTER setpts/atempo, so a 2x
    /// export ran past the out-point and a 0.5x export stopped at half the selection.
    #[test]
    fn single_segment_speed_change_limits_duration_on_the_input_side() {
        for speed in [0.5_f32, 2.0] {
            let mut req = sample_req(ExportMode::GpuToneMapSdr {
                tonemap: ToneMapParams::default(),
                use_av1: false,
            });
            req.edits.speed = speed;
            let args = build_export_args(&req, &req.output_path, 1.0, 10.0, false, None);
            let i = arg_index(&args, "-i");
            assert_eq!(&args[i - 4..=i + 1], ["-ss", "1.000000", "-t", "9.999800", "-i", "in.mp4"]);
            assert_eq!(
                args.iter().filter(|a| *a == "-t").count(),
                1,
                "exactly one -t, and it must be an input option: {args:?}"
            );
            let joined = args.join(" ");
            assert!(joined.contains(&format!("setpts=PTS/{speed:.4}")));
            assert!(joined.contains(&format!("atempo={speed:.3}")));
        }
    }

    #[test]
    fn every_reencoded_single_segment_mode_uses_input_side_duration() {
        let modes = [
            ExportMode::GpuToneMapSdr { tonemap: ToneMapParams::default(), use_av1: true },
            ExportMode::DiscordAutoFit {
                limit_mb: 10,
                use_av1: false,
                tonemap: ToneMapParams::default(),
                copy_to_clipboard: false,
            },
        ];
        for mode in modes {
            let req = sample_req(mode);
            let args = build_export_args(&req, &req.output_path, 2.5, 4.0, false, None);
            let i = arg_index(&args, "-i");
            assert!(arg_index(&args, "-t") < i, "{args:?}");
            assert!(arg_index(&args, "-ss") < i, "{args:?}");
        }
        // Cropped LosslessHdr re-encodes too.
        let mut req = sample_req(ExportMode::LosslessHdr);
        req.edits.crop = Some(CropSettings { aspect: AspectPreset::Ratio1x1, pan_x: 0.5, pan_y: 0.5 });
        let args = build_export_args(&req, &req.output_path, 2.5, 4.0, false, None);
        assert!(arg_index(&args, "-t") < arg_index(&args, "-i"), "{args:?}");
    }

    /// The command line for one piece of a recording whose lanes play all the time.
    fn args_with_source(req: &ExportRequest, start: f64, end: f64) -> Vec<String> {
        let lanes = vec![(0, 20_000); req.tracks.len()];
        let source = mp4_index::tests::recording(60, 20, &lanes);
        let segments = [(start, end)];
        build_export_args_for_segments(req, &req.output_path, &segments, None, Some(&source), true, None)
    }

    #[test]
    fn a_plain_trim_copies_picture_and_sound() {
        let mut req = sample_req(ExportMode::LosslessHdr);
        let expected = [
            "-y", "-hide_banner", "-loglevel", "error", "-progress", "pipe:1",
            "-ss", "3.016667", "-i", "in.mp4", "-t", "7.983133",
            "-map", "0:v:0", "-map", "0:a:0",
            "-c:v", "copy",
            "-c:a:0", "copy", "-bsf:a:0",
            "noise=drop='lt(pts*tb,-0.045)',setts=duration='min(DURATION,7.983333/TB-PTS)'",
            "-avoid_negative_ts", "disabled", "-use_editlist", "1",
            "-movflags", "+faststart", "out.mp4",
        ];
        assert_eq!(args_with_source(&req, 181.0 / 60.0, 11.0), expected);
        // For a file that takes the place of the recording, a part that cannot be read is an
        // error. In a mere copy it is passed over.
        req.replaces_original = true;
        let args = args_with_source(&req, 181.0 / 60.0, 11.0);
        assert!(arg_index(&args, "-xerror") < arg_index(&args, "-i"), "{args:?}");
    }

    #[test]
    fn only_a_sound_lane_that_was_changed_is_encoded_again() {
        let mut req = two_lane_req(ExportMode::LosslessHdr);
        req.preserve_audio_tracks = true;
        let joined = args_with_source(&req, 3.0, 11.0).join(" ");
        // Lane 0 is as it was, lane 1 muted, lane 2 quieter and without noise.
        assert!(joined.contains("-filter_complex [0:a:2]volume=0.500,highpass=f=80,afftdn=nf=-25[a1] "), "{joined}");
        assert!(joined.contains(" -map 0:v:0 -map 0:a:0 -map [a1] -c:v copy -c:a aac "), "{joined}");
        assert!(joined.contains(" -c:a:0 copy -bsf:a:0 noise=") && !joined.contains("-c:a:1"), "{joined}");

        // Everything that changes the sound: none of it may be lost by copying.
        let copies = |change: &dyn Fn(&mut ExportRequest)| {
            let mut req = sample_req(ExportMode::LosslessHdr);
            change(&mut req);
            args_with_source(&req, 3.0, 11.0).iter().any(|arg| arg.starts_with("-bsf:a"))
        };
        assert!(copies(&|_| {}));
        assert!(copies(&|req| req.mode = ExportMode::GpuToneMapSdr {
            tonemap: ToneMapParams::default(),
            use_av1: false,
        }));
        assert!(!copies(&|req| req.tracks[0].gain = 0.9));
        assert!(!copies(&|req| req.tracks[0].noise_reduction = true));
        assert!(!copies(&|req| req.edits.speed = 1.5));
        assert!(!copies(&|req| req.edits.audio_fade = true));
        assert!(!copies(&|req| req.normalize_loudness = true));
        assert!(!copies(&|req| req.tracks.push(TrackMixSetting { track_index: 1, ..req.tracks[0].clone() })));
        assert!(!copies(&|req| req.mode = ExportMode::DiscordAutoFit {
            limit_mb: 10,
            use_av1: false,
            tonemap: ToneMapParams::default(),
            copy_to_clipboard: false,
        }));
    }

    #[test]
    fn a_lane_that_is_silent_in_the_selection_is_filled_up_and_not_copied() {
        let mut req = two_lane_req(ExportMode::LosslessHdr);
        req.tracks.iter_mut().for_each(|lane| *lane = TrackMixSetting { muted: false, gain: 1.0, noise_reduction: false, ..*lane });
        // One lane throughout, one from 6 s on, one that ended at 2 s.
        let source = mp4_index::tests::recording(60, 20, &[(0, 20_000), (6_000, 20_000), (0, 2_000)]);
        let mut args = |keep_lanes: bool| {
            req.preserve_audio_tracks = keep_lanes;
            build_export_args_for_segments(&req, &req.output_path, &[(3.0, 11.0)], None, Some(&source), true, None).join(" ")
        };
        let apart = args(true);
        assert!(apart.contains("-map 0:v:0 -map 0:a:0 -map 0:a:1 -map [a2] "), "{apart}");
        assert!(apart.contains("-filter_complex [0:a:2]aresample=async=1:first_pts=0,volume=1.000,apad=whole_dur=8.000[a2] "), "{apart}");
        let mixed = args(false);
        assert!(mixed.contains(
            "[0:a:0]volume=1.000[a0];[0:a:1]aresample=async=1:first_pts=0,volume=1.000,apad=whole_dur=8.000[a1];[0:a:2]aresample"
        ), "{mixed}");
    }

    #[test]
    fn an_export_is_repeated_only_when_that_can_help() {
        let both = Route { card_decodes: true, card_tonemaps: true };
        let tonemapping = Route { card_decodes: false, card_tonemaps: true };
        let decoding = Route { card_decodes: true, card_tonemaps: false };
        let neither = Route { card_decodes: false, card_tonemaps: false };
        // What FFmpeg blames goes first, else the decoding.
        assert_eq!(both.after("[Parsed_libplacebo_2 @ 01] Failed creating VkInstance"), Some(decoding));
        assert_eq!(both.after("[AVHWDeviceContext @ 01] Vulkan: no device"), Some(decoding));
        assert_eq!(both.after("cuvidCreateDecoder(...) failed -> CUDA_ERROR_OUT_OF_MEMORY"), Some(tonemapping));
        assert_eq!(both.after("[av1_nvenc @ 01] OpenEncodeSessionEx failed: out of memory (10)"), Some(tonemapping));
        assert_eq!(tonemapping.after("Conversion failed!"), Some(neither));
        assert_eq!(decoding.after("Conversion failed!"), Some(neither));
        assert_eq!(neither.after("Conversion failed!"), None);
        // The rest would only fail again.
        for hopeless in [
            "[out#0/mp4 @ 01] Error writing trailer: No space left on device",
            "Error opening output D:\\Clips\\a.mp4: Permission denied",
            "Error opening input file D:\\Clips\\a.mp4.\nError opening input files: No such file or directory",
            "[in#0/mov @ 01] Error during demuxing: I/O error",
            "[h264_nvenc @ 01] Driver does not support the required nvenc API version. Required: 13.0 Found: 12.1",
            "[h264_nvenc @ 01] OpenEncodeSessionEx failed: incompatible client key (21): (no details)",
            "[hevc_nvenc @ 01] No capable devices found",
        ] {
            assert_eq!(both.after(hopeless), None, "{hopeless}");
            assert!(both.known_failure(hopeless).is_some(), "{hopeless}");
        }
        // Damage: the processor's decoder has a try, but then it is the clip.
        let damaged = "[dec:hevc @ 01] Error submitting packet to decoder: Invalid data found when processing input";
        assert_eq!(both.after(damaged), Some(tonemapping));
        assert_eq!(tonemapping.after(damaged), None);
        assert_eq!(tonemapping.known_failure(damaged), Some(PART_UNREADABLE));
    }

    #[test]
    fn a_new_file_that_lacks_something_is_not_accepted() {
        let recording = mp4_index::tests::recording;
        let source = recording(60, 20, &[(0, 20_000), (0, 9_000)]);
        let segments = [(4.0, 7.0), (10.0, 13.0)];
        let mut req = sample_req(ExportMode::LosslessHdr);
        req.preserve_audio_tracks = true;
        req.tracks = (0..2)
            .map(|track_index| TrackMixSetting { track_index, muted: false, gain: 1.0, noise_reduction: false })
            .collect();
        let wanted = Wanted::from_recording(&req, Some(&source), &segments, 1.0, &[]);
        let as_they_came = Evened::default();
        let check = |fps, secs, lanes: &[(u32, u32)]| {
            let written = recording(fps, secs, lanes);
            let result = wanted.check(&written, 1 << 30, &segments, 1.0);
            (result.map_err(|err| err.to_string()), wanted.missing_pictures(&written, as_they_came))
        };
        // The second lane has nothing in the second piece, so it may end with the first.
        assert_eq!(check(60, 6, &[(0, 6_000), (0, 6_000)]), (Ok(()), None));
        assert_eq!(check(60, 6, &[(0, 5_800), (0, 3_000)]), (Ok(()), None));
        // Cut short, the picture or a lane. The place is told in the time of the recording.
        let (short, _) = check(60, 4, &[(0, 4_000), (0, 4_000)]);
        assert!(short.as_ref().is_err_and(|err| err.contains("only be read up to 0:11.0")), "{short:?}");
        let (short, _) = check(60, 6, &[(0, 2_000), (0, 6_000)]);
        assert!(short.as_ref().is_err_and(|err| err.contains("only be read up to 0:06.0")), "{short:?}");
        assert!(check(60, 6, &[(0, 6_000)]).0.unwrap_err().contains("1 sound tracks"));
        assert!(check(60, 7, &[(0, 6_000), (0, 6_000)]).0.unwrap_err().contains("longer than"));
        // Every second picture is gone, though the length is right.
        assert_eq!(check(30, 6, &[(0, 6_000), (0, 6_000)]), (Ok(()), Some(180)));
        // As many as there should be, but only because the one before the gap was repeated.
        let whole = recording(60, 6, &[(0, 6_000), (0, 6_000)]);
        assert_eq!(wanted.missing_pictures(&whole, Evened { repeated: 30, left_out: 0 }), Some(30));
        assert_eq!(wanted.missing_pictures(&whole, Evened { repeated: 30, left_out: 30 }), None);
        // The index promises more than there is in the file.
        assert!(wanted.check(&whole, whole.bytes_needed, &segments, 1.0).is_ok());
        assert!(wanted.check(&whole, whole.bytes_needed - 1, &segments, 1.0).is_err());

        // Twice as fast: half the length, and FFmpeg leaves out pictures by design.
        req.edits.speed = 2.0;
        let fast = Wanted::from_recording(&req, Some(&source), &segments, 2.0, &[]);
        assert!(fast.check(&recording(60, 3, &[(0, 3_000), (0, 3_000)]), 1 << 30, &segments, 2.0).is_ok());
        assert_eq!(fast.pictures, None);
    }

    #[test]
    fn a_range_is_moved_to_the_pictures_it_shows() {
        let source = mp4_index::tests::recording(60, 10, &[]);
        let of = |kept: &[(u64, u64)]| -> Vec<(i64, i64)> {
            let pieces = whole_pictures(&source, kept);
            pieces.iter().map(|&(s, e)| ((s * 60_000.0).round() as i64, (e * 60_000.0).round() as i64)).collect()
        };
        // In sixtieths of a millisecond, so that a picture takes 1000. At 3.000 s picture 180
        // appears, at 3.017 s (3016.67 ms) picture 181.
        assert_eq!(of(&[(3_000, 4_000)]), [(180_000, 240_000)]);
        assert_eq!(of(&[(3_016, 4_016)]), [(181_000, 241_000)]);
        assert_eq!(of(&[(3_017, 4_017)]), [(181_000, 241_000)]);
        assert_eq!(of(&[(2_999, 3_010)]), [(179_000, 181_000)]);
        // The recording ends where it ends, whatever was asked for.
        assert_eq!(of(&[(9_000, 10_021)]), [(540_000, 600_000)]);
        assert_eq!(of(&[(9_000, 30_000)]), [(540_000, 600_000)]);
        // Less than a picture was cut out: it is not shown twice.
        assert_eq!(of(&[(1_000, 2_010), (2_012, 3_000)]), [(60_000, 121_000), (121_000, 180_000)]);
        // Past the end there is nothing to go by.
        assert_eq!(of(&[(12_000, 13_000)]), [(720_000, 780_000)]);
    }

    #[test]
    fn default_export_mixes_lanes_down_to_one_stream() {
        let req = two_lane_req(ExportMode::LosslessHdr);
        let args = build_export_args(&req, &req.output_path, 0.0, 5.0, false, None);
        let joined = args.join(" ");
        assert!(joined.contains("[a0][a1]amix=inputs=2:duration=longest:normalize=0[amixraw]"));
        assert_eq!(args.iter().filter(|a| *a == "-map").count(), 2);
    }

    #[test]
    fn loudness_is_normalised_for_exports_and_never_for_saves_that_keep_the_lanes() {
        // `two_lane_req`: lanes 0 and 2 are audible, lane 1 is muted.
        let args_of = |keep_lanes: bool, audible_lanes: usize| {
            let mut req = two_lane_req(ExportMode::LosslessHdr);
            if audible_lanes == 1 {
                req.tracks.truncate(1);
            }
            req.preserve_audio_tracks = keep_lanes;
            req.normalize_loudness = true;
            build_export_args(&req, &req.output_path, 0.0, 5.0, false, None).join(" ")
        };
        // An export mixes the lanes down and normalises the mix.
        let export = args_of(false, 2);
        assert!(export.contains("amix") && export.contains("loudnorm"), "{export}");
        assert!(args_of(false, 1).contains("loudnorm"), "{}", args_of(false, 1));
        // A save that keeps the lanes does not: not with two audible lanes, and not with
        // one (which it used to).
        assert!(!args_of(true, 2).contains("loudnorm"), "{}", args_of(true, 2));
        assert!(!args_of(true, 1).contains("loudnorm"), "{}", args_of(true, 1));
    }

    fn sdr_req(output: Option<OutputOptions>) -> ExportRequest {
        let mut req = sample_req(ExportMode::GpuToneMapSdr {
            tonemap: ToneMapParams::default(),
            use_av1: false,
        });
        req.output = output;
        req
    }

    fn sdr_args(req: &ExportRequest) -> String {
        build_export_args(req, &req.output_path, 1.0, 10.0, true, None).join(" ")
    }

    #[test]
    fn an_export_without_choices_is_encoded_as_before_there_were_any() {
        // Clips saved to the Library: one quality at every size, no scaling, the old ceiling.
        let joined = sdr_args(&sdr_req(None));
        assert!(joined.contains(
            "-c:v h264_nvenc -preset p5 -cq 21 -profile:v high -rc vbr -b:v 0 -maxrate 58500k -bufsize 58500k"
        ), "{joined}");
        assert!(!joined.contains("scale=") && !joined.contains("fps="), "{joined}");
        // Even when the source's bitrate is known.
        let mut req = sdr_req(None);
        req.src_video = Some(SourceVideo { peak_kbps: 9_000, codec: ClipCodec::Av110Bit });
        assert!(sdr_args(&req).contains("-maxrate 58500k -bufsize 58500k"));
    }

    #[test]
    fn an_edited_hevc_clip_is_marked_like_a_recording() {
        let mut req = sample_req(ExportMode::LosslessHdr);
        req.edits.speed = 1.5;
        for src_is_hdr in [true, false] {
            req.src_is_hdr = src_is_hdr;
            req.supports_av1_hw = false;
            let hevc = sdr_args(&req);
            assert!(hevc.contains("-c:v hevc_nvenc ") && hevc.contains(" -tag:v hvc1 "), "{hevc}");
            req.supports_av1_hw = true;
            let av1 = sdr_args(&req);
            assert!(av1.contains("-c:v av1_nvenc ") && !av1.contains("-tag:v"), "{av1}");
        }
    }

    #[test]
    fn export_choices_set_the_quality_the_codec_the_size_and_the_frame_rate() {
        let with = |f: &dyn Fn(&mut OutputOptions)| {
            let mut out = OutputOptions::default();
            f(&mut out);
            sdr_req(Some(out))
        };
        // Quality, on the 4K source: two steps above the 1080p numbers.
        assert!(sdr_args(&with(&|_| {})).contains("-c:v h264_nvenc -preset p5 -cq 23 -profile:v high"));
        assert!(sdr_args(&with(&|o| o.quality = ExportQuality::Best)).contains("-cq 20 "));
        assert!(sdr_args(&with(&|o| o.quality = ExportQuality::Smaller)).contains("-cq 27 "));

        // Size: scaled after the tone-map, before the pixel format; quality follows the result.
        let hd = sdr_args(&with(&|o| o.max_height = Some(1080)));
        assert!(hd.contains(",scale=1920:1080:flags=lanczos,setsar=1,format=nv12[vout]"), "{hd}");
        assert!(hd.contains("-cq 21 "), "{hd}");
        assert!(sdr_args(&with(&|o| o.max_height = Some(1440))).contains("scale=2560:1440:flags=lanczos"));
        // Never below 720p, never enlarged.
        assert!(sdr_args(&with(&|o| o.max_height = Some(360))).contains("scale=1280:720:flags=lanczos"));
        assert!(!sdr_args(&with(&|o| o.max_height = Some(4320))).contains("scale="));

        // Codec.
        let hevc = sdr_args(&with(&|o| o.codec = ExportCodec::Hevc));
        assert!(hevc.contains("-c:v hevc_nvenc -preset p5 -cq 25 -tag:v hvc1 -rc vbr"), "{hevc}");
        let av1 = sdr_args(&with(&|o| {
            o.codec = ExportCodec::Av1;
            o.max_height = Some(1440);
        }));
        assert!(av1.contains("-c:v av1_nvenc -preset p5 -cq 25 -rc vbr"), "{av1}");
        // AV1 on a GPU that cannot encode it: H.264.
        let mut no_av1 = with(&|o| o.codec = ExportCodec::Av1);
        no_av1.supports_av1_hw = false;
        assert!(sdr_args(&no_av1).contains("-c:v h264_nvenc"));
        // H.264 cannot hold a 5120 px wide picture; scaled to 3840x1080 it can.
        let mut wide = with(&|o| o.codec = ExportCodec::H264);
        (wide.src_width, wide.src_height) = (5120, 1440);
        assert!(sdr_args(&wide).contains("-c:v av1_nvenc"));
        wide.output = Some(OutputOptions { max_height: Some(1080), ..Default::default() });
        let wide_hd = sdr_args(&wide);
        assert!(wide_hd.contains("scale=3840:1080:flags=lanczos") && wide_hd.contains("-c:v h264_nvenc"));

        // Frame rate: nothing to do at 60; a 144 fps clip becomes 48 under a limit of 60.
        assert!(!sdr_args(&with(&|o| o.max_fps = Some(60))).contains("fps="));
        let mut fast = with(&|o| o.max_fps = Some(60));
        fast.src_fps = 144;
        assert!(sdr_args(&fast).contains(",fps=48,format=nv12[vout]"));
        fast.output = Some(OutputOptions { max_fps: Some(30), ..Default::default() });
        assert!(sdr_args(&fast).contains(",fps=24,format=nv12[vout]"));
    }

    /// The `-maxrate` of an FFmpeg command line, in kbit/s. The buffer is always the same.
    fn maxrate_of(joined: &str) -> u32 {
        let value = |flag: &str| -> u32 {
            let rest = &joined[joined.find(flag).unwrap() + flag.len()..];
            rest[..rest.find('k').unwrap()].parse().unwrap()
        };
        assert_eq!(value("-maxrate "), value("-bufsize "), "{joined}");
        value("-maxrate ")
    }

    fn assert_kbps(actual: u32, expected: f64, what: &str) {
        assert!((actual as f64 - expected).abs() <= 1.0, "{what}: {actual}, expected {expected:.1}");
    }

    #[test]
    fn the_bitrate_ceiling_follows_the_busiest_second_of_the_source() {
        let best = |f: &dyn Fn(&mut OutputOptions)| {
            let mut out = OutputOptions { quality: ExportQuality::Best, ..Default::default() };
            f(&mut out);
            Some(out)
        };
        // The test export is 10 s long: 10 / 10.6 of the ceiling is left after the opening
        // burst, and 5 % comes off for NVENC's overshoot.
        let allow = 10.0 / 10.6 * 0.95;
        let mut req = sdr_req(best(&|_| {}));
        // Not measured (ffprobe failed): only the ceiling for the picture size.
        assert_eq!(maxrate_of(&sdr_args(&req)), 58_500);

        // A recording whose busiest second is 12 Mbit/s of AV1, as H.264 at the same size:
        // 12 / 0.6 = 20 Mbit/s, not the 58.5 the size alone would allow.
        req.src_video = Some(SourceVideo { peak_kbps: 12_000, codec: ClipCodec::Av110Bit });
        assert_kbps(maxrate_of(&sdr_args(&req)), 20_000.0 * allow, "AV1 to H.264");
        // As AV1 again: the source's own.
        req.output = best(&|o| o.codec = ExportCodec::Av1);
        assert_kbps(maxrate_of(&sdr_args(&req)), 12_000.0 * allow, "AV1 to AV1");
        // As HEVC.
        req.output = best(&|o| o.codec = ExportCodec::Hevc);
        assert_kbps(maxrate_of(&sdr_args(&req)), 12_000.0 * 0.7 / 0.6 * allow, "AV1 to HEVC");
        // Scaled to 1080p (a quarter of the pixels), and to half the frame rate as well.
        req.output = best(&|o| o.max_height = Some(1080));
        assert_kbps(maxrate_of(&sdr_args(&req)), 20_000.0 * 0.25f64.powf(0.75) * allow, "1080p");
        req.output = best(&|o| {
            o.max_height = Some(1080);
            o.max_fps = Some(30);
        });
        assert_kbps(maxrate_of(&sdr_args(&req)), 20_000.0 * 0.125f64.powf(0.75) * allow, "1080p30");

        // Balanced may use three quarters of the ceiling and Smaller half, so the three
        // settings differ in the busy parts of a clip, where the ceiling decides.
        req.output = Some(OutputOptions::default());
        assert_kbps(maxrate_of(&sdr_args(&req)), 20_000.0 * allow * 0.75, "Balanced");
        req.output = Some(OutputOptions { quality: ExportQuality::Smaller, ..Default::default() });
        assert_kbps(maxrate_of(&sdr_args(&req)), 20_000.0 * allow * 0.5, "Smaller");

        // A source richer than the size's own ceiling: that ceiling stays.
        req.output = best(&|_| {});
        req.src_video = Some(SourceVideo { peak_kbps: 200_000, codec: ClipCodec::H264 });
        assert_eq!(maxrate_of(&sdr_args(&req)), 58_500);

        // A speed change keeps the source ceiling and converts it. Half speed: the same
        // frames at half the rate (stated to the encoder with an fps step), so half the
        // bits a second, over twice the time (20 s).
        req.src_video = Some(SourceVideo { peak_kbps: 12_000, codec: ClipCodec::Av110Bit });
        req.edits.speed = 0.5;
        let half = sdr_args(&req);
        assert!(half.contains(&format!("fps={}", req.src_fps / 2)), "{half}");
        assert_kbps(maxrate_of(&half), 20_000.0 * 0.5 * 20.0 / 20.6 * 0.95, "half speed");
        // Half speed and at most half the frame rate: nothing more to drop, the same again.
        req.output = best(&|o| o.max_fps = Some(req.src_fps / 2));
        assert_kbps(maxrate_of(&sdr_args(&req)), 20_000.0 * 0.5 * 20.0 / 20.6 * 0.95, "half, capped");
        // Double speed: every second frame of twice the footage, 2^0.25 times the bits a
        // second, over half the time (5 s). FFmpeg drops the frames; no fps step.
        req.output = best(&|_| {});
        req.edits.speed = 2.0;
        let double = sdr_args(&req);
        assert!(!double.contains("fps="), "{double}");
        assert_kbps(maxrate_of(&double), 20_000.0 * 2f64.powf(0.25) * 5.0 / 5.6 * 0.95, "double speed");

        // A very short clip: the opening burst is most of it. 1 s is treated as the least.
        req.edits.speed = 1.0;
        let short = build_export_args(&req, &req.output_path, 1.0, 0.4, true, None).join(" ");
        assert_kbps(maxrate_of(&short), 20_000.0 / 1.6 * 0.95, "0.4 s");

        // A vertical crop of a 4K picture limited to 1920 high is exactly 1080 wide, with
        // square pixels, and is graded as the 1080p picture it is (cq 18 at Best, not 20).
        req.edits.crop = Some(CropSettings { aspect: AspectPreset::Ratio9x16, pan_x: 0.5, pan_y: 0.5 });
        req.output = Some(OutputOptions {
            quality: ExportQuality::Best,
            max_height: Some(1920),
            ..Default::default()
        });
        let vertical = sdr_args(&req);
        assert!(vertical.contains("crop=1214:2160:"), "{vertical}");
        assert!(vertical.contains("scale=1080:1920:flags=lanczos,setsar=1"), "{vertical}");
        assert!(vertical.contains("-cq 18 "), "{vertical}");
        // The smallest there is has 720 lines on its short side, not on its long one.
        req.output = Some(OutputOptions { max_height: Some(720), ..Default::default() });
        let smallest = sdr_args(&req);
        assert!(smallest.contains("scale=720:1280:flags=lanczos"), "{smallest}");
        // The mirror image: a 16:9 crop of a 16:10 picture (1680 x 944) at 720p is 1280 wide.
        let (w, h) = (req.src_width, req.src_height);
        (req.src_width, req.src_height) = (1680, 1050);
        req.edits.crop = Some(CropSettings { aspect: AspectPreset::Ratio16x9, pan_x: 0.5, pan_y: 0.5 });
        req.output = Some(OutputOptions { max_height: Some(720), ..Default::default() });
        let wide = sdr_args(&req);
        assert!(wide.contains("crop=1680:944:"), "{wide}");
        assert!(wide.contains("scale=1280:720:flags=lanczos"), "{wide}");
        // Without a crop the picture's own shape is kept, to the even number below.
        (req.src_width, req.src_height) = (4096, 2160);
        req.edits.crop = None;
        assert!(sdr_args(&req).contains("scale=1364:720:flags=lanczos"));
        (req.src_width, req.src_height) = (w, h);

        // A frame-rate limit of 0 from a malformed request is no limit.
        req.output = Some(OutputOptions { max_fps: Some(0), ..Default::default() });
        assert!(!sdr_args(&req).contains("fps="));
    }

    /// Against a real FFmpeg (skipped when FFmpeg is not installed).
    #[test]
    fn the_busiest_second_of_a_real_file_is_measured_and_cuts_are_left_out() {
        let Ok(ffmpeg_bin) = resolve_ffmpeg_binary(None) else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("lumaclip_peak_it_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Four seconds: a grey picture, with heavy noise over the third second only.
        let clip = dir.join("quiet_busy_quiet.mp4");
        let made = std::process::Command::new(&ffmpeg_bin)
            .args(["-y", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i"])
            .arg("color=c=gray:size=320x180:rate=10:duration=4,noise=alls=80:allf=t:enable='between(t,2,2.95)'")
            .args(["-c:v", "mpeg4", "-q:v", "4", "-g", "10"])
            .arg(&clip)
            .status();
        if !matches!(made, Ok(s) if s.success()) {
            eprintln!("skipping: could not synthesize a test clip with this ffmpeg build");
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let video = Mp4Index::read(&clip).unwrap().video;
        let peak = |kept: &[(f64, f64)]| video.busiest_second_kbps(kept).unwrap();
        let whole = peak(&[(0.0, 4.0)]);
        let busy_only = peak(&[(2.0, 3.0)]);
        let quiet_only = peak(&[(0.0, 2.0), (3.0, 4.0)]);
        // The busy second sets the peak of the whole clip, far above the file's average.
        let average_kbps = std::fs::metadata(&clip).unwrap().len() as f64 * 8.0 / 4.0 / 1000.0;
        assert_eq!(whole, busy_only);
        assert!(whole as f64 > average_kbps * 2.0, "peak {whole}, average {average_kbps:.0}");
        // With the busy second cut out, what is kept is quiet.
        assert!(quiet_only * 5 < whole, "quiet {quiet_only}, whole {whole}");
        // The codec is not one LumaClip records: no ceiling at all.
        assert_eq!(measure_source_video(&video, &[(0.0, 4.0)]), None);
        let recorded = mp4_index::tests::recording(10, 4, &[]).video;
        let measured = measure_source_video(&recorded, &[(0.0, 4.0)]).unwrap();
        assert_eq!(measured, SourceVideo { peak_kbps: 80, codec: ClipCodec::Hevc10Bit });
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Against a real FFmpeg (skipped when FFmpeg is not installed).
    #[test]
    fn audio_streams_are_counted_and_the_video_codec_is_named() {
        let Ok(ffmpeg_bin) = resolve_ffmpeg_binary(None) else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("lumaclip_probe_it_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let make = |name: &str, audio_streams: usize| -> Option<PathBuf> {
            let out = dir.join(name);
            let mut cmd = std::process::Command::new(&ffmpeg_bin);
            cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i"])
                .arg("testsrc2=size=160x90:rate=10:duration=1");
            for _ in 0..audio_streams {
                cmd.args(["-f", "lavfi", "-i", "sine=frequency=440:duration=1"]);
            }
            cmd.args(["-map", "0:v"]);
            for input in 1..=audio_streams {
                cmd.args(["-map", &format!("{input}:a")]);
            }
            cmd.args(["-c:v", "mpeg4", "-c:a", "aac"]).arg(&out);
            matches!(cmd.status(), Ok(s) if s.success()).then_some(out)
        };
        let (Some(silent), Some(three)) = (make("silent.mp4", 0), make("three.mp4", 3)) else {
            eprintln!("skipping: could not synthesize a test clip with this ffmpeg build");
            let _ = std::fs::remove_dir_all(&dir);
            return;
        };
        assert_eq!(count_audio_streams(&ffmpeg_bin, &silent), Some(0));
        assert_eq!(count_audio_streams(&ffmpeg_bin, &three), Some(3));
        assert_eq!(probe_video_codec_name(&ffmpeg_bin, &three).as_deref(), Some("mpeg4"));
        // A file that is not there (or not a video) is "unknown", not "no audio".
        assert_eq!(count_audio_streams(&ffmpeg_bin, &dir.join("missing.mp4")), None);
        assert_eq!(probe_video_codec_name(&ffmpeg_bin, &dir.join("missing.mp4")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preserve_audio_tracks_keeps_each_unmuted_lane_as_its_own_stream() {
        let mut req = two_lane_req(ExportMode::LosslessHdr);
        req.preserve_audio_tracks = true;
        req.normalize_loudness = true; // must be ignored per-lane
        let args = build_export_args(&req, &req.output_path, 0.0, 5.0, false, None);
        let joined = args.join(" ");
        assert!(!joined.contains("amix"));
        assert!(!joined.contains("loudnorm"));
        assert!(joined.contains("[0:a:0]volume=1.000[a0]"));
        assert!(joined.contains("[0:a:2]volume=0.500,highpass=f=80,afftdn=nf=-25[a1]"));
        assert!(joined.contains("-map 0:v:0 -map [a0] -map [a1] -c:v copy"));

        // With a speed change each lane gets its own post chain.
        req.edits.speed = 2.0;
        let joined = build_export_args(&req, &req.output_path, 0.0, 5.0, false, None).join(" ");
        assert!(joined.contains("[a0]atempo=2.000[aout0]"));
        assert!(joined.contains("[a1]atempo=2.000[aout1]"));
        assert!(joined.contains("-map [vout] -map [aout0] -map [aout1]"));
    }

    #[test]
    fn preserve_audio_tracks_concats_every_lane_across_snipped_segments() {
        let mut req = two_lane_req(ExportMode::LosslessHdr);
        req.preserve_audio_tracks = true;
        let args = build_export_args_for_segments(
            &req,
            &req.output_path,
            &[(1.0, 4.0), (6.0, 11.0)],
            None,
            None,
            false,
            None,
        );
        let joined = args.join(" ");
        assert!(joined.contains("[a0]asplit=2[asp0_0][asp0_1]"));
        assert!(joined.contains("[a1]asplit=2[asp1_0][asp1_1]"));
        assert!(joined.contains("[asp1_1]atrim=start=5.000000:end=10.000000,asetpts=PTS-STARTPTS[as1_1]"));
        assert!(joined.contains(
            "[vs0][as0_0][as1_0][vs1][as0_1][as1_1]concat=n=2:v=1:a=2[vcat][acat0][acat1]"
        ));
        assert!(joined.contains("-map [vout] -map [acat0] -map [acat1]"));
    }

    #[test]
    fn preserve_audio_tracks_with_one_audible_lane_matches_the_mixdown_path() {
        let mut req = sample_req(ExportMode::LosslessHdr);
        let mixed = build_export_args(&req, &req.output_path, 0.0, 5.0, false, None);
        req.preserve_audio_tracks = true;
        let preserved = build_export_args(&req, &req.output_path, 0.0, 5.0, false, None);
        assert_eq!(mixed, preserved);
    }

    #[test]
    fn muted_export_has_no_audio_stream() {
        let mut req = sample_req(ExportMode::LosslessHdr);
        req.tracks[0].muted = true;
        let args = build_export_args_for_segments(
            &req,
            &req.output_path,
            &[(1.0, 4.0), (6.0, 11.0)],
            None,
            None,
            false,
            None,
        );
        let joined = args.join(" ");
        assert!(joined.contains("concat=n=2:v=1:a=0[vcat]"));
        assert!(args.iter().any(|a| a == "-an"));
    }

    #[test]
    fn replace_file_with_rollback_swaps_content_and_never_loses_the_original() {
        let dir = std::env::temp_dir().join(format!("lumaclip_replace_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("clip.mp4");
        let tmp = dir.join(".overwrite.mp4");

        std::fs::write(&dest, b"original").unwrap();
        std::fs::write(&tmp, b"trimmed").unwrap();
        replace_file_with_rollback(&tmp, &dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"trimmed");
        assert!(!tmp.exists());
        assert!(!dir.join("clip.mp4.lumaclip-old").exists());

        // Missing replacement: the original must be left exactly as it was.
        let err = replace_file_with_rollback(&tmp, &dest).unwrap_err();
        assert!(err.to_string().contains("missing"));
        assert_eq!(std::fs::read(&dest).unwrap(), b"trimmed");

        // Destination that does not exist yet is a plain move.
        std::fs::write(&tmp, b"fresh").unwrap();
        let fresh_dest = dir.join("new.mp4");
        replace_file_with_rollback(&tmp, &fresh_dest).unwrap();
        assert_eq!(std::fs::read(&fresh_dest).unwrap(), b"fresh");

        // A clip that a player has open stays as it is.
        std::fs::write(&tmp, b"newer").unwrap();
        let player = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new().read(true).share_mode(1).open(&dest).unwrap()
        };
        let err = replace_file_with_rollback(&tmp, &dest).unwrap_err();
        assert!(err.to_string().starts_with("Another program has this clip open"), "{err:#}");
        assert_eq!(std::fs::read(&dest).unwrap(), b"trimmed");
        assert!(!dir.join("clip.mp4.lumaclip-old").exists());
        assert!(delete_original_after_trim(&dest).unwrap_err().to_string().contains("could not be deleted"));
        drop(player);
        replace_file_with_rollback(&tmp, &dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"newer");
        delete_original_after_trim(&dest).unwrap();
        delete_original_after_trim(&dest).unwrap();
        assert!(!dest.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn map_source_ms_follows_trim_snips_and_speed() {
        let kept = [(2_000, 5_000), (8_000, 10_000)];
        assert_eq!(map_source_ms_to_output_ms(&kept, 1.0, 1_999), None);
        assert_eq!(map_source_ms_to_output_ms(&kept, 1.0, 2_000), Some(0));
        assert_eq!(map_source_ms_to_output_ms(&kept, 1.0, 4_500), Some(2_500));
        assert_eq!(map_source_ms_to_output_ms(&kept, 1.0, 6_000), None);
        assert_eq!(map_source_ms_to_output_ms(&kept, 1.0, 9_000), Some(4_000));
        assert_eq!(map_source_ms_to_output_ms(&kept, 2.0, 9_000), Some(2_000));
        assert_eq!(map_source_ms_to_output_ms(&kept, 0.5, 4_500), Some(5_000));
        assert_eq!(map_source_ms_to_output_ms(&kept, 1.0, 10_001), None);
        assert_eq!(map_source_ms_to_output_ms(&[], 1.0, 0), None);
    }

    #[test]
    fn sdr_encoder_falls_back_when_av1_or_h264_cannot_be_used() {
        // AV1 only when asked for AND supported (RTX 20/30 cannot encode AV1).
        assert_eq!(sdr_video_encoder(true, true, 1920, 1080), "av1_nvenc");
        assert_eq!(sdr_video_encoder(true, false, 1920, 1080), "h264_nvenc");
        assert_eq!(sdr_video_encoder(false, true, 3840, 2160), "h264_nvenc");
        // H.264 NVENC stops at 4096 px: super-ultrawide goes to AV1, or HEVC without AV1.
        assert_eq!(sdr_video_encoder(false, true, 5120, 1440), "av1_nvenc");
        assert_eq!(sdr_video_encoder(false, false, 5120, 1440), "hevc_nvenc");

        let mut req = sample_req(ExportMode::GpuToneMapSdr {
            tonemap: ToneMapParams::default(),
            use_av1: true,
        });
        req.supports_av1_hw = false;
        let args = build_export_args(&req, Path::new("out.mp4"), 0.0, 10.0, true, None);
        assert!(args.iter().any(|a| a == "h264_nvenc"), "{args:?}");
        assert!(!args.iter().any(|a| a == "av1_nvenc"));

        req.src_width = 5120;
        req.src_height = 1440;
        let args = build_export_args(&req, Path::new("out.mp4"), 0.0, 10.0, true, None);
        assert!(args.iter().any(|a| a == "hevc_nvenc"), "{args:?}");
    }

    #[test]
    fn discord_export_refuses_a_selection_that_cannot_fit_before_encoding() {
        if resolve_ffmpeg_binary(None).is_err() {
            eprintln!("skipping: ffmpeg not found");
            return;
        }
        let mut req = sample_req(ExportMode::DiscordAutoFit {
            limit_mb: 10,
            use_av1: false,
            tonemap: ToneMapParams::default(),
            copy_to_clipboard: true,
        });
        req.start_ms = 0;
        req.end_ms = 900_000; // 15 minutes into 10 MB
        let err = run_export(&req, |_| {}).unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("too long to fit in 10 MB"), "{msg}");
        assert!(msg.contains("4 min 4 s"), "{msg}");
    }
}
