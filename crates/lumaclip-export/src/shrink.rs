//! Shrinking a recording: the whole clip encoded again into a smaller file with the same
//! length, picture size, frame timing, bit depth, colour and sound.
//!
//! Neither of NVENC's one-pass rate controls can promise a size on its own. Measured:
//! - a quality level alone (`-cq`) follows the picture, not the file it came from: a busy
//!   1440p120 recording came out three times its own size at the level LumaClip saves
//!   edits with;
//! - an average bitrate alone (`-b:v`) cannot borrow from calm footage that comes later: a
//!   clip that opens busy and then goes quiet had its opening held to a seventh of the
//!   source's bitrate, and ended at a fifth of the size that was asked for.
//!
//! So a shrink encodes at a quality level under a ceiling taken from the busiest second of
//! the source, looks at the size that came out, and encodes again with the level or the
//! ceiling moved, at most [`MAX_ENCODES`] times. Whatever comes out is checked against the
//! recording (frames, length, sound) before it is handed over, because the caller replaces
//! the only copy of the recording with it.

use crate::ffmpeg;
use crate::mp4_index::{Frame, Mp4Index};
use crate::{drive, frame_rate, Route, GOP_SECS, PART_UNREADABLE};
use anyhow::{anyhow, Context, Result};
use lumaclip_core::ClipCodec;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// How much smaller the file should become.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShrinkStrength {
    /// About 30 % smaller.
    Light,
    /// About half the size.
    Strong,
}

impl ShrinkStrength {
    /// The size to aim for, as a share of the file as it is.
    pub fn size_share(self) -> f64 {
        match self {
            ShrinkStrength::Light => 0.7,
            ShrinkStrength::Strong => 0.5,
        }
    }

