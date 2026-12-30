//! 3-tier clip stitcher:
//! - Tier 1 (`LosslessCopy`): stream-copies video and audio via FFmpeg's concat demuxer.
//! - Tier 2 (`LosslessVideoAudioPad`): stream-copies video and aligns/pads audio lanes with silence.
//! - Tier 3 (`ConvertLcd`): opt-in single-pass GPU encode to the lowest common denominator.

use crate::mp4_index::Mp4Index;
use crate::tonemap::LOOK_NATURAL;
use crate::{default_true, drive, ffmpeg, file_len, replace_file_with_rollback, sdr_maxrate_cap_kbps, temp_mp4_path, Route, GOP_SECS};
use anyhow::{anyhow, Context, Result};
use lumaclip_core::{AudioTrackMeta, ClipCodec};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StitchTier {
    LosslessCopy,
    LosslessVideoAudioPad,
    ConvertLcd,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StitchInput {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub codec: ClipCodec,
    pub is_hdr: bool,
    pub max_cll: u16,
    pub tracks: Vec<AudioTrackMeta>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StitchRequest {
    pub inputs: Vec<StitchInput>,
    pub output_path: PathBuf,
    #[serde(default)]
    pub allow_convert: bool,
    #[serde(default = "default_true")]
    pub supports_av1_hw: bool,
    pub ffmpeg_override: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StitchResult {
    pub output_path: PathBuf,
    pub file_size_bytes: u64,
    pub duration_ms: u64,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub codec: ClipCodec,
    pub is_hdr: bool,
    pub tracks: Vec<AudioTrackMeta>,
    pub tier: StitchTier,
    pub input_durations_ms: Vec<u64>,
    pub tonemap_cpu_fallback: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LcdTarget {
    width: u32,
    height: u32,
    fps: u32,
    is_hdr: bool,
    codec: ClipCodec,
    encoder: &'static str,
}

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        drive::remove(&self.0);
    }
}

/// Footage a file keeps before its start or after its end without showing it, as a trim
/// without re-encoding leaves it behind an edit list. With more than this the file cannot be
/// joined to others by stream copy: the hidden pictures would play in the middle of the clip.
const MOST_HIDDEN_SECS: f64 = 0.05;

fn hides_footage(index: &Mp4Index) -> bool {
    index.video.hidden_lead_secs() > MOST_HIDDEN_SECS || index.video.hidden_tail_secs() > MOST_HIDDEN_SECS
}

/// Whether the clip in this file can only be stitched by converting, whatever it is joined
/// with. Reads the index only, so it can be asked before the job starts.
pub fn needs_convert_to_stitch(path: &Path) -> Result<bool> {
    Ok(hides_footage(&Mp4Index::read(path)?))
}

/// Formats one `file '...'` line for FFmpeg's concat demuxer on Windows.
pub(crate) fn concat_manifest_line(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let normalized = if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        format!("//{unc}")
    } else {
        raw.strip_prefix(r"\\?\").unwrap_or(&raw).to_string()
    }
    .replace('\\', "/");
    let escaped = normalized.replace('\'', r"'\''");
    format!("file '{escaped}'")
}

fn temp_concat_path(dest: &Path) -> PathBuf {
    let stem = dest
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "stitch".to_string());
    let name = format!("{stem}.concat.txt");
    match dest.parent() {
        Some(parent) => parent.join(name),
        None => PathBuf::from(name),
    }
}

fn canonical_lane_key(name: &str, fallback_index: usize) -> (String, String) {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return (
            format!("track_{fallback_index}"),
            format!("Track {}", fallback_index + 1),
        );
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("game") || lower == "desktop" {
        ("game".into(), "Game".into())
    } else if lower.contains("voice") || lower.contains("discord") || lower.contains("teamspeak") {
        ("voice".into(), "Voice chat".into())
    } else if lower.contains("mic") {
        ("mic".into(), "My microphone".into())
    } else if lower.contains("other") || lower.contains("music") || lower.contains("browser") {
        ("other".into(), "All other sound".into())
    } else {
        (lower, trimmed.to_string())
    }
}

fn canonical_rank(key: &str) -> u8 {
    match key {
        "game" => 0,
        "voice" => 1,
        "mic" => 2,
        "other" => 3,
        _ => 4,
    }
}

fn input_stream_lanes(input: &StitchInput, stream_count: usize) -> Vec<(String, usize, String)> {
    let mut seen: HashMap<String, usize> = HashMap::new();
    (0..stream_count)
        .map(|s_idx| {
            let raw_name = input.tracks.get(s_idx).map_or("", |t| t.name.as_str());
            let (key, display) = canonical_lane_key(raw_name, s_idx);
            let occ = seen.entry(key.clone()).or_insert(0);
            let cur_occ = *occ;
            *occ += 1;
            let display = if cur_occ == 0 {
                display
            } else {
                format!("{display} {}", cur_occ + 1)
            };
            (key, cur_occ, display)
        })
        .collect()
}

/// Builds the canonical union of audio lanes across all inputs and maps each input to
/// `Option<stream_index>` (never referencing a stream beyond `stream_counts[i]`).
fn build_unified_lanes(
    inputs: &[StitchInput],
    stream_counts: &[usize],
) -> (Vec<AudioTrackMeta>, Vec<Vec<Option<usize>>>) {
    struct LaneEntry {
        key: String,
        occ: usize,
        name: String,
        sample_rate: u32,
        channels: u8,
        first_seen: usize,
    }

    let mut per_input = Vec::with_capacity(inputs.len());
    let mut entries: Vec<LaneEntry> = Vec::new();
    let mut entry_index: HashMap<(String, usize), usize> = HashMap::new();

    for (input_idx, input) in inputs.iter().enumerate() {
        let count = stream_counts.get(input_idx).copied().unwrap_or(0);
        let lanes = input_stream_lanes(input, count);
        for (s_idx, (key, occ, display)) in lanes.iter().enumerate() {
            let id = (key.clone(), *occ);
            if !entry_index.contains_key(&id) {
                let meta = input.tracks.get(s_idx);
                let sample_rate = meta.map_or(48_000, |t| t.sample_rate.max(8_000));
                let channels = meta.map_or(2, |t| t.channels.max(1));
                let idx = entries.len();
                entries.push(LaneEntry {
                    key: key.clone(),
                    occ: *occ,
                    name: display.clone(),
                    sample_rate,
                    channels,
                    first_seen: idx,
                });
                entry_index.insert(id, idx);
            }
        }
        per_input.push(lanes);
    }

    entries.sort_by_key(|entry| {
        let rank = canonical_rank(&entry.key);
        if rank < 4 {
            (rank, entry.occ, entry.first_seen)
        } else {
            (4, 0, entry.first_seen)
        }
    });

    let unified_tracks: Vec<AudioTrackMeta> = entries
        .iter()
        .enumerate()
        .map(|(index, entry)| AudioTrackMeta {
            index: index as u8,
            name: entry.name.clone(),
            sample_rate: entry.sample_rate,
            channels: entry.channels,
        })
        .collect();

    let mut lane_map = Vec::with_capacity(inputs.len());
    for lanes in &per_input {
        let mut row = Vec::with_capacity(entries.len());
        for entry in &entries {
            let found = lanes
                .iter()
                .position(|(k, occ, _)| k == &entry.key && *occ == entry.occ);
            row.push(found);
        }
        lane_map.push(row);
    }

    (unified_tracks, lane_map)
}

fn select_tier(
    inputs: &[StitchInput],
    effective_codecs: &[ClipCodec],
    has_elst_trim: bool,
    stream_counts: &[usize],
    all_audio_aac: bool,
) -> StitchTier {
    let first_video = (
        inputs[0].width,
        inputs[0].height,
        inputs[0].fps,
        effective_codecs[0],
        inputs[0].is_hdr,
    );
    let video_params_match = inputs.iter().zip(effective_codecs).all(|(input, &codec)| {
        (input.width, input.height, input.fps, codec, input.is_hdr) == first_video
    });
    if !video_params_match || has_elst_trim {
        return StitchTier::ConvertLcd;
    }

    let first_audio_keys: Vec<(String, usize)> = input_stream_lanes(&inputs[0], stream_counts[0])
        .into_iter()
        .map(|(k, occ, _)| (k, occ))
        .collect();
    let audio_keys_match = inputs.iter().zip(stream_counts).all(|(input, &count)| {
        let keys: Vec<(String, usize)> = input_stream_lanes(input, count)
            .into_iter()
            .map(|(k, occ, _)| (k, occ))
            .collect();
        keys == first_audio_keys
    });
    if audio_keys_match && all_audio_aac {
        StitchTier::LosslessCopy
    } else {
        StitchTier::LosslessVideoAudioPad
    }
}

fn compute_lcd_target(inputs: &[StitchInput], supports_av1_hw: bool) -> LcdTarget {
    let smallest = inputs
        .iter()
        .min_by_key(|i| (i.height, i.width))
        .expect("stitch requires at least 2 inputs");
    let width = (smallest.width & !1).max(2);
    let height = (smallest.height & !1).max(2);
    let fps = inputs.iter().map(|i| i.fps).min().unwrap_or(60).max(1);
    let is_hdr = inputs.iter().all(|i| i.is_hdr);
    let (codec, encoder) = if supports_av1_hw {
        (ClipCodec::Av110Bit, "av1_nvenc")
    } else {
        (ClipCodec::Hevc10Bit, "hevc_nvenc")
    };
    LcdTarget {
        width,
        height,
        fps,
        is_hdr,
        codec,
        encoder,
    }
}

fn append_audio_lane_filters(
    filter_parts: &mut Vec<String>,
    audio_input_offset: usize,
    input_durs: &[f64],
    unified_tracks: &[AudioTrackMeta],
    lane_map: &[Vec<Option<usize>>],
) {
    let n = input_durs.len();
    for l in 0..unified_tracks.len() {
        let mut concat_inputs = String::new();
        for (i, &dur) in input_durs.iter().enumerate() {
            let input_idx = i + audio_input_offset;
            let label = format!("[al{l}_{i}]");
            if let Some(s_idx) = lane_map[i][l] {
                filter_parts.push(format!(
                    "[{input_idx}:a:{s_idx}]aresample=48000:async=1:first_pts=0,aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo,apad=whole_dur={dur:.6},atrim=0:{dur:.6},asetpts=PTS-STARTPTS{label}"
                ));
            } else {
                filter_parts.push(format!(
                    "anullsrc=r=48000:cl=stereo,aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo,atrim=0:{dur:.6},asetpts=PTS-STARTPTS{label}"
                ));
            }
            concat_inputs.push_str(&label);
        }
        filter_parts.push(format!("{concat_inputs}concat=n={n}:v=0:a=1[aout{l}]"));
    }
}

fn append_audio_output_args(args: &mut Vec<String>, unified_tracks: &[AudioTrackMeta]) {
    if unified_tracks.is_empty() {
        args.push("-an".into());
        return;
    }
    args.extend(["-c:a".into(), "aac".into(), "-b:a".into(), "192k".into()]);
    for (l, track) in unified_tracks.iter().enumerate() {
        args.extend([
            format!("-metadata:s:a:{l}"),
            format!("title={}", track.name),
            format!("-disposition:a:{l}"),
            if l == 0 { "default".into() } else { "0".into() },
        ]);
    }
}

fn build_tier1_args(manifest_path: &Path, output_path: &Path) -> Vec<String> {
    vec![
        "-y".into(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-progress".into(),
        "pipe:1".into(),
        "-f".into(),
        "concat".into(),
        "-safe".into(),
        "0".into(),
        "-i".into(),
        manifest_path.to_string_lossy().into_owned(),
        "-map".into(),
        "0".into(),
        "-c".into(),
        "copy".into(),
        "-movflags".into(),
        "+faststart".into(),
        output_path.to_string_lossy().into_owned(),
    ]
}

fn build_tier2_args(
    manifest_path: &Path,
    inputs: &[StitchInput],
    input_durs: &[f64],
    unified_tracks: &[AudioTrackMeta],
    lane_map: &[Vec<Option<usize>>],
    output_path: &Path,
) -> Vec<String> {
    let mut args = vec![
        "-y".into(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-progress".into(),
        "pipe:1".into(),
        "-f".into(),
        "concat".into(),
        "-safe".into(),
        "0".into(),
        "-i".into(),
        manifest_path.to_string_lossy().into_owned(),
    ];

    if unified_tracks.is_empty() {
        args.extend([
            "-map".into(),
            "0:v:0".into(),
            "-c:v".into(),
            "copy".into(),
            "-an".into(),
            "-movflags".into(),
            "+faststart".into(),
            output_path.to_string_lossy().into_owned(),
        ]);
        return args;
    }

    for input in inputs {
        args.extend(["-i".into(), input.path.to_string_lossy().into_owned()]);
    }

    let mut filter_parts = Vec::new();
    append_audio_lane_filters(&mut filter_parts, 1, input_durs, unified_tracks, lane_map);
    args.extend(["-filter_complex".into(), filter_parts.join(";")]);

    args.extend(["-map".into(), "0:v:0".into()]);
    for l in 0..unified_tracks.len() {
        args.extend(["-map".into(), format!("[aout{l}]")]);
    }
    args.extend(["-c:v".into(), "copy".into()]);
    append_audio_output_args(&mut args, unified_tracks);
    args.extend([
        "-movflags".into(),
        "+faststart".into(),
        output_path.to_string_lossy().into_owned(),
    ]);
    args
}

fn build_tier3_args(
    inputs: &[StitchInput],
    input_durs: &[f64],
    unified_tracks: &[AudioTrackMeta],
    lane_map: &[Vec<Option<usize>>],
    target: LcdTarget,
    card_tonemaps: bool,
    output_path: &Path,
) -> Vec<String> {
    let mut args = vec![
        "-y".into(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-progress".into(),
        "pipe:1".into(),
    ];
    for input in inputs {
        args.extend(["-i".into(), input.path.to_string_lossy().into_owned()]);
    }

    let mut filter_parts = Vec::with_capacity(inputs.len() + 1 + unified_tracks.len() * (inputs.len() + 1));
    let mut v_concat = String::new();
    for (i, input) in inputs.iter().enumerate() {
        let mut steps = Vec::new();
        if input.is_hdr && !target.is_hdr {
            steps.push(LOOK_NATURAL.filter(card_tonemaps, input.max_cll));
        }
        steps.push(format!(
            "scale={}:{}:force_original_aspect_ratio=decrease:flags=lanczos,pad={}:{}:(ow-iw)/2:(oh-ih)/2:color=black,setsar=1,fps={}",
            target.width, target.height, target.width, target.height, target.fps
        ));
        if target.is_hdr {
            steps.push(
                "setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc:range=tv,format=p010le"
                    .into(),
            );
        } else {
            steps.push("format=nv12".into());
        }
        steps.push("setpts=PTS-STARTPTS".into());
        let label = format!("[vs{i}]");
        filter_parts.push(format!("[{i}:v:0]{}{label}", steps.join(",")));
        v_concat.push_str(&label);
    }
    filter_parts.push(format!("{v_concat}concat=n={}:v=1:a=0[vout]", inputs.len()));
    append_audio_lane_filters(&mut filter_parts, 0, input_durs, unified_tracks, lane_map);

    args.extend(["-filter_complex".into(), filter_parts.join(";")]);
    args.extend(["-map".into(), "[vout]".into()]);
    for l in 0..unified_tracks.len() {
        args.extend(["-map".into(), format!("[aout{l}]")]);
    }

    let use_av1 = target.encoder == "av1_nvenc";
    let cap_kbps = sdr_maxrate_cap_kbps(target.height, target.fps, use_av1);
    let cap = format!("{cap_kbps}k");
    args.extend([
        "-c:v".into(),
        target.encoder.into(),
        "-preset".into(),
        "p5".into(),
        "-cq".into(),
        "24".into(),
        "-rc".into(),
        "vbr".into(),
        "-b:v".into(),
        "0".into(),
        "-maxrate".into(),
        cap.clone(),
        "-bufsize".into(),
        cap,
        "-rc-lookahead".into(),
        "0".into(),
        "-spatial-aq".into(),
        "0".into(),
        "-temporal-aq".into(),
        "0".into(),
        "-g".into(),
        (target.fps * GOP_SECS).to_string(),
    ]);
    if target.encoder == "hevc_nvenc" {
        args.extend(["-tag:v".into(), "hvc1".into()]);
        if target.is_hdr {
            args.extend(["-profile:v".into(), "main10".into()]);
        }
    }
    if target.is_hdr {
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
    append_audio_output_args(&mut args, unified_tracks);
    args.extend([
        "-movflags".into(),
        "+faststart".into(),
        output_path.to_string_lossy().into_owned(),
    ]);
    args
}

/// Stitches two or more clips into `req.output_path` atomically using the highest lossless tier
/// possible (or lowest-common-denominator GPU conversion when `req.allow_convert` is `true`).
pub fn run_stitch_cancellable<F>(
    req: &StitchRequest,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<StitchResult>
where
    F: FnMut(f32),
{
    let tmp_output = temp_mp4_path(&req.output_path);
    let result = stitch_through(req, &tmp_output, cancel, &mut on_progress);
    if result.is_err() {
        drive::remove(&tmp_output);
    }
    result
}

fn stitch_through<F>(
    req: &StitchRequest,
    tmp_output: &Path,
    cancel: &AtomicBool,
    on_progress: &mut F,
) -> Result<StitchResult>
where
    F: FnMut(f32),
{
    if cancel.load(Ordering::Relaxed) {
        return Err(anyhow!("Stitch cancelled."));
    }
    if req.inputs.len() < 2 {
        return Err(anyhow!("Select at least 2 clips to stitch together."));
    }

    if let Some(parent) = req.output_path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let mut indices = Vec::with_capacity(req.inputs.len());
    for input in &req.inputs {
        let index = Mp4Index::read(&input.path).map_err(|err| {
            tracing::warn!("Could not inspect {}: {err:#}", input.path.display());
            anyhow!("LumaClip could not read one of the selected clips, so nothing was stitched.")
        })?;
        indices.push(index);
    }

    let input_durs: Vec<f64> = indices.iter().map(|idx| idx.ends_at().max(0.05)).collect();
    let expected_secs: f64 = input_durs.iter().sum();
    let effective_codecs: Vec<ClipCodec> = indices
        .iter()
        .zip(&req.inputs)
        .map(|(idx, input)| idx.video.codec().unwrap_or(input.codec))
        .collect();
    let stream_counts: Vec<usize> = indices.iter().map(|idx| idx.audio.len()).collect();
    let all_audio_aac = indices
        .iter()
        .all(|idx| idx.audio.iter().all(|a| &a.format == b"mp4a"));
    let has_elst_trim = indices.iter().any(hides_footage);

    let first_video = (
        req.inputs[0].width,
        req.inputs[0].height,
        req.inputs[0].fps,
        effective_codecs[0],
        req.inputs[0].is_hdr,
    );
    let video_params_match = req
        .inputs
        .iter()
        .zip(&effective_codecs)
        .all(|(input, &codec)| {
            (input.width, input.height, input.fps, codec, input.is_hdr) == first_video
        });

    let tier = select_tier(
        &req.inputs,
        &effective_codecs,
        has_elst_trim,
        &stream_counts,
        all_audio_aac,
    );
    if tier == StitchTier::ConvertLcd && !req.allow_convert {
        if video_params_match && has_elst_trim {
            return Err(anyhow!(
                "One or more clips were previously trimmed losslessly and cannot be joined without re-encoding. Turn on \"Convert all clips to match\" to stitch them together."
            ));
        }
        return Err(anyhow!(
            "These clips have different video formats and cannot be stitched losslessly. Remove the flagged clip(s) or turn on \"Convert all clips to match\"."
        ));
    }

    let (mut unified_tracks, lane_map) = build_unified_lanes(&req.inputs, &stream_counts);
    if tier != StitchTier::LosslessCopy {
        for track in &mut unified_tracks {
            track.sample_rate = 48_000;
            track.channels = 2;
        }
    }

    let ffmpeg_bin = ffmpeg::resolve_ffmpeg_binary(req.ffmpeg_override.as_deref())?;
    let mut tonemap_cpu_fallback = false;
    let (out_width, out_height, out_fps, out_codec, out_is_hdr) = match tier {
        StitchTier::LosslessCopy => {
            let manifest_path = temp_concat_path(&req.output_path);
            let content: String = req
                .inputs
                .iter()
                .map(|input| concat_manifest_line(&input.path))
                .collect::<Vec<_>>()
                .join("\n");
            std::fs::write(&manifest_path, content).with_context(|| {
                format!("Failed to write stitch manifest {}", manifest_path.display())
            })?;
            let _manifest_guard = TempFileGuard(manifest_path.clone());

            drive::remove(tmp_output);
            let args = build_tier1_args(&manifest_path, tmp_output);
            ffmpeg::run_ffmpeg(&ffmpeg_bin, &args, expected_secs, cancel, on_progress)?;
            (
                req.inputs[0].width,
                req.inputs[0].height,
                req.inputs[0].fps,
                effective_codecs[0],
                req.inputs[0].is_hdr,
            )
        }
        StitchTier::LosslessVideoAudioPad => {
            let manifest_path = temp_concat_path(&req.output_path);
            let content: String = req
                .inputs
                .iter()
                .map(|input| concat_manifest_line(&input.path))
                .collect::<Vec<_>>()
                .join("\n");
            std::fs::write(&manifest_path, content).with_context(|| {
                format!("Failed to write stitch manifest {}", manifest_path.display())
            })?;
            let _manifest_guard = TempFileGuard(manifest_path.clone());

            drive::remove(tmp_output);
            let mut args = Route::PROCESSOR.options();
            args.extend(build_tier2_args(
                &manifest_path,
                &req.inputs,
                &input_durs,
                &unified_tracks,
                &lane_map,
                tmp_output,
            ));
            ffmpeg::run_ffmpeg(&ffmpeg_bin, &args, expected_secs, cancel, on_progress)?;
            (
                req.inputs[0].width,
                req.inputs[0].height,
                req.inputs[0].fps,
                effective_codecs[0],
                req.inputs[0].is_hdr,
            )
        }
        StitchTier::ConvertLcd => {
            let target = compute_lcd_target(&req.inputs, req.supports_av1_hw);
            let any_hdr_to_sdr = !target.is_hdr && req.inputs.iter().any(|i| i.is_hdr);
            let mut route = Route {
                card_decodes: false,
                card_tonemaps: any_hdr_to_sdr,
            };
            loop {
                drive::remove(tmp_output);
                let mut args = route.options();
                args.extend(build_tier3_args(
                    &req.inputs,
                    &input_durs,
                    &unified_tracks,
                    &lane_map,
                    target,
                    route.card_tonemaps,
                    tmp_output,
                ));
                let err = match ffmpeg::run_ffmpeg(
                    &ffmpeg_bin,
                    &args,
                    expected_secs,
                    cancel,
                    on_progress,
                ) {
                    Ok(_) => break,
                    Err(err) if cancel.load(Ordering::Relaxed) => return Err(err),
                    Err(err) => err,
                };
                let said = format!("{err:#}");
                tracing::warn!("Stitch with {route:?} failed: {said}");
                let Some(next) = route.after(&said) else {
                    return Err(route.known_failure(&said).map_or(err, |why| anyhow!(why)));
                };
                route = next;
            }
            tonemap_cpu_fallback = any_hdr_to_sdr && !route.card_tonemaps;
            (
                target.width,
                target.height,
                target.fps,
                target.codec,
                target.is_hdr,
            )
        }
    };

    let written = Mp4Index::read(tmp_output).map_err(|err| {
        tracing::warn!("The stitched file cannot be read back: {err:#}");
        anyhow!("The stitched file could not be read back, so it was not kept.")
    })?;
    let file_size_bytes = file_len(tmp_output)?;
    if written.bytes_needed > file_size_bytes {
        return Err(anyhow!(
            "The stitched file is not complete, so it was not kept."
        ));
    }
    if written.audio.len() != unified_tracks.len() {
        return Err(anyhow!(
            "The stitched file has {} audio tracks where {} were expected, so it was not kept.",
            written.audio.len(),
            unified_tracks.len()
        ));
    }
    let shown = written.video.shown();
    if shown.is_empty() {
        return Err(anyhow!(
            "The stitched file has no video frames, so it was not kept."
        ));
    }
    if shown.iter().any(|f| !f.at.is_finite())
        || shown.windows(2).any(|pair| pair[1].at + 0.000_005 < pair[0].at)
    {
        return Err(anyhow!(
            "The stitched file has out-of-order video timestamps, so it was not kept."
        ));
    }
    let tolerance_secs = (expected_secs * 0.05)
        .max(1.5)
        .max(0.5 * req.inputs.len() as f64);
    if (written.ends_at() - expected_secs).abs() > tolerance_secs {
        return Err(anyhow!(
            "The stitched file duration ({:.1}s) did not match the combined clips ({:.1}s), so it was not kept.",
            written.ends_at(),
            expected_secs
        ));
    }

    drive::flush(tmp_output)?;
    if cancel.load(Ordering::Relaxed) {
        return Err(anyhow!("Stitch cancelled."));
    }
    replace_file_with_rollback(tmp_output, &req.output_path)?;

    on_progress(1.0);
    Ok(StitchResult {
        output_path: req.output_path.clone(),
        file_size_bytes,
        duration_ms: ((written.ends_at() * 1000.0).round() as u64).max(1),
        width: out_width,
        height: out_height,
        fps: out_fps,
        codec: out_codec,
        is_hdr: out_is_hdr,
        tracks: unified_tracks,
        tier,
        input_durations_ms: input_durs
            .iter()
            .map(|d| (d * 1000.0).round() as u64)
            .collect(),
        tonemap_cpu_fallback,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(index: u8, name: &str) -> AudioTrackMeta {
        AudioTrackMeta {
            index,
            name: name.into(),
            sample_rate: 48_000,
            channels: 2,
        }
    }

    fn input(
        path: &str,
        width: u32,
        height: u32,
        fps: u32,
        codec: ClipCodec,
        is_hdr: bool,
        tracks: Vec<AudioTrackMeta>,
    ) -> StitchInput {
        StitchInput {
            path: PathBuf::from(path),
            width,
            height,
            fps,
            codec,
            is_hdr,
            max_cll: 1000,
            tracks,
        }
    }

    #[test]
    fn concat_manifest_escapes_windows_paths_and_quotes() {
        assert_eq!(
            concat_manifest_line(Path::new(r"\\?\C:\Users\Waxxy's Clips\a'b.mp4")),
            "file 'C:/Users/Waxxy'\\''s Clips/a'\\''b.mp4'"
        );
        assert_eq!(
            concat_manifest_line(Path::new(r"\\?\UNC\nas\share\game's clip.mp4")),
            "file '//nas/share/game'\\''s clip.mp4'"
        );
        assert_eq!(
            concat_manifest_line(Path::new(r"D:\Clips\clip_1.mp4")),
            "file 'D:/Clips/clip_1.mp4'"
        );
    }

    #[test]
    fn canonical_lane_union_aligns_mic_when_voice_missing() {
        let a = input(
            "a.mp4",
            2560,
            1440,
            60,
            ClipCodec::Av110Bit,
            true,
            vec![track(0, "Game"), track(1, "Discord"), track(2, "Microphone")],
        );
        let b = input(
            "b.mp4",
            2560,
            1440,
            60,
            ClipCodec::Av110Bit,
            true,
            // Extra metadata entry past actual stream_count (2) must not be referenced.
            vec![
                track(0, "desktop"),
                track(1, "My mic"),
                track(2, "Browser"),
            ],
        );

        let (unified, map) = build_unified_lanes(&[a, b], &[3, 2]);
        let names: Vec<&str> = unified.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["Game", "Voice chat", "My microphone"]);
        assert_eq!(map[0], [Some(0), Some(1), Some(2)]);
        assert_eq!(map[1], [Some(0), None, Some(1)]);

        // Duplicate custom/canonical names keep separate slots in natural order.
        let c = input(
            "c.mp4",
            2560,
            1440,
            60,
            ClipCodec::Av110Bit,
            true,
            vec![track(0, "Music"), track(1, "Other"), track(2, "Custom")],
        );
        let d = input(
            "d.mp4",
            2560,
            1440,
            60,
            ClipCodec::Av110Bit,
            true,
            vec![track(0, "Game"), track(1, "Other")],
        );
        let (unified2, map2) = build_unified_lanes(&[c, d], &[3, 2]);
        let names2: Vec<&str> = unified2.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(
            names2,
            ["Game", "All other sound", "All other sound 2", "Custom"]
        );
        assert_eq!(map2[0], [None, Some(0), Some(1), Some(2)]);
        assert_eq!(map2[1], [Some(0), Some(1), None, None]);
    }

    #[test]
    fn lcd_target_selects_lowest_height_fps_and_hdr_intersection() {
        let clips = [
            input("a.mp4", 2560, 1440, 120, ClipCodec::Av110Bit, true, vec![]),
            input("b.mp4", 1921, 1081, 60, ClipCodec::Hevc10Bit, false, vec![]),
            input("c.mp4", 3840, 2160, 60, ClipCodec::Av110Bit, true, vec![]),
        ];
        let target = compute_lcd_target(&clips, true);
        assert_eq!(target.width, 1920);
        assert_eq!(target.height, 1080);
        assert_eq!(target.fps, 60);
        assert!(!target.is_hdr);
        assert_eq!(target.codec, ClipCodec::Av110Bit);
        assert_eq!(target.encoder, "av1_nvenc");

        let all_hdr = [
            input("a.mp4", 2560, 1440, 120, ClipCodec::Av110Bit, true, vec![]),
            input("b.mp4", 1920, 1080, 60, ClipCodec::Hevc10Bit, true, vec![]),
        ];
        let hdr_target = compute_lcd_target(&all_hdr, false);
        assert!(hdr_target.is_hdr);
        assert_eq!(hdr_target.codec, ClipCodec::Hevc10Bit);
        assert_eq!(hdr_target.encoder, "hevc_nvenc");
    }

    #[test]
    fn tier_selection_and_elst_routing() {
        let two_a = input(
            "a.mp4",
            2560,
            1440,
            60,
            ClipCodec::Av110Bit,
            true,
            vec![track(0, "Game"), track(1, "Voice")],
        );
        let two_b = input(
            "b.mp4",
            2560,
            1440,
            60,
            ClipCodec::Av110Bit,
            true,
            vec![track(0, "Game"), track(1, "Voice chat")],
        );
        let codecs = [ClipCodec::Av110Bit, ClipCodec::Av110Bit];

        assert_eq!(
            select_tier(&[two_a.clone(), two_b.clone()], &codecs, false, &[2, 2], true),
            StitchTier::LosslessCopy
        );
        // Non-AAC audio falls back to Tier 2 so video stays lossless.
        assert_eq!(
            select_tier(&[two_a.clone(), two_b.clone()], &codecs, false, &[2, 2], false),
            StitchTier::LosslessVideoAudioPad
        );
        // Edit-list trim forces Tier 3.
        assert_eq!(
            select_tier(&[two_a.clone(), two_b.clone()], &codecs, true, &[2, 2], true),
            StitchTier::ConvertLcd
        );
        // Mismatched audio lanes route to Tier 2.
        let one_c = input(
            "c.mp4",
            2560,
            1440,
            60,
            ClipCodec::Av110Bit,
            true,
            vec![track(0, "Game")],
        );
        assert_eq!(
            select_tier(&[two_a.clone(), one_c], &codecs, false, &[2, 1], true),
            StitchTier::LosslessVideoAudioPad
        );
        // Different video codec routes to Tier 3.
        assert_eq!(
            select_tier(
                &[two_a, two_b],
                &[ClipCodec::Av110Bit, ClipCodec::Hevc10Bit],
                false,
                &[2, 2],
                true
            ),
            StitchTier::ConvertLcd
        );
    }

    #[test]
    fn tier_arg_builders_emit_expected_ffmpeg_flags() {
        let manifest = Path::new("out.concat.txt");
        let out = Path::new("out.mp4");
        let t1 = build_tier1_args(manifest, out).join(" ");
        assert!(t1.contains("-f concat -safe 0 -i out.concat.txt -map 0 -c copy -movflags +faststart out.mp4"), "{t1}");

        let a = input(
            "a.mp4",
            2560,
            1440,
            60,
            ClipCodec::Av110Bit,
            true,
            vec![track(0, "Game"), track(1, "Voice")],
        );
        let b = input(
            "b.mp4",
            1920,
            1080,
            60,
            ClipCodec::Hevc10Bit,
            false,
            vec![track(0, "Game")],
        );
        let (unified, map) = build_unified_lanes(&[a.clone(), b.clone()], &[2, 1]);
        let durs = [3.5, 2.0];

        let t2 = build_tier2_args(manifest, &[a.clone(), b.clone()], &durs, &unified, &map, out).join(" ");
        assert!(t2.contains("-map 0:v:0 -map [aout0] -map [aout1] -c:v copy"), "{t2}");
        assert!(t2.contains("[1:a:1]aresample=48000:async=1:first_pts=0"), "{t2}");
        assert!(t2.contains("anullsrc=r=48000:cl=stereo"), "{t2}");
        assert!(t2.contains("-c:a aac -b:a 192k"), "{t2}");
        assert!(t2.contains("-metadata:s:a:0 title=Game -disposition:a:0 default"), "{t2}");
        assert!(t2.contains("-metadata:s:a:1 title=Voice chat -disposition:a:1 0"), "{t2}");

        let t2_silent = build_tier2_args(manifest, &[a.clone(), b.clone()], &durs, &[], &[vec![], vec![]], out).join(" ");
        assert!(t2_silent.contains("-map 0:v:0 -c:v copy -an -movflags +faststart"), "{t2_silent}");

        let sdr_target = compute_lcd_target(&[a.clone(), b.clone()], true);
        let t3_gpu = build_tier3_args(&[a.clone(), b.clone()], &durs, &unified, &map, sdr_target, true, out).join(" ");
        assert!(t3_gpu.contains("libplacebo=tonemapping=bt.2390"), "{t3_gpu}");
        assert!(t3_gpu.contains("scale=1920:1080:force_original_aspect_ratio=decrease:flags=lanczos,pad=1920:1080:(ow-iw)/2:(oh-ih)/2:color=black,setsar=1,fps=60,format=nv12,setpts=PTS-STARTPTS"), "{t3_gpu}");
        assert!(t3_gpu.contains("-c:v av1_nvenc -preset p5 -cq 24"), "{t3_gpu}");
        assert!(t3_gpu.contains("-g 180"), "{t3_gpu}");
        assert!(t3_gpu.contains("-color_primaries bt709"), "{t3_gpu}");

        let t3_cpu = build_tier3_args(&[a.clone(), b.clone()], &durs, &unified, &map, sdr_target, false, out).join(" ");
        assert!(t3_cpu.contains("zscale=t=linear:npl=203.0"), "{t3_cpu}");

        let mut b_hdr = b;
        b_hdr.is_hdr = true;
        let hdr_target = compute_lcd_target(&[a.clone(), b_hdr.clone()], false);
        let t3_hdr = build_tier3_args(&[a, b_hdr], &durs, &unified, &map, hdr_target, false, out).join(" ");
        assert!(t3_hdr.contains("setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc:range=tv,format=p010le"), "{t3_hdr}");
        assert!(t3_hdr.contains("-c:v hevc_nvenc"), "{t3_hdr}");
        assert!(t3_hdr.contains("-tag:v hvc1 -profile:v main10"), "{t3_hdr}");
        assert!(t3_hdr.contains("-color_primaries bt2020"), "{t3_hdr}");
    }

    #[test]
    fn real_ffmpeg_stitch_tier1_tier2_and_tier3_guard() {
        let Ok(ffmpeg_bin) = ffmpeg::resolve_ffmpeg_binary(None) else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("lumaclip_stitch_it_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let make = |name: &str, size: &str, audio_tracks: usize| -> Option<PathBuf> {
            let out = dir.join(name);
            let mut cmd = std::process::Command::new(&ffmpeg_bin);
            cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i"])
                .arg(format!("color=c=blue:size={size}:rate=30:duration=1"));
            for idx in 0..audio_tracks {
                let freq = 440 + idx * 220;
                cmd.args(["-f", "lavfi", "-i"])
                    .arg(format!("sine=frequency={freq}:sample_rate=48000:duration=1"));
            }
            cmd.args(["-map", "0:v"]);
            for idx in 1..=audio_tracks {
                cmd.args(["-map", &format!("{idx}:a")]);
            }
            cmd.args(["-c:v", "mpeg4", "-q:v", "5", "-c:a", "aac", "-ac", "2", "-ar", "48000"])
                .arg(&out);
            matches!(cmd.status(), Ok(s) if s.success()).then_some(out)
        };

        let (Some(a), Some(b), Some(c_one_track), Some(d_small)) = (
            make("a.mp4", "320x180", 2),
            make("b.mp4", "320x180", 2),
            make("c.mp4", "320x180", 1),
            make("d.mp4", "160x90", 2),
        ) else {
            eprintln!("skipping: could not synthesize test clips with this ffmpeg build");
            let _ = std::fs::remove_dir_all(&dir);
            return;
        };

        let cancel = AtomicBool::new(false);
        let tracks2 = vec![track(0, "Game"), track(1, "Voice")];
        let tracks1 = vec![track(0, "Game")];

        // Tier 1: matching clips copy cleanly.
        let t1_out = dir.join("tier1.mp4");
        let t1_req = StitchRequest {
            inputs: vec![
                StitchInput { path: a.clone(), width: 320, height: 180, fps: 30, codec: ClipCodec::H264, is_hdr: false, max_cll: 0, tracks: tracks2.clone() },
                StitchInput { path: b, width: 320, height: 180, fps: 30, codec: ClipCodec::H264, is_hdr: false, max_cll: 0, tracks: tracks2.clone() },
            ],
            output_path: t1_out.clone(),
            allow_convert: false,
            supports_av1_hw: false,
            ffmpeg_override: None,
        };
        let t1_res = run_stitch_cancellable(&t1_req, &cancel, |_| {}).unwrap();
        assert_eq!(t1_res.tier, StitchTier::LosslessCopy);
        assert_eq!(t1_res.tracks.len(), 2);
        let t1_idx = Mp4Index::read(&t1_out).unwrap();
        assert_eq!(t1_idx.audio.len(), 2);
        assert!((t1_idx.ends_at() - 2.0).abs() < 0.35, "{}", t1_idx.ends_at());

        // Tier 2: audio-only mismatch keeps video lossless and pads missing lane.
        let t2_out = dir.join("tier2.mp4");
        let t2_req = StitchRequest {
            inputs: vec![
                StitchInput { path: a.clone(), width: 320, height: 180, fps: 30, codec: ClipCodec::H264, is_hdr: false, max_cll: 0, tracks: tracks2.clone() },
                StitchInput { path: c_one_track, width: 320, height: 180, fps: 30, codec: ClipCodec::H264, is_hdr: false, max_cll: 0, tracks: tracks1 },
            ],
            output_path: t2_out.clone(),
            allow_convert: false,
            supports_av1_hw: false,
            ffmpeg_override: None,
        };
        let t2_res = run_stitch_cancellable(&t2_req, &cancel, |_| {}).unwrap();
        assert_eq!(t2_res.tier, StitchTier::LosslessVideoAudioPad);
        assert_eq!(t2_res.tracks.len(), 2);
        let t2_idx = Mp4Index::read(&t2_out).unwrap();
        assert_eq!(t2_idx.audio.len(), 2);
        assert!((t2_idx.ends_at() - 2.0).abs() < 0.35, "{}", t2_idx.ends_at());

        // Tier 3 refused without allow_convert.
        let t3_out = dir.join("tier3.mp4");
        let t3_req = StitchRequest {
            inputs: vec![
                StitchInput { path: a, width: 320, height: 180, fps: 30, codec: ClipCodec::H264, is_hdr: false, max_cll: 0, tracks: tracks2.clone() },
                StitchInput { path: d_small, width: 160, height: 90, fps: 30, codec: ClipCodec::H264, is_hdr: false, max_cll: 0, tracks: tracks2 },
            ],
            output_path: t3_out.clone(),
            allow_convert: false,
            supports_av1_hw: false,
            ffmpeg_override: None,
        };
        let err = run_stitch_cancellable(&t3_req, &cancel, |_| {}).unwrap_err();
        assert!(err.to_string().contains("different video formats"), "{err:#}");
        assert!(!t3_out.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn bench_input(path: &Path) -> StitchInput {
        // As `cut_tests::Bench` makes its clips.
        input(&path.to_string_lossy(), 256, 144, 60, ClipCodec::H264, false, vec![track(0, "Game"), track(1, "Voice")])
    }

    /// A clip that was trimmed without re-encoding has the same format as the others, and
    /// still cannot be copied into a stitch: that is known before the job, so that the dialog
    /// can ask, and the job refuses it without the user's word.
    #[test]
    fn a_trim_without_reencoding_is_told_before_the_job_and_refused_without_convert() {
        let Some(bench) = crate::cut_tests::Bench::new("stitch_trim") else { return };
        let whole = bench.clip("whole.mp4", 6, 2, "");
        let source = bench.clip("source.mp4", 8, 2, "");
        let trim = crate::run_export(&bench.request(&source, "trim.mp4", (4_000, 7_000), 2), |_| {}).unwrap();
        assert!(trim.video_stream_copied && trim.hidden_lead_ms > 500, "{}", trim.hidden_lead_ms);

        assert!(!needs_convert_to_stitch(&whole).unwrap());
        assert!(needs_convert_to_stitch(&trim.output_path).unwrap());
        assert!(needs_convert_to_stitch(&bench.path("missing.mp4")).is_err());

        let request = StitchRequest {
            inputs: vec![bench_input(&whole), bench_input(&trim.output_path)],
            output_path: bench.path("stitched.mp4"),
            allow_convert: false,
            supports_av1_hw: false,
            ffmpeg_override: Some(bench.ffmpeg.clone()),
        };
        let err = run_stitch_cancellable(&request, &AtomicBool::new(false), |_| {}).unwrap_err();
        assert!(err.to_string().contains("previously trimmed losslessly"), "{err:#}");
        assert!(!request.output_path.exists());
    }

    /// The same two clips with the user's word: one pass through the card's encoder, and the
    /// trim plays from its own first picture.
    #[test]
    #[ignore = "uses the graphics card's encoder"]
    fn a_trim_without_reencoding_is_joined_by_converting() {
        let Some(bench) = crate::cut_tests::Bench::new("stitch_trim_convert") else { return };
        let whole = bench.clip("whole.mp4", 6, 2, "");
        let source = bench.clip("source.mp4", 8, 2, "");
        let trim = crate::run_export(&bench.request(&source, "trim.mp4", (4_000, 7_000), 2), |_| {}).unwrap();
        let request = StitchRequest {
            inputs: vec![bench_input(&whole), bench_input(&trim.output_path)],
            output_path: bench.path("stitched.mp4"),
            allow_convert: true,
            supports_av1_hw: false,
            ffmpeg_override: Some(bench.ffmpeg.clone()),
        };
        let done = run_stitch_cancellable(&request, &AtomicBool::new(false), |_| {}).unwrap();
        assert_eq!(done.tier, StitchTier::ConvertLcd);
        assert_eq!(done.input_durations_ms, [6_000, 3_000]);
        assert!((8_900..=9_100).contains(&done.duration_ms), "{}", done.duration_ms);
        let written = Mp4Index::read(&request.output_path).unwrap();
        assert_eq!(written.audio.len(), 2);
        assert!(!hides_footage(&written));
        // 360 pictures of the whole clip, then the trim from picture 240 of its source on.
        let pictures = bench.pictures(&request.output_path);
        assert_eq!(pictures.len(), 540, "{}", pictures.len());
        assert_eq!((pictures[0], pictures[359], pictures[360], pictures[539]), (0, 359, 240, 419));
    }
}
