use crate::clipboard::copy_png_and_dib_to_clipboard;
use crate::tonemap::ToneMapParams;
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Read};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
const BACKGROUND_SPAWN_FLAGS: u32 = CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioTrackPreview {
    pub track_index: u8,
    pub audio_path: PathBuf,
    /// Normalized `0.0..=1.0` waveform peaks (~200 buckets) for instant timeline lane rendering.
    pub peaks: Vec<f32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedTrackPeaks {
    track_index: u8,
    peaks: Vec<f32>,
}

/// Probes FFmpeg availability and version string (`ffmpeg -version` line 1).
pub fn probe_ffmpeg_status(override_path: Option<&Path>) -> (bool, Option<PathBuf>, Option<String>) {
    let Ok(bin) = resolve_ffmpeg_binary(override_path) else {
        return (false, None, None);
    };
    let Ok(out) = Command::new(&bin)
        .args(["-hide_banner", "-version"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return (false, None, None);
    };
    if !out.status.success() {
        return (false, None, None);
    }
    let version = String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    (true, Some(bin), version)
}

/// Locates `ffmpeg.exe`: an explicit user override that exists wins (the setting would
/// otherwise do nothing on every installed build), then the bundled sibling next to
/// `LumaClip.exe`, then PATH.
pub fn resolve_ffmpeg_binary(override_path: Option<&Path>) -> Result<PathBuf> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    resolve_ffmpeg_binary_with_exe_dir(exe_dir.as_deref(), override_path)
}

fn resolve_ffmpeg_binary_with_exe_dir(
    exe_dir: Option<&Path>,
    override_path: Option<&Path>,
) -> Result<PathBuf> {
    if let Some(p) = override_path {
        if p.is_file() {
            return Ok(p.to_path_buf());
        }
    }
    if let Some(dir) = exe_dir {
        let bundled = dir.join("ffmpeg.exe");
        if bundled.is_file() {
            return Ok(bundled);
        }
    }
    if let Ok(path_env) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_env) {
            let candidate = dir.join("ffmpeg.exe");
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    Ok(PathBuf::from("ffmpeg.exe"))
}

/// Locates `ffprobe.exe` prioritizing sibling next to `LumaClip.exe`, next to `ffmpeg_bin`, then PATH.
pub fn resolve_ffprobe_binary(ffmpeg_bin: &Path) -> PathBuf {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    resolve_ffprobe_binary_with_exe_dir(exe_dir.as_deref(), ffmpeg_bin)
}

fn resolve_ffprobe_binary_with_exe_dir(exe_dir: Option<&Path>, ffmpeg_bin: &Path) -> PathBuf {
    if let Some(dir) = exe_dir {
        let bundled = dir.join("ffprobe.exe");
        if bundled.is_file() {
            return bundled;
        }
    }
    if let Some(dir) = ffmpeg_bin.parent() {
        let sibling = dir.join("ffprobe.exe");
        if sibling.is_file() {
            return sibling;
        }
    }
    if let Ok(path_env) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_env) {
            let candidate = dir.join("ffprobe.exe");
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    PathBuf::from("ffprobe.exe")
}

/// Probes the largest video keyframe PTS `<= target_secs + 0.001` near `target_secs`
/// so stream-copy Smart-Cut (`LosslessHdr`) can seek video and audio to the exact same `t_kf`.
pub(crate) fn probe_preceding_keyframe_secs(
    ffmpeg_bin: &Path,
    input_path: &Path,
    target_secs: f64,
) -> Option<f64> {
    if target_secs <= 0.001 {
        return Some(0.0);
    }
    let ffprobe = resolve_ffprobe_binary(ffmpeg_bin);
    let interval = keyframe_probe_interval(target_secs);

    let output = Command::new(&ffprobe)
        .args([
            "-hide_banner",
            "-v",
            "error",
            "-read_intervals",
            &interval,
            "-select_streams",
            "v:0",
            "-show_entries",
            "packet=pts_time,flags",
            "-of",
            "csv=p=0",
            &input_path.to_string_lossy(),
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let text = String::from_utf8_lossy(&output.stdout);
    let mut best_kf: Option<f64> = None;
    for line in text.lines() {
        let mut parts = line.trim().split(',');
        let Some(pts_str) = parts.next() else { continue };
        let Some(flags) = parts.next() else { continue };
        if !flags.trim().starts_with('K') {
            continue;
        }
        if let Ok(pts) = pts_str.trim().parse::<f64>() {
            if pts.is_finite() && pts <= target_secs + 0.001 {
                best_kf = Some(best_kf.map_or(pts, |cur| cur.max(pts)));
            }
        }
    }
    best_kf
}

/// `-read_intervals` window used to find the keyframe at/before `target_secs`.
///
/// The end MUST be an absolute position. A relative `%+span` end is measured from the point
/// ffprobe's seek actually lands on (the keyframe before `probe_start`, up to one GOP earlier),
/// so the window could close before reaching `target_secs` and the nearest keyframe was missed,
/// snapping "lossless" trims a whole extra GOP early.
fn keyframe_probe_interval(target_secs: f64) -> String {
    let probe_start = (target_secs - 5.0).max(0.0);
    let probe_end = target_secs + 1.0;
    format!("{probe_start:.3}%{probe_end:.3}")
}

/// One value per stream of `path` that `streams` selects (ffprobe's stream specifier),
/// `None` when ffprobe could not be run or could not read the file.
fn probe_stream_values(
    ffmpeg_bin: &Path,
    path: &Path,
    streams: &str,
    entry: &str,
    spawn_flags: u32,
) -> Option<Vec<String>> {
    let ffprobe = resolve_ffprobe_binary(ffmpeg_bin);
    let output = Command::new(&ffprobe)
        .args([
            "-hide_banner",
            "-v",
            "error",
            "-select_streams",
            streams,
            "-show_entries",
            entry,
            "-of",
            "csv=p=0",
            &path.to_string_lossy(),
        ])
        .creation_flags(spawn_flags)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(|line| line.trim().trim_end_matches(',').to_string())
            .filter(|line| !line.is_empty())
            .collect(),
    )
}

/// How many audio streams `path` has. `None`: unknown (ffprobe missing, file unreadable).
pub fn count_audio_streams(ffmpeg_bin: &Path, path: &Path) -> Option<usize> {
    probe_stream_values(ffmpeg_bin, path, "a", "stream=index", CREATE_NO_WINDOW)
        .map(|streams| streams.len())
}

/// FFmpeg's name for the codec of the first video stream of `path` ("h264", "hevc", "av1").
/// Runs at below-normal priority: nothing waits for it on screen.
pub fn probe_video_codec_name(ffmpeg_bin: &Path, path: &Path) -> Option<String> {
    probe_stream_values(ffmpeg_bin, path, "v:0", "stream=codec_name", BACKGROUND_SPAWN_FLAGS)?
        .into_iter()
        .next()
}

/// FFmpeg's name for the codec of the first video stream of `path`, for an export that
/// waits for the answer (normal priority).
pub(crate) fn probe_video_codec_name_now(ffmpeg_bin: &Path, path: &Path) -> Option<String> {
    probe_stream_values(ffmpeg_bin, path, "v:0", "stream=codec_name", CREATE_NO_WINDOW)?
        .into_iter()
        .next()
}

/// Width, height and FFmpeg's name for the pixel format (e.g. `yuv420p10le`) of the first
/// video stream of `path`, as a player shows it.
pub(crate) fn probe_video_shape(ffmpeg_bin: &Path, path: &Path) -> Option<(u32, u32, String)> {
    let value = |entry: &str| {
        probe_stream_values(ffmpeg_bin, path, "v:0", entry, CREATE_NO_WINDOW)?
            .into_iter()
            .next()
    };
    Some((
        value("stream=width")?.parse().ok()?,
        value("stream=height")?.parse().ok()?,
        value("stream=pix_fmt")?,
    ))
}

/// How many video streams (cover pictures count) and subtitle streams `path` has.
pub(crate) fn count_video_and_subtitle_streams(ffmpeg_bin: &Path, path: &Path) -> Option<(usize, usize)> {
    let count = |streams: &str| {
        probe_stream_values(ffmpeg_bin, path, streams, "stream=index", CREATE_NO_WINDOW)
            .map(|found| found.len())
    };
    Some((count("v")?, count("s")?))
}

/// The time (seconds) and size (bytes) of every packet of the first video stream of `path`,
/// in the order they are shown. One packet is one frame for every codec LumaClip reads.
/// `None` when any of them cannot be read: a list with holes would pass for a shorter clip.
pub(crate) fn probe_video_packets(ffmpeg_bin: &Path, path: &Path) -> Option<Vec<(f64, u64)>> {
    let lines =
        probe_stream_values(ffmpeg_bin, path, "v:0", "packet=pts_time,size", CREATE_NO_WINDOW)?;
    let mut packets = Vec::with_capacity(lines.len());
    for line in &lines {
        let mut fields = line.split(',');
        let pts = fields.next()?.trim().parse::<f64>().ok()?;
        let size = fields.next()?.trim().parse::<u64>().ok()?;
        packets.push((pts, size));
    }
    packets.sort_by(|a, b| a.0.total_cmp(&b.0));
    Some(packets)
}

/// When the first video stream and the first audio stream of `path` start (seconds); the
/// second is `None` for a clip without sound.
pub(crate) fn probe_stream_starts(ffmpeg_bin: &Path, path: &Path) -> Option<(f64, Option<f64>)> {
    let start = |streams: &str| -> Option<Option<f64>> {
        let values =
            probe_stream_values(ffmpeg_bin, path, streams, "stream=start_time", CREATE_NO_WINDOW)?;
        match values.first() {
            Some(value) => value.parse::<f64>().ok().map(Some),
            None => Some(None),
        }
    };
    Some((start("v:0")??, start("a:0")?))
}

/// The video bitrate (kbit/s) of the busiest second within the `kept` ranges (seconds) of
/// `path`, from the sizes of its packets. `None` when ffprobe could not read them.
///
/// Only the kept ranges count: what is cut out of a selection is usually the quiet part, and
/// measuring across it would make the footage that is kept look calmer than it is.
pub(crate) fn probe_busiest_second_kbps(
    ffmpeg_bin: &Path,
    path: &Path,
    kept: &[(f64, f64)],
) -> Option<u32> {
    if kept.is_empty() {
        return None;
    }
    let ffprobe = resolve_ffprobe_binary(ffmpeg_bin);
    let intervals = kept
        .iter()
        .map(|&(start, end)| format!("{:.3}%{:.3}", start.max(0.0), end.max(start + 0.1)))
        .collect::<Vec<_>>()
        .join(",");
    let output = Command::new(&ffprobe)
        .args([
            "-hide_banner",
            "-v",
            "error",
            "-read_intervals",
            &intervals,
            "-select_streams",
            "v:0",
            "-show_entries",
            "packet=pts_time,size",
            "-of",
            "csv=p=0",
            &path.to_string_lossy(),
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    busiest_second_kbps(&String::from_utf8_lossy(&output.stdout), kept)
}

/// `pts_time,size` lines (ffprobe's CSV) to the bitrate of the busiest window of about one
/// second inside the `kept` ranges.
///
/// ffprobe starts each interval at the keyframe before it, so packets outside the ranges,
/// and the same packet twice when two ranges are close, are expected and dropped here. Each
/// range is divided into a whole number of equal windows of 0.75 to 1.5 s (shorter only when
/// the range itself is), so no window is a sliver that one keyframe would dominate.
pub(crate) fn busiest_second_kbps(csv: &str, kept: &[(f64, f64)]) -> Option<u32> {
    let mut packets: Vec<(f64, u64)> = csv
        .lines()
        .filter_map(|line| {
            let mut fields = line.trim().split(',');
            let pts = fields.next()?.trim().parse::<f64>().ok()?;
            let size = fields.next()?.trim().parse::<u64>().ok()?;
            Some((pts, size))
        })
        .collect();
    packets.sort_by(|a, b| a.0.total_cmp(&b.0));
    packets.dedup_by(|a, b| a.0 == b.0);

    let mut counted = 0usize;
    let mut busiest = 0.0f64;
    for &(start, end) in kept {
        let length = end - start;
        if length <= 0.0 {
            continue;
        }
        let windows = (length.round() as usize).max(1);
        let window_secs = length / windows as f64;
        let mut bytes = vec![0u64; windows];
        for &(pts, size) in packets.iter().filter(|&&(pts, _)| pts >= start && pts < end) {
            let window = (((pts - start) / window_secs) as usize).min(windows - 1);
            bytes[window] += size;
            counted += 1;
        }
        for window_bytes in bytes {
            busiest = busiest.max(window_bytes as f64 * 8.0 / window_secs / 1000.0);
        }
    }
    (counted >= 2 && busiest > 0.0).then_some(busiest.round() as u32)
}

/// Returns the container duration of `path` in milliseconds, or `None` if ffprobe is missing
/// or the file cannot be parsed.
pub fn probe_media_duration_ms(ffmpeg_bin: &Path, path: &Path) -> Option<u64> {
    let ffprobe = resolve_ffprobe_binary(ffmpeg_bin);
    let output = Command::new(&ffprobe)
        .args([
            "-hide_banner",
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "csv=p=0",
            &path.to_string_lossy(),
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let secs: f64 = String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()?
        .trim()
        .trim_end_matches(',')
        .parse()
        .ok()?;
    (secs.is_finite() && secs > 0.0).then(|| (secs * 1000.0).round() as u64)
}

fn tmp_path_with_ext(target: &Path, ext: &str) -> PathBuf {
    let stem = target
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "output".to_string());
    let file_name = format!("{stem}.tmp.{ext}");
    match target.parent() {
        Some(parent) => parent.join(file_name),
        None => PathBuf::from(file_name),
    }
}

fn is_nonempty_file(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|m| m.is_file() && m.len() > 0)
        .unwrap_or(false)
}

fn finalize_tmp_file(tmp_path: &Path, dest_path: &Path) -> Result<()> {
    let len = std::fs::metadata(tmp_path)
        .with_context(|| format!("Missing FFmpeg temp output {}", tmp_path.display()))?
        .len();
    if len == 0 {
        let _ = std::fs::remove_file(tmp_path);
        return Err(anyhow!(
            "FFmpeg produced empty output file {}",
            dest_path.display()
        ));
    }
    if dest_path.exists() {
        let _ = std::fs::remove_file(dest_path);
    }
    std::fs::rename(tmp_path, dest_path).with_context(|| {
        format!(
            "Failed to atomically rename {} -> {}",
            tmp_path.display(),
            dest_path.display()
        )
    })?;
    Ok(())
}

pub fn run_ffmpeg_with_progress<F>(
    ffmpeg_bin: &Path,
    args: &[String],
    total_duration_secs: f64,
    on_progress: &mut F,
) -> Result<()>
where
    F: FnMut(f32),
{
    let never_cancel = AtomicBool::new(false);
    run_ffmpeg_with_progress_cancellable(ffmpeg_bin, args, total_duration_secs, &never_cancel, on_progress)
}

pub fn run_ffmpeg_with_progress_cancellable<F>(
    ffmpeg_bin: &Path,
    args: &[String],
    total_duration_secs: f64,
    cancel: &AtomicBool,
    on_progress: &mut F,
) -> Result<()>
where
    F: FnMut(f32),
{
    if cancel.load(Ordering::Relaxed) {
        return Err(anyhow!("Export cancelled"));
    }

    let mut child = Command::new(ffmpeg_bin)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("Failed to spawn {}", ffmpeg_bin.display()))?;

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let child_state: Mutex<(Option<Child>, bool)> = Mutex::new((Some(child), false));
    let cv = Condvar::new();

    let (status, stderr_text) = std::thread::scope(|s| -> Result<(std::process::ExitStatus, String)> {
        // Dedicated stderr reader prevents two-pipe stdout/stderr deadlock
        let stderr_handle = s.spawn(move || -> String {
            let mut buf = String::new();
            if let Some(mut err_pipe) = stderr {
                let _ = err_pipe.read_to_string(&mut buf);
            }
            buf
        });

        // Cancellation watcher kills FFmpeg promptly when `cancel` is triggered
        let cancel_handle = s.spawn(|| {
            let mut guard = child_state.lock().unwrap();
            while !guard.1 {
                if cancel.load(Ordering::Relaxed) {
                    if let Some(ref mut c) = guard.0 {
                        let _ = c.kill();
                    }
                    break;
                }
                let (next_guard, _) = cv
                    .wait_timeout(guard, Duration::from_millis(40))
                    .unwrap();
                guard = next_guard;
            }
        });

        if let Some(out_pipe) = stdout {
            let reader = BufReader::new(out_pipe);
            for line in reader.lines().map_while(Result::ok) {
                if cancel.load(Ordering::Relaxed) {
                    let mut guard = child_state.lock().unwrap();
                    if let Some(ref mut c) = guard.0 {
                        let _ = c.kill();
                    }
                    break;
                }
                if let Some(us_str) = line.strip_prefix("out_time_us=") {
                    if let Ok(us) = us_str.trim().parse::<f64>() {
                        let frac = (us / 1_000_000.0 / total_duration_secs.max(0.1)).clamp(0.0, 0.99);
                        on_progress(frac as f32);
                    }
                }
            }
        }

        let mut owned_child = {
            let mut guard = child_state.lock().unwrap();
            guard.1 = true;
            let c = guard.0.take();
            cv.notify_all();
            c
        };

        let _ = cancel_handle.join();
        let err_str = stderr_handle.join().unwrap_or_default();
        let exit_status = owned_child
            .as_mut()
            .ok_or_else(|| anyhow!("Missing child handle"))?
            .wait()?;

        Ok((exit_status, err_str))
    })?;

    if cancel.load(Ordering::Relaxed) {
        return Err(anyhow!("Export cancelled"));
    }

    if !status.success() {
        return Err(anyhow!(
            "FFmpeg exited with {}: {}",
            status,
            stderr_text.trim()
        ));
    }
    Ok(())
}

/// Extracts a crisp, properly tone-mapped WebP thumbnail from a clip's midpoint (~60 ms).
/// Uses GPU Vulkan `libplacebo` first and automatically falls back to calibrated CPU `zscale`.
pub fn generate_tonemapped_thumbnail(
    mp4_path: &Path,
    thumb_path: &Path,
    duration_ms: u64,
    is_hdr: bool,
    max_cll: u16,
    ffmpeg_override: Option<&Path>,
) -> Result<()> {
    let ffmpeg = resolve_ffmpeg_binary(ffmpeg_override)?;
    if let Some(parent) = thumb_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let seek_secs = ((duration_ms as f64) / 2000.0).max(0.0);
    let tmp_path = tmp_path_with_ext(thumb_path, "webp");

    let run_thumb = |vf: &str| -> Result<()> {
        let out = Command::new(&ffmpeg)
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-noaccurate_seek",
                "-ss",
                &format!("{seek_secs:.2}"),
                "-threads",
                "2",
                "-i",
                &mp4_path.to_string_lossy(),
                "-an",
                "-sn",
                "-dn",
                "-frames:v",
                "1",
                "-vf",
                vf,
                "-c:v",
                "libwebp",
                "-quality",
                "82",
                &tmp_path.to_string_lossy(),
            ])
            .creation_flags(BACKGROUND_SPAWN_FLAGS)
            .output()
            .context("Failed to run ffmpeg for thumbnail generation")?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(anyhow!(
                "Thumbnail generation failed with {}: {}",
                out.status,
                err.trim()
            ));
        }
        Ok(())
    };

    let tm = ToneMapParams::default();
    let res = if is_hdr {
        let vf_lp = format!("{},scale=640:-2:flags=lanczos", tm.build_libplacebo_filter());
        match run_thumb(&vf_lp) {
            Ok(()) => Ok(()),
            Err(lp_err) => {
                tracing::warn!(
                    "libplacebo thumbnail failed ({lp_err:#}), falling back to CPU zscale"
                );
                let _ = std::fs::remove_file(&tmp_path);
                let vf_zs = format!(
                    "{},scale=640:-2:flags=lanczos",
                    tm.build_ffmpeg_filter(max_cll)
                );
                run_thumb(&vf_zs)
            }
        }
    } else {
        run_thumb("scale=640:-2:flags=lanczos")
    };

    if let Err(e) = res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }

    finalize_tmp_file(&tmp_path, thumb_path)
}