    /// The quality level of the first encode. Only a starting point: the recorder's presets
    /// are 20, 26 and 30 and its custom level runs from 12 to 40, and which one made this
    /// file is not known.
    fn first_cq(self) -> u32 {
        match self {
            ShrinkStrength::Light => 29,
            ShrinkStrength::Strong => 32,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ShrinkRequest {
    pub input_path: PathBuf,
    /// Where the smaller file goes. Only written when [`ShrinkResult::written`] is `true`,
    /// and nothing may be there yet.
    pub output_path: PathBuf,
    pub strength: ShrinkStrength,
    pub src_is_hdr: bool,
    pub src_fps: u32,
    pub supports_av1_hw: bool,
    pub ffmpeg_override: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ShrinkResult {
    /// `false`: there was nothing worth replacing the recording with, and
    /// [`ShrinkRequest::output_path`] does not exist. [`Self::note`] says why.
    pub written: bool,
    pub note: Option<String>,
    /// Size of the recording as it was.
    pub source_bytes: u64,
    /// Size of the smaller file (of the recording, when nothing was written).
    pub file_size_bytes: u64,
    pub duration_ms: u64,
    /// The encoder of the smaller file, e.g. `hevc_nvenc`.
    pub video_encoder: String,
    /// How many times the clip was encoded.
    pub encodes: u32,
}

/// At most this many encodes of one clip. Most clips take one or two.
const MAX_ENCODES: usize = 4;
/// A result this far above or below the size asked for is taken as it is.
const ACCEPT_OVER: f64 = 1.05;
const ACCEPT_UNDER: f64 = 0.85;
/// What a further encode aims for: a little under, since the ceiling is not exact.
const AIM: f64 = 0.97;
/// An encode above the size asked for can still be the one to keep, up to this far above.
const KEEP_OVER: f64 = 1.15;
/// A copy below this share of the size asked for has lost much more picture than was
/// chosen; the recording is left alone instead.
const LEAVE_ALONE_UNDER: f64 = 0.7;
/// A file that is not at least this much smaller is not worth the loss of a generation.
const MIN_SAVING: f64 = 0.10;
/// The finest and coarsest quality levels tried. The finest is finer than any preset of the
/// recorder: a recording made at level 20 needs about 19 to come out 30 % smaller.
const CQ_MIN: u32 = 14;
const CQ_MAX: u32 = 51;
/// Quality steps that halve the size, until two encodes of the clip itself say otherwise.
/// Measured: 6 to 9 for AV1, 3 to 6 for HEVC, depending on the footage.
const CQ_STEPS_PER_HALVING: f64 = 5.0;
/// An encode whose average bitrate is this close to its ceiling was held back by the
/// ceiling, not by the quality level.
const CEILING_BOUND_SHARE: f64 = 0.85;
/// Below this average video bitrate there is nothing left to take.
const MIN_TARGET_KBPS: f64 = 400.0;

/// Frames of the copy may be this far from where the recording has them, once both are
/// counted from their first frame (a copy may start a few milliseconds earlier or later as
/// a whole; that moves the sound with it).
const MAX_FRAME_SHIFT_SECS: f64 = 0.001;
/// Sound and picture may end up this much further apart or closer together.
const MAX_SYNC_DRIFT_SECS: f64 = 0.005;

/// Whether `copy` shows its frames when `source` does. Both in the order they are shown.
fn same_frame_times(source: &[Frame], copy: &[Frame]) -> bool {
    let (Some(source_first), Some(copy_first)) = (source.first(), copy.first()) else {
        return source.is_empty() && copy.is_empty();
    };
    source.len() == copy.len()
        && source.iter().zip(copy).all(|(s, c)| {
            ((c.at - copy_first.at) - (s.at - source_first.at)).abs() <= MAX_FRAME_SHIFT_SECS
        })
}

fn bytes_of(frames: &[Frame]) -> u64 {
    frames.iter().map(|frame| frame.bytes as u64).sum()
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Attempt {
    cq: u32,
    maxrate_kbps: u32,
    video_bytes: u64,
}

impl Attempt {
    fn kbps(&self, duration_secs: f64) -> f64 {
        self.video_bytes as f64 * 8.0 / duration_secs.max(0.1) / 1000.0
    }
}

/// The quality level and ceiling of the next encode, or `None` when the last one is close
/// enough, nothing is left to try, or [`MAX_ENCODES`] have been made.
fn next_attempt(
    attempts: &[Attempt],
    target_video_bytes: u64,
    duration_secs: f64,
) -> Option<(u32, u32)> {
    let last = *attempts.last()?;
    let first_ceiling = attempts[0].maxrate_kbps;
    let target = target_video_bytes.max(1) as f64;
    let ratio = last.video_bytes as f64 / target;
    if attempts.len() >= MAX_ENCODES || (ACCEPT_UNDER..=ACCEPT_OVER).contains(&ratio) {
        return None;
    }
    let ceiling_bound = last.kbps(duration_secs) >= CEILING_BOUND_SHARE * last.maxrate_kbps as f64;
    let rescaled_ceiling = (last.maxrate_kbps as f64 / ratio * AIM).round().max(300.0) as u32;

    let next = if ceiling_bound && ratio > ACCEPT_OVER {
        // The quality level asked for more than the ceiling allowed throughout: the ceiling
        // decides the size, so that is what moves.
        (last.cq, rescaled_ceiling)
    } else if ceiling_bound {
        // Too small because of a ceiling that an earlier step lowered too far. The first
        // ceiling is the source's busiest second, and is never exceeded.
        (last.cq, rescaled_ceiling.min(first_ceiling))
    } else {
        // Under this ceiling, the nearest encode above the size asked for and the nearest
        // below it, if both have been made: the level to try lies between them.
        let same_ceiling = || attempts.iter().filter(|a| a.maxrate_kbps == last.maxrate_kbps);
        let ratio_of = |a: &Attempt| a.video_bytes.max(1) as f64 / target;
        let over = same_ceiling().filter(|a| ratio_of(a) > ACCEPT_OVER).max_by_key(|a| a.cq);
        let under = same_ceiling().filter(|a| ratio_of(a) < ACCEPT_UNDER).min_by_key(|a| a.cq);
        let cq = match (over, under) {
            (Some(over), Some(under)) if under.cq > over.cq => {
                if under.cq - over.cq < 2 {
                    return None;
                }
                // Size falls by a steady factor per level, near enough: a straight line
                // between the two on a logarithmic scale.
                let share = (ratio_of(over) / AIM).ln() / (ratio_of(over) / ratio_of(under)).ln();
                let between = over.cq as f64 + (under.cq - over.cq) as f64 * share;
                (between.round() as u32).clamp(over.cq + 1, under.cq - 1)
            }
            _ => {
                let wanted = CQ_STEPS_PER_HALVING * (ratio / AIM).log2();
                let step = if ratio > ACCEPT_OVER {
                    wanted.round().clamp(1.0, 12.0)
                } else {
                    wanted.round().clamp(-12.0, -1.0)
                } as i64;
                (last.cq as i64 + step).clamp(CQ_MIN as i64, CQ_MAX as i64) as u32
            }
        };
        (cq, last.maxrate_kbps)
    };
    (!attempts.iter().any(|a| (a.cq, a.maxrate_kbps) == next)).then_some(next)
}

/// Which encode to keep: the one nearest the size asked for, counting twice the size and
/// half the size as equally far, among those not more than [`KEEP_OVER`] above it; or else
/// the smallest. (Not "the largest that fits": that kept a file a fifth of the size asked
/// for when the next encode came out 7 % over.)
fn best_attempt(attempts: &[Attempt], target_video_bytes: u64) -> Option<usize> {
    let target = target_video_bytes.max(1) as f64;
    let distance = |a: &Attempt| (a.video_bytes.max(1) as f64 / target).ln().abs();
    let near = attempts
        .iter()
        .enumerate()
        .filter(|(_, a)| a.video_bytes as f64 <= target * KEEP_OVER)
        .min_by(|(_, a), (_, b)| distance(a).total_cmp(&distance(b)));
    near.or_else(|| attempts.iter().enumerate().min_by_key(|(_, a)| a.video_bytes))
        .map(|(index, _)| index)
}

/// Bits per sample of a picture format a shrink can write back as it is (4:2:0, 8 or 10
/// bit), or `None` for anything else, which NVENC would have to convert.
fn bit_depth_kept(pix_fmt: &str) -> Option<u32> {
    match pix_fmt {
        "yuv420p" | "yuvj420p" | "nv12" => Some(8),
        "yuv420p10le" | "p010le" => Some(10),
        _ => None,
    }
}

/// The encoder for a shrunk copy: the codec the recording already has, so that it plays
/// wherever it played before. AV1 without an AV1 encoder in this GPU, and 10-bit H.264
/// (which NVENC cannot write), become HEVC.
fn shrink_encoder(src_codec: Option<ClipCodec>, ten_bit: bool, supports_av1_hw: bool) -> &'static str {
    match src_codec {
        Some(ClipCodec::Av110Bit) if supports_av1_hw => "av1_nvenc",
        Some(ClipCodec::H264) if !ten_bit => "h264_nvenc",
        _ => "hevc_nvenc",
    }
}

#[allow(clippy::too_many_arguments)]
fn build_shrink_args(
    input: &Path,
    output: &Path,
    encoder: &str,
    ten_bit: bool,
    hdr: bool,
    src_fps: u32,
    cq: u32,
    maxrate_kbps: u32,
) -> Vec<String> {
    let maxrate = format!("{maxrate_kbps}k");
    // With `-xerror` a part that cannot be read or decoded is an error, and not passed over:
    // the copy takes the place of the recording.
    let mut args: Vec<String> = [
        "-y", "-hide_banner", "-loglevel", "error", "-progress", "pipe:1", "-xerror", "-i",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    args.push(input.to_string_lossy().into_owned());
    // Every sound stream is carried over as it is: only the picture is encoded again.
    for arg in ["-map", "0:v:0", "-map", "0:a?", "-map_metadata", "0", "-c:a", "copy"] {
        args.push(arg.into());
    }
    // Frames keep the times they were captured at: nothing is dropped or repeated to fit a
    // constant rate, and the times are not rounded to the frame rate's grid (a recording at
    // 165 fps, or one with a late frame, is not on it; measured, the default moved frames by
    // up to 2 ms). So the encoder cannot be told another frame rate than FFmpeg's guess, and
    // the ceiling has to make up for that, see `frame_rate::ceiling_factor`.
    for arg in ["-fps_mode", "passthrough", "-enc_time_base", "demux"] {
        args.push(arg.into());
    }
    if hdr {
        // An HDR recording is PQ in BT.2020, and the copy has to say so or it plays washed
        // out. Newer FFmpeg takes the colour of the output from the frames and not from the
        // `-color_*` options (measured with FFmpeg 9: of the three, only `-colorspace` was
        // still honoured), so the frames are labelled too.
        args.extend([
            "-vf".into(),
            "setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc:range=tv".into(),
        ]);
    }
    args.extend(["-pix_fmt".into(), if ten_bit { "p010le" } else { "nv12" }.into()]);
    args.extend(["-c:v".into(), encoder.into()]);
    for arg in ["-preset", "p5", "-cq"] {
        args.push(arg.into());
    }
    args.push(cq.to_string());
    for arg in ["-rc", "vbr", "-b:v", "0", "-maxrate"] {
        args.push(arg.into());
    }
    args.push(maxrate.clone());
    args.extend(["-bufsize".into(), maxrate]);
    for arg in ["-rc-lookahead", "0", "-spatial-aq", "0", "-temporal-aq", "0", "-g"] {
        args.push(arg.into());
    }
    args.push((src_fps.clamp(24, 240) * GOP_SECS).to_string());
    if encoder == "hevc_nvenc" {
        // The recorder writes HEVC as `hvc1`, which Apple's players need; FFmpeg's own
        // default is `hev1`.
        args.extend(["-tag:v".into(), "hvc1".into()]);
        if ten_bit {
            args.extend(["-profile:v".into(), "main10".into()]);
        }
    }
    if hdr {
        for arg in [
            "-color_primaries", "bt2020", "-color_trc", "smpte2084", "-colorspace", "bt2020nc",
            "-color_range", "tv",
        ] {
            args.push(arg.into());
        }
    }
    // A recording that is not HDR keeps whatever colour its own frames say.
    for arg in ["-movflags", "+faststart"] {
        args.push(arg.into());
    }
    args.push(output.to_string_lossy().into_owned());
    args
}

fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
}

/// Encodes `req.input_path` into a smaller file at `req.output_path`.
///
/// `Ok` with [`ShrinkResult::written`] `false` means the recording is better left alone
/// (already small, mostly sound, or no encode came out meaningfully smaller). An error means
/// the shrink could not be done or its result could not be trusted. Either way nothing is
/// left behind and the input is never touched.
pub fn run_shrink_cancellable<F>(
    req: &ShrinkRequest,
    cancel: &AtomicBool,
    on_progress: F,
) -> Result<ShrinkResult>
where
    F: FnMut(f32),
{
    let mut temp_files: Vec<PathBuf> = Vec::new();
    let result = shrink(req, cancel, on_progress, &mut temp_files);
    // The file that was kept has been moved to its place by now; everything else goes.
    for temp in &temp_files {
        drive::remove(temp);
    }
    result
}

fn shrink<F>(
    req: &ShrinkRequest,
    cancel: &AtomicBool,
    mut on_progress: F,
    temp_files: &mut Vec<PathBuf>,
) -> Result<ShrinkResult>
where
    F: FnMut(f32),
{
    let ffmpeg_bin = ffmpeg::resolve_ffmpeg_binary(req.ffmpeg_override.as_deref())?;
    let input = req.input_path.as_path();
    let unreadable = || anyhow!("Could not read {} to shrink it", input.display());

    let source_bytes = std::fs::metadata(input)
        .with_context(|| format!("Recording missing: {}", input.display()))?
        .len();
    let source = Mp4Index::read(input).map_err(|err| {
        tracing::warn!("shrink: {err:#}");
        unreadable()
    })?;
    let duration_secs = source.ends_at();
    let duration_ms = (duration_secs * 1000.0).round() as u64;
    let src_video_bytes = bytes_of(source.video.shown());
    let (src_width, src_height, src_pix_fmt) =
        ffmpeg::probe_video_shape(&ffmpeg_bin, input).ok_or_else(unreadable)?;
    if duration_ms == 0 || src_video_bytes == 0 {
        return Err(unreadable());
    }
    if source.bytes_needed > source_bytes {
        return Err(anyhow!(PART_UNREADABLE));
    }
    let peak_kbps =
        source.video.busiest_second_kbps(&[(0.0, duration_secs)]).ok_or_else(unreadable)?;

    let src_bits = bit_depth_kept(&src_pix_fmt);
    let ten_bit = src_bits == Some(10);
    let encoder = shrink_encoder(source.video.codec(), ten_bit, req.supports_av1_hw);
    let left_alone = |note: String| ShrinkResult {
        written: false,
        note: Some(note),
        source_bytes,
        file_size_bytes: source_bytes,
        duration_ms,
        video_encoder: encoder.to_string(),
        encodes: 0,
    };

    // What a trim has hidden before its start is not encoded again. It goes, and does not
    // count: the footage that is left gives up the same share as in any other clip.
    let kept_bytes = source_bytes.saturating_sub(source.video.hidden_bytes());
    // Sound and the container are carried over as they are, so the picture has to give up
    // all of what the file is to lose.
    let share = req.strength.size_share();
    let other_bytes = kept_bytes.saturating_sub(src_video_bytes);
    let target_video_bytes = (share * kept_bytes as f64 - other_bytes as f64)
        .max(0.3 * src_video_bytes as f64) as u64;
    let target_kbps = target_video_bytes as f64 * 8.0 / duration_secs.max(0.1) / 1000.0;
    // Nothing a recording of LumaClip's own has, but a file from elsewhere might: what a
    // shrink cannot carry over is a reason to leave the file alone, not to drop it quietly.
    if src_bits.is_none() || (req.src_is_hdr && !ten_bit) {
        return Ok(left_alone(format!(
            "This clip's picture format ({src_pix_fmt}) is not one a shrink can keep. The recording was not changed."
        )));
    }
    if source.other_tracks != 0 {
        return Ok(left_alone(
            "This file holds more than one picture track, or subtitles, which a shrink would drop. The recording was not changed.".into(),
        ));
    }
    if (src_video_bytes as f64) < 0.5 * kept_bytes as f64 {
        return Ok(left_alone(
            "The picture is less than half of this file, and the picture is all a shrink makes smaller. The recording was not changed.".into(),
        ));
    }
    if target_kbps < MIN_TARGET_KBPS {
        return Ok(left_alone(
            "This clip is already very small; shrinking it further would not leave a watchable picture. The recording was not changed.".into(),
        ));
    }

    // The busiest second may spend its share of what it spent in the source, less what an
    // encode is known to spend above its ceiling (see `source_matched_maxrate_kbps`).
    let first_ceiling = (share * peak_kbps as f64 * duration_secs
        / (duration_secs + crate::NVENC_OPENING_BURST_SECS)
        * 0.95)
        .round()
        .max(300.0) as u32;

    let ceiling_factor = frame_rate::ceiling_factor(&source.video, Some(req.src_fps));

    let unreadable_copy =
        || anyhow!("Could not read the shrunk copy back; the recording was not changed");
    let mut route = Route { card_decodes: true, card_tonemaps: false };
    let mut attempts: Vec<Attempt> = Vec::new();
    let mut files: Vec<(PathBuf, Mp4Index)> = Vec::new();
    let mut next = Some((req.strength.first_cq(), first_ceiling));
    while let Some((cq, maxrate_kbps)) = next {
        let index = attempts.len();
        let file = req.output_path.with_extension(format!("try{}.mp4", index + 1));
        temp_files.push(file.clone());
        let args = build_shrink_args(
            input,
            &file,
            encoder,
            ten_bit,
            req.src_is_hdr,
            req.src_fps,
            cq,
            (maxrate_kbps as f64 * ceiling_factor).round() as u32,
        );
        // One bar for up to four encodes: each takes a smaller part of what is left, so it
        // never runs backwards and does not sit at the end when one encode was enough.
        let (from, to) = match index {
            0 => (0.0, 0.55),
            1 => (0.55, 0.8),
            2 => (0.8, 0.92),
            _ => (0.92, 0.99),
        };
        loop {
            let mut limited = route.options();
            limited.extend(args.iter().cloned());
            let Err(err) = ffmpeg::run_ffmpeg_with_progress_cancellable(
                &ffmpeg_bin,
                &limited,
                duration_secs,
                cancel,
                &mut |fraction: f32| on_progress(from + (to - from) * fraction.clamp(0.0, 1.0)),
            ) else {
                break;
            };
            if cancel.load(Ordering::Relaxed) {
                return Err(err);
            }
            let said = format!("{err:#}");
            tracing::warn!("Shrinking with {route:?} failed: {said}");
            route = match route.after(&said) {
                Some(next) => next,
                None => return Err(route.known_failure(&said).map_or(err, |why| anyhow!(why))),
            };
        }
        let copy = Mp4Index::read(&file).map_err(|err| {
            tracing::warn!("shrink: {err:#}");
            unreadable_copy()
        })?;
        let video_bytes = bytes_of(copy.video.shown());
        // Every frame of the recording has to be there, at the time it had.
        let (frames, src_frames) = (copy.video.shown(), source.video.shown());
        if frames.len() != src_frames.len() {
            return Err(anyhow!(
                "The shrunk copy has {} frames where the recording has {}; the recording was not changed",
                frames.len(),
                src_frames.len()
            ));
        }
        if !same_frame_times(src_frames, frames) {
            return Err(anyhow!(
                "The shrunk copy does not show its frames at the times the recording does; the recording was not changed"
            ));
        }
        attempts.push(Attempt { cq, maxrate_kbps, video_bytes });
        files.push((file, copy));
        tracing::info!(
            "shrink: encode {} with {encoder} at cq {cq}, ceiling {maxrate_kbps} kbit/s: {video_bytes} bytes of video (asked for {target_video_bytes})",
            index + 1
        );
        // Only the best so far is kept on disk.
        let best = best_attempt(&attempts, target_video_bytes).unwrap_or(index);
        for (other, (path, _)) in files.iter().enumerate() {
            if other != best {
                drive::remove(path);
            }
        }
        next = next_attempt(&attempts, target_video_bytes, duration_secs);
    }

    let best = best_attempt(&attempts, target_video_bytes)
        .ok_or_else(|| anyhow!("Nothing was encoded"))?;
    let (best_file, copy) = &files[best];
    let file_size_bytes = std::fs::metadata(best_file)
        .with_context(|| format!("Shrunk copy missing: {}", best_file.display()))?
        .len();
    let encodes = attempts.len() as u32;
    let asked_for = (share * kept_bytes as f64) as u64;
    if (file_size_bytes as f64) < LEAVE_ALONE_UNDER * asked_for as f64 {
        let mut kept = left_alone(format!(
            "The nearest LumaClip could get to {} was {}, which takes much more out of the picture than was asked for. The recording was not changed.",
            megabytes(asked_for),
            megabytes(file_size_bytes)
        ));
        kept.encodes = encodes;
        return Ok(kept);
    }
    if file_size_bytes as f64 > (1.0 - MIN_SAVING) * source_bytes as f64 {
        let mut kept = left_alone(format!(
            "Shrinking would only take this clip from {} to {}, which is not worth the loss in picture quality. The recording was not changed.",
            megabytes(source_bytes),
            megabytes(file_size_bytes)
        ));
        kept.encodes = encodes;
        return Ok(kept);
    }

    // The caller replaces the recording with this file, so it is checked first.
    if copy.bytes_needed > file_size_bytes {
        return Err(unreadable_copy());
    }
    let out_duration_ms = (copy.ends_at() * 1000.0).round() as u64;
    if out_duration_ms.abs_diff(duration_ms) > 150 {
        return Err(anyhow!(
            "The shrunk copy is {out_duration_ms} ms long where the recording is {duration_ms} ms; the recording was not changed"
        ));
    }
    if copy.audio.len() != source.audio.len() {
        return Err(anyhow!(
            "The shrunk copy does not have the recording's {} sound track(s); the recording was not changed",
            source.audio.len()
        ));
    }
    let (out_width, out_height, out_pix_fmt) =
        ffmpeg::probe_video_shape(&ffmpeg_bin, best_file).ok_or_else(unreadable_copy)?;
    if (out_width, out_height) != (src_width, src_height) || bit_depth_kept(&out_pix_fmt) != src_bits {
        return Err(anyhow!(
            "The shrunk copy is {out_width}x{out_height} {out_pix_fmt} where the recording is {src_width}x{src_height} {src_pix_fmt}; the recording was not changed"
        ));
    }
    // Picture and sound have to be as far apart as they were, or lips and gunshots drift.
    let apart = |index: &Mp4Index, lane: usize| {
        index.video.starts_at() - index.audio[lane].starts_at()
    };
    for lane in 0..source.audio.len() {
        let drift = apart(copy, lane) - apart(&source, lane);
        if drift.abs() > MAX_SYNC_DRIFT_SECS {
            return Err(anyhow!(
                "The shrunk copy's sound is {:.0} ms out of step with its picture; the recording was not changed",
                drift * 1000.0
            ));
        }
    }
    drive::flush(best_file)?;
    // The checks above take a moment, and the caller is about to replace the recording: a
    // cancel that arrived since the last encode still counts.
    if cancel.load(Ordering::Relaxed) {
        return Err(anyhow!("Export cancelled"));
    }
    if req.output_path.exists() {
        return Err(anyhow!("{} is in the way", req.output_path.display()));
    }
    drive::rename(best_file, &req.output_path).map_err(drive::not_finished)?;
    on_progress(1.0);

    let off_by = file_size_bytes as f64 / asked_for.max(1) as f64;
    let note = (!(0.9..=1.1).contains(&off_by)).then(|| {
        format!(
            "It came out at {} where about {} was asked for: the nearest of {encodes} tries.",
            megabytes(file_size_bytes),
            megabytes(asked_for)
        )
    });
    Ok(ShrinkResult {
        written: true,
        note,
        source_bytes,
        file_size_bytes,
        duration_ms: out_duration_ms,
        video_encoder: encoder.to_string(),
        encodes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shrink_command_keeps_sound_timing_and_colour() {
        let args = build_shrink_args(
            Path::new("in.mp4"),
            Path::new("out.mp4"),
            "hevc_nvenc",
            true,
            true,
            120,
            29,
            9000,
        );
        let expected: Vec<String> = [
            "-y", "-hide_banner", "-loglevel", "error", "-progress", "pipe:1", "-xerror", "-i", "in.mp4",
            "-map", "0:v:0", "-map", "0:a?", "-map_metadata", "0", "-c:a", "copy",
            "-fps_mode", "passthrough", "-enc_time_base", "demux",
            "-vf", "setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc:range=tv",
            "-pix_fmt", "p010le",
            "-c:v", "hevc_nvenc", "-preset", "p5", "-cq", "29", "-rc", "vbr", "-b:v", "0",
            "-maxrate", "9000k", "-bufsize", "9000k",
            "-rc-lookahead", "0", "-spatial-aq", "0", "-temporal-aq", "0", "-g", "360",
            "-tag:v", "hvc1", "-profile:v", "main10",
            "-color_primaries", "bt2020", "-color_trc", "smpte2084", "-colorspace", "bt2020nc",
            "-color_range", "tv", "-movflags", "+faststart", "out.mp4",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(args, expected);

        let sdr = build_shrink_args(
            Path::new("in.mp4"),
            Path::new("out.mp4"),
            "av1_nvenc",
            false,
            false,
            60,
            32,
            4000,
        )
        .join(" ");
        assert!(sdr.contains("-pix_fmt nv12 -c:v av1_nvenc"));
        assert!(sdr.contains("-g 180"));
        assert!(!sdr.contains("main10") && !sdr.contains("color") && !sdr.contains("-vf"));
        assert!(!sdr.contains("hvc1"));
        let hevc_8bit =
            build_shrink_args(Path::new("i"), Path::new("o"), "hevc_nvenc", false, false, 60, 30, 4000)
                .join(" ");
        assert!(hevc_8bit.contains("-tag:v hvc1") && !hevc_8bit.contains("main10"));
    }

    #[test]
    fn a_shrunk_copy_keeps_the_codec_of_the_recording_where_the_gpu_can_write_it() {
        use ClipCodec::{Av110Bit, Hevc10Bit, H264};
        assert_eq!(shrink_encoder(Some(Hevc10Bit), true, true), "hevc_nvenc");
        assert_eq!(shrink_encoder(Some(Av110Bit), true, true), "av1_nvenc");
        assert_eq!(shrink_encoder(Some(Av110Bit), true, false), "hevc_nvenc");
        assert_eq!(shrink_encoder(Some(H264), false, true), "h264_nvenc");
        assert_eq!(shrink_encoder(Some(H264), true, true), "hevc_nvenc");
        assert_eq!(shrink_encoder(None, false, true), "hevc_nvenc");
    }

    /// A stand-in for an encoder: every second of `busy` (the kbit/s the second takes at
    /// quality level 26) shrinks by half every `per_halving` levels, and no second may
    /// exceed the ceiling.
    fn encoded_bytes(busy: &[f64], per_halving: f64, cq: u32, maxrate_kbps: u32) -> u64 {
        let scale = 2f64.powf(-(cq as f64 - 26.0) / per_halving);
        let kbit: f64 = busy.iter().map(|b| (b * scale).min(maxrate_kbps as f64)).sum();
        (kbit * 1000.0 / 8.0) as u64
    }

    /// Runs the retry loop against the stand-in encoder; returns the size kept over the
    /// size asked for, and how many encodes it took. `None` for a source so small that a
    /// shrink is refused before anything is encoded.
    fn simulate(
        busy: &[f64],
        per_halving: f64,
        source_cq: u32,
        strength: ShrinkStrength,
    ) -> Option<(f64, usize)> {
        let duration = busy.len() as f64;
        let source = encoded_bytes(busy, per_halving, source_cq, u32::MAX);
        let peak = busy
            .iter()
            .map(|b| b * 2f64.powf(-(source_cq as f64 - 26.0) / per_halving))
            .fold(0.0, f64::max);
        let target = (strength.size_share() * source as f64) as u64;
        if target as f64 * 8.0 / duration / 1000.0 < MIN_TARGET_KBPS {
            return None;
        }
        let ceiling = (strength.size_share() * peak * duration / (duration + 0.6) * 0.95) as u32;
        let mut attempts: Vec<Attempt> = Vec::new();
        let mut next = Some((strength.first_cq(), ceiling.max(300)));
        while let Some((cq, maxrate_kbps)) = next {
            assert!(attempts.len() < MAX_ENCODES, "more than {MAX_ENCODES} encodes");
            assert!((CQ_MIN..=CQ_MAX).contains(&cq));
            assert!(maxrate_kbps <= ceiling.max(300), "ceiling above the source's busiest second");
            attempts.push(Attempt {
                cq,
                maxrate_kbps,
                video_bytes: encoded_bytes(busy, per_halving, cq, maxrate_kbps),
            });
            next = next_attempt(&attempts, target, duration);
        }
        let best = best_attempt(&attempts, target).unwrap();
        Some((attempts[best].video_bytes as f64 / target as f64, attempts.len()))
    }

    #[test]
    fn the_retry_loop_lands_near_the_size_asked_for() {
        // Three kinds of footage: even, calm with busy bursts, and a slow build-up.
        let even: Vec<f64> = (0..60).map(|i| 14_000.0 + 600.0 * ((i % 5) as f64)).collect();
        let bursts: Vec<f64> = (0..60)
            .map(|i| if (20..26).contains(&i) || i > 55 { 30_000.0 } else { 1_500.0 })
            .collect();
        let build_up: Vec<f64> = (0..60).map(|i| 2_000.0 + 400.0 * i as f64).collect();

        let mut runs = 0;
        let mut near = 0;
        for busy in [&even, &bursts, &build_up] {
            for per_halving in [3.0, 5.0, 6.0, 9.0] {
                // The recorder's presets (20, 26, 30), its custom range, and beyond.
                for source_cq in [12, 16, 20, 22, 24, 26, 28, 30, 34, 36, 40] {
                    for strength in [ShrinkStrength::Light, ShrinkStrength::Strong] {
                        let Some((ratio, encodes)) =
                            simulate(busy, per_halving, source_cq, strength)
                        else {
                            continue;
                        };
                        runs += 1;
                        assert!(encodes <= MAX_ENCODES);
                        // Never far above what was asked for (footage that is partly held
                        // back by the ceiling and partly not can end a little over)...
                        assert!(
                            ratio <= 1.2,
                            "{ratio:.2} of the target (halving {per_halving}, source cq {source_cq}, {strength:?})"
                        );
                        // ...and never so far below that the picture paid for nothing.
                        assert!(
                            ratio >= 0.8,
                            "{ratio:.2} of the target (halving {per_halving}, source cq {source_cq}, {strength:?})"
                        );
                        if (ACCEPT_UNDER..=ACCEPT_OVER).contains(&ratio) {
                            near += 1;
                        }
                    }
                }
            }
        }
        // Nearly all land inside the window; the rest ran out of encodes close to it.
        assert!(runs >= 250, "{runs} runs");
        assert!(near * 100 >= runs * 85, "{near} of {runs} runs ended inside the window");
    }

    #[test]
    fn an_encode_held_back_by_its_ceiling_moves_the_ceiling_not_the_quality() {
        // 60 s at 10,000 kbit/s under a 10,000 ceiling, 1.2 times the size asked for.
        let attempts = [Attempt { cq: 29, maxrate_kbps: 10_000, video_bytes: 75_000_000 }];
        let target = 62_500_000;
        assert_eq!(next_attempt(&attempts, target, 60.0), Some((29, 8083)));
        // Well under its ceiling: the quality level moves, the ceiling stays.
        let attempts = [Attempt { cq: 29, maxrate_kbps: 30_000, video_bytes: 75_000_000 }];
        assert_eq!(next_attempt(&attempts, target, 60.0), Some((31, 30_000)));
        // Close enough: nothing more to do.
        let attempts = [Attempt { cq: 29, maxrate_kbps: 30_000, video_bytes: 60_000_000 }];
        assert_eq!(next_attempt(&attempts, target, 60.0), None);
        // Far too small with the quality level already at its best: nothing more to try.
        let attempts = [Attempt { cq: CQ_MIN, maxrate_kbps: 30_000, video_bytes: 20_000_000 }];
        assert_eq!(next_attempt(&attempts, target, 60.0), None);
    }

    #[test]
    fn a_copy_has_to_show_every_frame_when_the_recording_does() {
        let frames = |times: [f64; 4]| times.map(|at| Frame { at, secs: 0.0167, bytes: 100, key: false });
        let source = frames([0.05, 0.0667, 0.0833, 0.1202]);
        // The same frames, the whole stream 28.7 ms earlier.
        let shifted = source.map(|frame| Frame { at: frame.at - 0.0287, ..frame });
        assert!(same_frame_times(&source, &shifted));
        // The late fourth frame pulled back onto the 60 fps grid.
        assert!(!same_frame_times(&source, &frames([0.05, 0.0667, 0.0833, 0.1])));
        // One frame short.
        assert!(!same_frame_times(&source, &source[..3]));
        assert!(same_frame_times(&[], &[]));
        assert!(!same_frame_times(&source, &[]));
    }

    #[test]
    fn the_encode_nearest_the_size_asked_for_is_kept() {
        let attempt = |video_bytes| Attempt { cq: 30, maxrate_kbps: 9_000, video_bytes };
        // A fifth of the size asked for does not beat 7 % over it.
        assert_eq!(best_attempt(&[attempt(20), attempt(115), attempt(107)], 100), Some(2));
        // A little under beats a little more over.
        assert_eq!(best_attempt(&[attempt(130), attempt(92), attempt(112)], 100), Some(1));
        // Too far over is only kept when there is nothing else, and then the smallest.
        assert_eq!(best_attempt(&[attempt(130), attempt(70)], 100), Some(1));
        assert_eq!(best_attempt(&[attempt(130), attempt(120)], 100), Some(1));
        assert_eq!(best_attempt(&[], 100), None);
    }

    #[test]
    fn only_picture_formats_a_shrink_can_write_back_are_taken() {
        assert_eq!(bit_depth_kept("yuv420p"), Some(8));
        assert_eq!(bit_depth_kept("yuvj420p"), Some(8));
        assert_eq!(bit_depth_kept("yuv420p10le"), Some(10));
        assert_eq!(bit_depth_kept("yuv420p12le"), None);
        assert_eq!(bit_depth_kept("yuv444p"), None);
        assert_eq!(bit_depth_kept("yuv444p10le"), None);
    }
}
