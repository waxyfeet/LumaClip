use crate::mp4_index::Mp4Index;
use crate::tonemap::LOOK_NATURAL;
use crate::{drive, frame_rate, process, Route};
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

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
    let Ok(out) = process::output(Command::new(&bin).args(["-hide_banner", "-version"])) else {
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

/// One line per stream of `path` that `streams` selects (ffprobe's stream specifier),
/// `None` when ffprobe could not be run or could not read the file.
fn probe_streams(ffmpeg_bin: &Path, path: &Path, streams: &str, entries: &str) -> Option<Vec<String>> {
    let mut command = Command::new(resolve_ffprobe_binary(ffmpeg_bin));
    command
        .args(["-hide_banner", "-v", "error", "-select_streams", streams])
        .args(["-show_entries", entries, "-of", "csv=p=0"])
        .arg(path);
    let output = process::output(&mut command).ok()?;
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
    probe_streams(ffmpeg_bin, path, "a", "stream=index").map(|streams| streams.len())
}

/// FFmpeg's name for the codec of the first video stream of `path` ("h264", "hevc", "av1").
pub fn probe_video_codec_name(ffmpeg_bin: &Path, path: &Path) -> Option<String> {
    probe_streams(ffmpeg_bin, path, "v:0", "stream=codec_name")?.into_iter().next()
}

/// Width, height and FFmpeg's name for the pixel format (e.g. `yuv420p10le`) of the first
/// video stream of `path`, as a player shows it.
pub(crate) fn probe_video_shape(ffmpeg_bin: &Path, path: &Path) -> Option<(u32, u32, String)> {
    let line = probe_streams(ffmpeg_bin, path, "v:0", "stream=width,height,pix_fmt")?
        .into_iter()
        .next()?;
    let mut values = line.split(',');
    Some((
        values.next()?.parse().ok()?,
        values.next()?.parse().ok()?,
        values.next()?.to_string(),
    ))
}

/// Returns the container duration of `path` in milliseconds, or `None` if ffprobe is missing
/// or the file cannot be parsed.
pub fn probe_media_duration_ms(ffmpeg_bin: &Path, path: &Path) -> Option<u64> {
    let mut command = Command::new(resolve_ffprobe_binary(ffmpeg_bin));
    command
        .args(["-hide_banner", "-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0"])
        .arg(path);
    let output = process::output(&mut command).ok()?;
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

/// Held while a preview file, or a group of them, is made. Only one is made at a time:
/// whoever asks for the same meanwhile waits here, and then finds it finished. That also
/// makes it safe that unfinished files have one fixed name, so that a LumaClip that was
/// ended half way leaves nothing behind that piles up.
pub(crate) struct Turn(PathBuf);

static IN_THE_MAKING: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());
static ONE_IS_DONE: Condvar = Condvar::new();

impl Turn {
    pub(crate) fn wait(what: &Path) -> Self {
        let mut making = IN_THE_MAKING.lock().unwrap_or_else(|e| e.into_inner());
        while !making.insert(what.to_path_buf()) {
            making = ONE_IS_DONE.wait(making).unwrap_or_else(|e| e.into_inner());
        }
        Self(what.to_path_buf())
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        IN_THE_MAKING.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.0);
        ONE_IS_DONE.notify_all();
    }
}

pub(crate) fn tmp_path_with_ext(target: &Path, ext: &str) -> PathBuf {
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

pub(crate) fn is_nonempty_file(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|m| m.is_file() && m.len() > 0)
        .unwrap_or(false)
}

pub(crate) fn finalize_tmp_file(tmp_path: &Path, dest_path: &Path) -> Result<()> {
    let len = std::fs::metadata(tmp_path)
        .with_context(|| format!("Missing FFmpeg temp output {}", tmp_path.display()))?
        .len();
    if len == 0 {
        drive::remove(tmp_path);
        return Err(anyhow!(
            "FFmpeg produced empty output file {}",
            dest_path.display()
        ));
    }
    drive::rename(tmp_path, dest_path).map_err(drive::not_finished)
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
    run_ffmpeg(ffmpeg_bin, args, total_duration_secs, cancel, on_progress).map(|_| ())
}