/// Makes the Library thumbnail (640 wide WebP, like a clip's) of a picture that is already
/// SDR, such as a screenshot's PNG.
pub fn generate_image_thumbnail(
    image_path: &Path,
    thumb_path: &Path,
    ffmpeg_override: Option<&Path>,
) -> Result<()> {
    let ffmpeg = resolve_ffmpeg_binary(ffmpeg_override)?;
    if let Some(parent) = thumb_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp_path = tmp_path_with_ext(thumb_path, "webp");
    let out = Command::new(&ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-threads",
            "2",
            "-i",
            &image_path.to_string_lossy(),
            "-frames:v",
            "1",
            "-vf",
            "scale=640:-2:flags=lanczos",
            "-c:v",
            "libwebp",
            "-quality",
            "82",
            &tmp_path.to_string_lossy(),
        ])
        .creation_flags(BACKGROUND_SPAWN_FLAGS)
        .output()
        .context("Failed to run ffmpeg for thumbnail generation")?;
    if !out.status.success() {
        let _ = std::fs::remove_file(&tmp_path);
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(anyhow!(
            "Thumbnail generation failed with {}: {}",
            out.status,
            err.trim()
        ));
    }
    finalize_tmp_file(&tmp_path, thumb_path)
}

/// Generates a fast GPU tone-mapped 1080p SDR H.264 preview proxy for WebView2 playback.
/// Uses NVDEC hardware decode (`-hwaccel cuda`) + GPU Vulkan `libplacebo` first, with automatic
/// software-decode and CPU `zscale` fallback, and writes atomically.
pub fn generate_preview_proxy(
    mp4_path: &Path,
    proxy_path: &Path,
    is_hdr: bool,
    max_cll: u16,
    ffmpeg_override: Option<&Path>,
) -> Result<()> {
    if is_nonempty_file(proxy_path) {
        return Ok(());
    }
    let ffmpeg = resolve_ffmpeg_binary(ffmpeg_override)?;
    if let Some(parent) = proxy_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp_path = tmp_path_with_ext(proxy_path, "mp4");

    let run_proxy = |vf: &str, use_hwaccel_cuda: bool| -> Result<()> {
        let mut args: Vec<String> = vec![
            "-y".into(),
            "-hide_banner".into(),
            "-loglevel".into(),
            "error".into(),
        ];
        if use_hwaccel_cuda {
            args.extend(["-hwaccel".into(), "cuda".into()]);
        }
        args.extend([
            "-i".into(),
            mp4_path.to_string_lossy().into_owned(),
            "-map".into(),
            "0:v:0".into(),
            "-an".into(),
            "-vf".into(),
            vf.to_string(),
            "-c:v".into(),
            "h264_nvenc".into(),
            "-preset".into(),
            "p2".into(),
            "-rc".into(),
            "vbr".into(),
            "-cq".into(),
            "26".into(),
            "-b:v".into(),
            "0".into(),
            "-maxrate".into(),
            "25M".into(),
            "-bufsize".into(),
            "25M".into(),
            "-rc-lookahead".into(),
            "0".into(),
            "-spatial-aq".into(),
            "0".into(),
            "-temporal-aq".into(),
            "0".into(),
            "-g".into(),
            "30".into(),
            "-color_primaries".into(),
            "bt709".into(),
            "-color_trc".into(),
            "bt709".into(),
            "-colorspace".into(),
            "bt709".into(),
            "-color_range".into(),
            "tv".into(),
            "-movflags".into(),
            "+faststart".into(),
            tmp_path.to_string_lossy().into_owned(),
        ]);
        let out = Command::new(&ffmpeg)
            .args(&args)
            .creation_flags(BACKGROUND_SPAWN_FLAGS)
            .output()
            .context("Failed to run ffmpeg preview proxy")?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(anyhow!(
                "Preview proxy encode failed with {}: {}",
                out.status,
                err.trim()
            ));
        }
        Ok(())
    };

    let run_with_hwaccel_fallback = |vf: &str| -> Result<()> {
        match run_proxy(vf, true) {
            Ok(()) => Ok(()),
            Err(cuda_err) => {
                tracing::warn!("NVDEC cuda proxy decode failed ({cuda_err:#}), retrying software decode");
                let _ = std::fs::remove_file(&tmp_path);
                run_proxy(vf, false)
            }
        }
    };

    let tm = ToneMapParams::default();
    let res = if is_hdr {
        let vf_lp = format!(
            "{},scale=-2:'min(1080,ih)':flags=bilinear,format=nv12",
            tm.build_libplacebo_filter()
        );
        match run_with_hwaccel_fallback(&vf_lp) {
            Ok(()) => Ok(()),
            Err(lp_err) => {
                tracing::warn!(
                    "libplacebo preview proxy failed ({lp_err:#}), falling back to CPU zscale"
                );
                let _ = std::fs::remove_file(&tmp_path);
                let vf_zs = format!(
                    "{},scale=-2:'min(1080,ih)':flags=bilinear,format=nv12",
                    tm.build_ffmpeg_filter(max_cll)
                );
                run_with_hwaccel_fallback(&vf_zs)
            }
        }
    } else {
        run_with_hwaccel_fallback("scale=-2:'min(1080,ih)':flags=bilinear,format=nv12")
    };

    if let Err(e) = res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }

    finalize_tmp_file(&tmp_path, proxy_path)
}