/// What FFmpeg did to keep to a frame rate that was stated.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Evened {
    /// So many times a picture was shown once more, because the next one was not there yet.
    pub repeated: usize,
    /// So many were left out, because the next one was there already.
    pub left_out: usize,
}

impl Evened {
    /// How many pictures were decoded, if `written` of them are in the new file.
    pub(crate) fn decoded(self, written: usize) -> usize {
        (written + self.left_out).saturating_sub(self.repeated)
    }
}

pub(crate) fn run_ffmpeg<F>(
    ffmpeg_bin: &Path,
    args: &[String],
    total_duration_secs: f64,
    cancel: &AtomicBool,
    on_progress: &mut F,
) -> Result<Evened>
where
    F: FnMut(f32),
{
    let mut evened = Evened::default();
    if cancel.load(Ordering::Relaxed) {
        return Err(anyhow!("Export cancelled"));
    }

    let mut command = Command::new(ffmpeg_bin);
    command.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = process::spawn(&mut command)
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
                let Some((name, value)) = line.split_once('=') else { continue };
                match name {
                    "out_time_us" => {
                        if let Ok(us) = value.trim().parse::<f64>() {
                            let frac = (us / 1_000_000.0 / total_duration_secs.max(0.1)).clamp(0.0, 0.99);
                            on_progress(frac as f32);
                        }
                    }
                    "dup_frames" => evened.repeated = value.trim().parse().unwrap_or(evened.repeated),
                    "drop_frames" => evened.left_out = value.trim().parse().unwrap_or(evened.left_out),
                    _ => {}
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
    if !stderr_text.trim().is_empty() {
        // It passes over damage in the input and still reports success.
        tracing::warn!("FFmpeg had complaints but went on: {}", stderr_text.trim());
    }
    Ok(evened)
}

/// Runs FFmpeg with what `args` gives for a route, and by the next one if that fails for a
/// reason that doing less on the graphics card can cure.
pub(crate) fn run_by_route(
    ffmpeg: &Path,
    mut route: Route,
    cancel: &AtomicBool,
    args: impl Fn(Route) -> Vec<String>,
) -> Result<()> {
    loop {
        let mut all: Vec<String> = route.options();
        all.extend(["-y", "-hide_banner", "-loglevel", "error"].map(String::from));
        all.extend(args(route));
        let Err(err) = run_ffmpeg_with_progress_cancellable(ffmpeg, &all, 1.0, cancel, &mut |_| {})
        else {
            return Ok(());
        };
        if cancel.load(Ordering::Relaxed) {
            return Err(err);
        }
        tracing::warn!("FFmpeg with {route:?} failed: {err:#}");
        route = route.after(&format!("{err:#}")).ok_or(err)?;
    }
}

/// Makes the 1080p H.264 film that the editor plays when the window cannot play the
/// recording itself. An HDR clip is shown the way an SDR copy with the usual look comes out
/// ([`LOOK_NATURAL`]), whatever look is chosen later, so this is not the original.
///
/// For a long recording that takes minutes. `stop` ends it at once, and nothing is left.
pub fn generate_preview_proxy(
    mp4_path: &Path,
    proxy_path: &Path,
    is_hdr: bool,
    max_cll: u16,
    ffmpeg_override: Option<&Path>,
    stop: &AtomicBool,
) -> Result<()> {
    let _turn = Turn::wait(proxy_path);
    if is_nonempty_file(proxy_path) {
        return Ok(());
    }
    let ffmpeg = resolve_ffmpeg_binary(ffmpeg_override)?;
    if let Some(parent) = proxy_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp_path = tmp_path_with_ext(proxy_path, "mp4");
    let factor =
        Mp4Index::read(mp4_path).map_or(1.0, |index| frame_rate::ceiling_factor(&index.video, None));
    let ceiling = format!("{:.0}k", 25_000.0 * factor);
    let args = |route: Route| {
        let mut steps = Vec::new();
        if is_hdr {
            steps.push(LOOK_NATURAL.filter(route.card_tonemaps, max_cll));
        }
        steps.push("scale=-2:'min(1080,ih)':flags=bilinear,format=nv12".into());
        let mut args: Vec<String> = vec!["-i".into(), mp4_path.to_string_lossy().into_owned()];
        args.extend(["-map", "0:v:0", "-an", "-vf"].map(String::from));
        args.push(steps.join(","));
        args.extend(
            [
                // Every picture at the time it has in the recording, as in an export.
                "-fps_mode", "passthrough", "-enc_time_base", "1:90000",
                "-c:v", "h264_nvenc", "-preset", "p2", "-rc", "vbr", "-cq", "26", "-b:v", "0",
                "-maxrate", &ceiling, "-bufsize", &ceiling, "-rc-lookahead", "0", "-spatial-aq", "0",
                "-temporal-aq", "0", "-g", "30", "-color_primaries", "bt709", "-color_trc",
                "bt709", "-colorspace", "bt709", "-color_range", "tv", "-movflags", "+faststart",
            ]
            .map(String::from),
        );
        args.push(tmp_path.to_string_lossy().into_owned());
        args
    };
    let route = Route { card_decodes: true, card_tonemaps: is_hdr };
    let made = run_by_route(&ffmpeg, route, stop, args).and_then(|()| {
        // It is kept for as long as the clip, so half a film must not get there.
        let film = Mp4Index::read(&tmp_path)?;
        if film.bytes_needed > std::fs::metadata(&tmp_path)?.len() {
            return Err(anyhow!("The preview film is not complete"));
        }
        finalize_tmp_file(&tmp_path, proxy_path)
    });
    if made.is_err() {
        drive::remove(&tmp_path);
    }
    made
}

fn demux_single_audio_track(
    ffmpeg: &Path,
    mp4_path: &Path,
    m4a_path: &Path,
    idx: usize,
    stop: &AtomicBool,
) -> bool {
    if is_nonempty_file(m4a_path) {
        return true;
    }
    let tmp_path = tmp_path_with_ext(m4a_path, "m4a");
    let mut command = Command::new(ffmpeg);
    command
        .args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(mp4_path)
        .args(["-map", &format!("0:a:{idx}"), "-vn", "-c:a", "copy", "-movflags", "+faststart"])
        .arg(&tmp_path);
    let ok = process::output_unless(stop, &mut command).is_ok_and(|out| out.status.success());
    if !ok || finalize_tmp_file(&tmp_path, m4a_path).is_err() {
        drive::remove(&tmp_path);
        return false;
    }
    true
}

fn compute_peaks_for_m4a(ffmpeg: &Path, m4a_path: &Path, stop: &AtomicBool) -> Result<Vec<f32>> {
    let mut command = Command::new(ffmpeg);
    command
        .args(["-hide_banner", "-loglevel", "error", "-i"])
        .arg(m4a_path)
        .args(["-ac", "1", "-ar", "2000", "-f", "s16le", "pipe:1"]);
    let pcm_out = process::output_unless(stop, &mut command)?;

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
///
/// The whole recording is read for that, and then all of its sound. `stop` ends either, with an
/// error: whatever is there by then belongs to `mp4_path` all the same.
pub fn extract_audio_tracks_and_peaks(
    mp4_path: &Path,
    cache_dir: &Path,
    track_count: usize,
    ffmpeg_override: Option<&Path>,
    stop: &AtomicBool,
) -> Result<Vec<AudioTrackPreview>> {
    let _turn = Turn::wait(&cache_dir.join("peaks.json"));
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

        let multi_ok =
            run_ffmpeg_with_progress_cancellable(&ffmpeg, &args, 1.0, stop, &mut |_| {}).is_ok();

        if multi_ok {
            for (idx, tmp_path, final_path) in tmp_targets {
                if let Err(e) = finalize_tmp_file(&tmp_path, &final_path) {
                    tracing::warn!("Skipping empty/corrupt audio track {idx}: {e:#}");
                    drive::remove(&tmp_path);
                }
            }
        } else {
            for (_, tmp_path, _) in tmp_targets {
                drive::remove(&tmp_path);
            }
            if stop.load(Ordering::Relaxed) {
                return Err(anyhow!("Nobody waits for the sound tracks any more"));
            }
            // Parallel per-track fallback if any stream index was absent
            std::thread::scope(|s| {
                for &idx in &missing_indices {
                    let ff = &ffmpeg;
                    s.spawn(move || {
                        let final_path = cache_dir.join(format!("track_{idx}.m4a"));
                        demux_single_audio_track(ff, mp4_path, &final_path, idx, stop);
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
                    let peaks = compute_peaks_for_m4a(ff, &m4a_path, stop)?;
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
        if std::fs::write(&tmp_peaks, json).is_err() || finalize_tmp_file(&tmp_peaks, &peaks_file).is_err() {
            drive::remove(&tmp_peaks);
        }
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whoever_asks_for_the_same_file_waits_until_it_is_made() {
        let (this, other) = (Path::new("turn/this.jpg"), Path::new("turn/other.jpg"));
        let done = AtomicBool::new(false);
        let first = Turn::wait(this);
        std::thread::scope(|s| {
            let second = s.spawn(|| {
                let _turn = Turn::wait(this);
                assert!(done.load(Ordering::SeqCst), "both made it at the same time");
            });
            // Something else does not have to wait.
            drop(Turn::wait(other));
            std::thread::sleep(Duration::from_millis(30));
            done.store(true, Ordering::SeqCst);
            drop(first);
            second.join().unwrap();
        });
        drop(Turn::wait(this));
    }

    /// Stands in for an FFmpeg that is in the middle of a long recording: half a file is
    /// there, and there is no end to it.
    fn endless_ffmpeg(dir: &Path) -> PathBuf {
        let script = [
            "@echo off",
            ":next",
            "if \"%~2\"==\"\" goto last",
            "shift",
            "goto next",
            ":last",
            "echo half>\"%~1\"",
            ":on",
            "goto on",
        ];
        let program = dir.join("ffmpeg.cmd");
        std::fs::write(&program, script.join("\r\n")).unwrap();
        program
    }

    #[test]
    fn what_nobody_waits_for_any_more_is_stopped_and_leaves_nothing() {
        let dir = std::env::temp_dir().join(format!("lumaclip_stopped_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ffmpeg = endless_ffmpeg(&dir);
        let stopped_at = |half: &str, make: &(dyn Fn(&AtomicBool) -> Result<()> + Sync)| {
            let half = dir.join(half);
            let stop = AtomicBool::new(false);
            std::thread::scope(|s| {
                let making = s.spawn(|| make(&stop));
                for _ in 0..4000 {
                    if is_nonempty_file(&half) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                let is_under_way = is_nonempty_file(&half) && !making.is_finished();
                stop.store(true, Ordering::Relaxed);
                assert!(making.join().unwrap().is_err());
                assert!(is_under_way);
            });
            let left: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
            assert_eq!(left, ["ffmpeg.cmd"]);
            // Asked for in vain: it does not even begin.
            assert!(make(&stop).is_err());
            assert!(!half.exists());
        };
        let clip = Path::new("clip.mp4");
        stopped_at("proxy.tmp.mp4", &|stop| {
            generate_preview_proxy(clip, &dir.join("proxy.mp4"), true, 1000, Some(&ffmpeg), stop)
        });
        stopped_at("track_1.tmp.m4a", &|stop| {
            extract_audio_tracks_and_peaks(clip, &dir, 2, Some(&ffmpeg), stop).map(drop)
        });
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_curves_of_the_sound_are_stopped_as_well_and_no_half_ones_stay() {
        let dir = std::env::temp_dir().join(format!("lumaclip_curves_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // The tracks are there already: what is left to do is reading them, and there is no end
        // to that either.
        let ffmpeg = dir.join("ffmpeg.cmd");
        std::fs::write(&ffmpeg, "@echo off\r\necho some of it\r\n:on\r\ngoto on\r\n").unwrap();
        std::fs::write(dir.join("track_0.m4a"), "sound").unwrap();
        let stop = AtomicBool::new(false);
        std::thread::scope(|s| {
            let clip = Path::new("clip.mp4");
            let making = s.spawn(|| extract_audio_tracks_and_peaks(clip, &dir, 1, Some(&ffmpeg), &stop));
            std::thread::sleep(Duration::from_millis(400));
            assert!(!making.is_finished());
            let since = std::time::Instant::now();
            stop.store(true, Ordering::Relaxed);
            assert!(making.join().unwrap().is_err());
            assert!(since.elapsed() < Duration::from_secs(3), "{:?}", since.elapsed());
        });
        assert!(!dir.join("peaks.json").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn resolve_ffmpeg_and_ffprobe_prefer_sibling_binaries_first() {
        let root = std::env::temp_dir().join(format!("lumaclip_ffmpeg_resolve_{}", std::process::id()));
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