fn demux_single_audio_track(ffmpeg: &Path, mp4_path: &Path, m4a_path: &Path, idx: usize) -> bool {
    if is_nonempty_file(m4a_path) {
        return true;
    }
    let tmp_path = tmp_path_with_ext(m4a_path, "m4a");
    let ok = Command::new(ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-i",
            &mp4_path.to_string_lossy(),
            "-map",
            &format!("0:a:{idx}"),
            "-vn",
            "-c:a",
            "copy",
            "-movflags",
            "+faststart",
            &tmp_path.to_string_lossy(),
        ])
        .creation_flags(BACKGROUND_SPAWN_FLAGS)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok || finalize_tmp_file(&tmp_path, m4a_path).is_err() {
        let _ = std::fs::remove_file(&tmp_path);
        return false;
    }
    true
}

fn compute_peaks_for_m4a(ffmpeg: &Path, m4a_path: &Path) -> Result<Vec<f32>> {
    let pcm_out = Command::new(ffmpeg)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-i",
            &m4a_path.to_string_lossy(),
            "-ac",
            "1",
            "-ar",
            "2000",
            "-f",
            "s16le",
            "pipe:1",
        ])
        .creation_flags(BACKGROUND_SPAWN_FLAGS)
        .output()?;

    let samples: Vec<f32> = pcm_out
        .stdout
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]).abs() as f32 / 32768.0)
        .collect();

    let buckets = 200usize;
    let peaks = if samples.is_empty() {
        vec![0.0; buckets]
    } else {
        let chunk_sz = (samples.len() / buckets).max(1);
        samples
            .chunks(chunk_sz)
            .take(buckets)
            .map(|ch| ch.iter().copied().fold(0.0_f32, f32::max))
            .collect()
    };
    Ok(peaks)
}

/// Loads cached audio lanes + waveform peaks if already computed on disk (<2 ms).
pub fn try_load_cached_audio_tracks_and_peaks(
    cache_dir: &Path,
    track_count: usize,
) -> Option<Vec<AudioTrackPreview>> {
    let peaks_file = cache_dir.join("peaks.json");
    let raw = std::fs::read_to_string(peaks_file).ok()?;
    let cached: Vec<CachedTrackPeaks> = serde_json::from_str(&raw).ok()?;
    if cached.len() != track_count || cached.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(cached.len());
    for entry in cached {
        let m4a_path = cache_dir.join(format!("track_{}.m4a", entry.track_index));
        if !is_nonempty_file(&m4a_path) {
            return None;
        }
        out.push(AudioTrackPreview {
            track_index: entry.track_index,
            audio_path: m4a_path,
            peaks: entry.peaks,
        });
    }
    Some(out)
}

/// Demuxes audio tracks in a single multi-output FFmpeg pass (with parallel fallback) and computes
/// 200 normalized RMS waveform buckets across all tracks in parallel, caching `peaks.json`.
pub fn extract_audio_tracks_and_peaks(
    mp4_path: &Path,
    cache_dir: &Path,
    track_count: usize,
    ffmpeg_override: Option<&Path>,
) -> Result<Vec<AudioTrackPreview>> {
    if let Some(cached) = try_load_cached_audio_tracks_and_peaks(cache_dir, track_count) {
        return Ok(cached);
    }

    let ffmpeg = resolve_ffmpeg_binary(ffmpeg_override)?;
    std::fs::create_dir_all(cache_dir)?;

    // 1. Demux any missing `.m4a` tracks in a single multi-output FFmpeg pass (1 process instead of N).
    let missing_indices: Vec<usize> = (0..track_count)
        .filter(|idx| !is_nonempty_file(&cache_dir.join(format!("track_{idx}.m4a"))))
        .collect();

    if !missing_indices.is_empty() {
        let mut args: Vec<String> = vec![
            "-y".into(),
            "-hide_banner".into(),
            "-loglevel".into(),
            "error".into(),
            "-i".into(),
            mp4_path.to_string_lossy().into_owned(),
        ];
        let mut tmp_targets = Vec::with_capacity(missing_indices.len());
        for &idx in &missing_indices {
            let final_path = cache_dir.join(format!("track_{idx}.m4a"));
            let tmp_path = tmp_path_with_ext(&final_path, "m4a");
            args.extend([
                "-map".into(),
                format!("0:a:{idx}"),
                "-vn".into(),
                "-c:a".into(),
                "copy".into(),
                "-movflags".into(),
                "+faststart".into(),
                tmp_path.to_string_lossy().into_owned(),
            ]);
            tmp_targets.push((idx, tmp_path, final_path));
        }

        let multi_ok = Command::new(&ffmpeg)
            .args(&args)
            .creation_flags(BACKGROUND_SPAWN_FLAGS)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);

        if multi_ok {
            for (idx, tmp_path, final_path) in tmp_targets {
                if let Err(e) = finalize_tmp_file(&tmp_path, &final_path) {
                    tracing::warn!("Skipping empty/corrupt audio track {idx}: {e:#}");
                    let _ = std::fs::remove_file(&tmp_path);
                }
            }
        } else {
            for (_, tmp_path, _) in tmp_targets {
                let _ = std::fs::remove_file(&tmp_path);
            }
            // Parallel per-track fallback if any stream index was absent
            std::thread::scope(|s| {
                for &idx in &missing_indices {
                    let ff = &ffmpeg;
                    s.spawn(move || {
                        let final_path = cache_dir.join(format!("track_{idx}.m4a"));
                        demux_single_audio_track(ff, mp4_path, &final_path, idx);
                    });
                }
            });
        }
    }

    // 2. Compute waveform peaks for all valid tracks in parallel
    let valid_tracks: Vec<(usize, PathBuf)> = (0..track_count)
        .filter_map(|idx| {
            let p = cache_dir.join(format!("track_{idx}.m4a"));
            is_nonempty_file(&p).then_some((idx, p))
        })
        .collect();

    let results: Vec<Result<AudioTrackPreview>> = std::thread::scope(|s| {
        let handles: Vec<_> = valid_tracks
            .into_iter()
            .map(|(idx, m4a_path)| {
                let ff = &ffmpeg;
                s.spawn(move || {
                    let peaks = compute_peaks_for_m4a(ff, &m4a_path)?;
                    Ok(AudioTrackPreview {
                        track_index: idx as u8,
                        audio_path: m4a_path,
                        peaks,
                    })
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or_else(|_| Err(anyhow!("Peak worker panicked"))))
            .collect()
    });

    let mut out = Vec::with_capacity(results.len());
    for res in results {
        out.push(res?);
    }

    let cached_payload: Vec<CachedTrackPeaks> = out
        .iter()
        .map(|t| CachedTrackPeaks {
            track_index: t.track_index,
            peaks: t.peaks.clone(),
        })
        .collect();
    if let Ok(json) = serde_json::to_string(&cached_payload) {
        let peaks_file = cache_dir.join("peaks.json");
        let tmp_peaks = tmp_path_with_ext(&peaks_file, "json");
        if std::fs::write(&tmp_peaks, json).is_ok() {
            let _ = finalize_tmp_file(&tmp_peaks, &peaks_file);
        }
    }

    Ok(out)
}

/// Returns cached filmstrip JPEG paths if all `frame_count` frames already exist on disk.
pub fn try_load_cached_filmstrip_frames(cache_dir: &Path, frame_count: usize) -> Option<Vec<PathBuf>> {
    let mut out = Vec::with_capacity(frame_count);
    for idx in 0..frame_count {
        let p = cache_dir.join(format!("filmstrip_{idx}.jpg"));
        if !is_nonempty_file(&p) {
            return None;
        }
        out.push(p);
    }
    Some(out)
}

/// Generates `frame_count` evenly spaced 160px-wide JPEG filmstrip thumbnails in parallel
/// for Final Cut Pro-style timeline preview & hover skimming.
pub fn generate_filmstrip_frames(
    mp4_path: &Path,
    cache_dir: &Path,
    duration_ms: u64,
    is_hdr: bool,
    max_cll: u16,
    frame_count: usize,
    ffmpeg_override: Option<&Path>,
) -> Result<Vec<PathBuf>> {
    let count = frame_count.clamp(4, 24);
    if let Some(cached) = try_load_cached_filmstrip_frames(cache_dir, count) {
        return Ok(cached);
    }

    let ffmpeg = resolve_ffmpeg_binary(ffmpeg_override)?;
    std::fs::create_dir_all(cache_dir)?;

    let dur_secs = (duration_ms as f64 / 1000.0).max(0.2);
    let tm = ToneMapParams::default();
    let vf_lp = if is_hdr {
        format!("{},scale=160:-2:flags=bilinear", tm.build_libplacebo_filter())
    } else {
        "scale=160:-2:flags=bilinear".to_string()
    };
    let vf_zs = format!(
        "{},scale=160:-2:flags=bilinear",
        tm.build_ffmpeg_filter(max_cll)
    );

    let indices: Vec<usize> = (0..count).collect();
    let chunk_size = (count + 1) / 2;
    std::thread::scope(|s| {
        for chunk in indices.chunks(chunk_size.max(1)) {
            let ff = &ffmpeg;
            let vf_primary = &vf_lp;
            let vf_fallback = &vf_zs;
            s.spawn(move || {
                for &idx in chunk {
                    let dest = cache_dir.join(format!("filmstrip_{idx}.jpg"));
                    if is_nonempty_file(&dest) {
                        continue;
                    }
                    let frac = (idx as f64 + 0.5) / (count as f64);
                    let seek_secs = (frac * dur_secs).clamp(0.0, (dur_secs - 0.05).max(0.0));
                    let tmp = tmp_path_with_ext(&dest, "jpg");
                    let run_one = |vf: &str| -> bool {
                        Command::new(ff)
                            .args([
                                "-y",
                                "-hide_banner",
                                "-loglevel",
                                "error",
                                "-noaccurate_seek",
                                "-ss",
                                &format!("{seek_secs:.3}"),
                                "-threads",
                                "2",
                                "-i",
                                &mp4_path.to_string_lossy(),
                                "-an",
                                "-sn",
                                "-dn",
                                "-frames:v",
                                "1",
                                "-vf",
                                vf,
                                "-q:v",
                                "6",
                                &tmp.to_string_lossy(),
                            ])
                            .creation_flags(BACKGROUND_SPAWN_FLAGS)
                            .status()
                            .map(|st| st.success())
                            .unwrap_or(false)
                    };
                    let ok = if run_one(vf_primary) {
                        true
                    } else if is_hdr {
                        let _ = std::fs::remove_file(&tmp);
                        run_one(vf_fallback)
                    } else {
                        false
                    };
                    if !ok || finalize_tmp_file(&tmp, &dest).is_err() {
                        let _ = std::fs::remove_file(&tmp);
                    }
                }
            });
        }
    });

    let mut out = Vec::with_capacity(count);
    for idx in 0..count {
        let p = cache_dir.join(format!("filmstrip_{idx}.jpg"));
        if is_nonempty_file(&p) {
            out.push(p);
        }
    }
    if out.is_empty() {
        return Err(anyhow!("Failed to generate filmstrip frames"));
    }
    Ok(out)
}

/// Captures a single still frame at `timestamp_ms` (tone-mapped if HDR, optionally cropped)
/// and copies it directly to the Windows clipboard as both PNG and CF_DIB.
pub fn grab_still_frame_to_clipboard(
    mp4_path: &Path,
    timestamp_ms: u64,
    is_hdr: bool,
    max_cll: u16,
    tonemap: &ToneMapParams,
    crop_filter: Option<&str>,
    ffmpeg_override: Option<&Path>,
) -> Result<()> {
    let ffmpeg = resolve_ffmpeg_binary(ffmpeg_override)?;
    let seek_secs = (timestamp_ms as f64) / 1000.0;
    let uid = format!(
        "{}_{}",
        std::process::id(),
        TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
    );
    let tmp_png = std::env::temp_dir().join(format!("lumaclip_still_{uid}.png"));
    let tmp_bmp = std::env::temp_dir().join(format!("lumaclip_still_{uid}.bmp"));

    let build_vf = |use_libplacebo: bool| -> String {
        let mut parts = Vec::new();
        if is_hdr {
            if use_libplacebo {
                parts.push(tonemap.build_libplacebo_filter());
            } else {
                parts.push(tonemap.build_ffmpeg_filter(max_cll));
            }
        }
        if let Some(cf) = crop_filter.filter(|s| !s.trim().is_empty()) {
            parts.push(cf.to_string());
        }
        parts.join(",")
    };

    let run_grab = |vf: &str| -> Result<()> {
        let mut args: Vec<String> = vec![
            "-y".into(),
            "-hide_banner".into(),
            "-loglevel".into(),
            "error".into(),
            "-ss".into(),
            format!("{seek_secs:.3}"),
            "-i".into(),
            mp4_path.to_string_lossy().into_owned(),
            "-frames:v".into(),
            "1".into(),
        ];
        if !vf.is_empty() {
            args.extend(["-vf".into(), vf.to_string()]);
        }
        args.push(tmp_png.to_string_lossy().into_owned());
        args.extend(["-frames:v".into(), "1".into()]);
        if !vf.is_empty() {
            args.extend(["-vf".into(), vf.to_string()]);
        }
        args.push(tmp_bmp.to_string_lossy().into_owned());

        let out = Command::new(&ffmpeg)
            .args(&args)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .context("Failed to run ffmpeg still frame grab")?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(anyhow!(
                "Still frame grab failed with {}: {}",
                out.status,
                err.trim()
            ));
        }
        Ok(())
    };

    let grab_res = if is_hdr {
        let vf_lp = build_vf(true);
        match run_grab(&vf_lp) {
            Ok(()) => Ok(()),
            Err(lp_err) => {
                tracing::warn!("libplacebo still grab failed ({lp_err:#}), retrying CPU zscale");
                let _ = std::fs::remove_file(&tmp_png);
                let _ = std::fs::remove_file(&tmp_bmp);
                let vf_zs = build_vf(false);
                run_grab(&vf_zs)
            }
        }
    } else {
        run_grab(&build_vf(false))
    };

    let res = grab_res.and_then(|()| {
        let png_bytes = std::fs::read(&tmp_png).context("Failed to read captured PNG frame")?;
        let bmp_bytes = std::fs::read(&tmp_bmp).context("Failed to read captured BMP frame")?;
        copy_png_and_dib_to_clipboard(&png_bytes, &bmp_bytes)
    });

    let _ = std::fs::remove_file(&tmp_png);
    let _ = std::fs::remove_file(&tmp_bmp);
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyframe_probe_window_uses_an_absolute_end_past_the_target() {
        // A relative "%+span" end is measured from where ffprobe's seek lands, which can be a
        // whole GOP before `probe_start`, closing the window before the target is reached.
        assert_eq!(keyframe_probe_interval(10.2), "5.200%11.200");
        assert_eq!(keyframe_probe_interval(2.0), "0.000%3.000");
        assert!(!keyframe_probe_interval(42.0).contains("%+"));
    }

    #[test]
    fn resolve_ffmpeg_and_ffprobe_prefer_sibling_binaries_first() {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("lumaclip_ffmpeg_resolve_{}_{}", std::process::id(), seq));
        let exe_dir = root.join("app");
        let override_dir = root.join("override");
        std::fs::create_dir_all(&exe_dir).unwrap();
        std::fs::create_dir_all(&override_dir).unwrap();

        let bundled_ff = exe_dir.join("ffmpeg.exe");
        let bundled_fp = exe_dir.join("ffprobe.exe");
        let override_ff = override_dir.join("ffmpeg.exe");
        std::fs::write(&bundled_ff, b"MZ").unwrap();
        std::fs::write(&bundled_fp, b"MZ").unwrap();
        std::fs::write(&override_ff, b"MZ").unwrap();

        // An explicit override that exists wins over the bundled sibling...
        let chosen = resolve_ffmpeg_binary_with_exe_dir(Some(&exe_dir), Some(&override_ff)).unwrap();
        assert_eq!(chosen, override_ff);
        // ...while no override, or one that points nowhere, uses the bundled binary.
        let chosen = resolve_ffmpeg_binary_with_exe_dir(Some(&exe_dir), None).unwrap();
        assert_eq!(chosen, bundled_ff);
        let missing = root.join("nope").join("ffmpeg.exe");
        let chosen = resolve_ffmpeg_binary_with_exe_dir(Some(&exe_dir), Some(&missing)).unwrap();
        assert_eq!(chosen, bundled_ff);

        let chosen_fp = resolve_ffprobe_binary_with_exe_dir(Some(&exe_dir), &override_ff);
        assert_eq!(chosen_fp, bundled_fp);

        // Removing sibling falls back to override
        std::fs::remove_file(&bundled_ff).unwrap();
        let fallback = resolve_ffmpeg_binary_with_exe_dir(Some(&exe_dir), Some(&override_ff)).unwrap();
        assert_eq!(fallback, override_ff);

        let _ = std::fs::remove_dir_all(&root);
    }
}
