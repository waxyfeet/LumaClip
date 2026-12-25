//! Single pictures out of a recording: the Library's thumbnails, the editor's strip, and the
//! picture on screen, for the clipboard or as friends will see it.

use crate::clipboard::copy_png_and_dib_to_clipboard;
use crate::ffmpeg::{
    finalize_tmp_file, is_nonempty_file, resolve_ffmpeg_binary, run_by_route, tmp_path_with_ext,
    Turn,
};
use crate::mp4_index::{Frame, Mp4Index, Track};
use crate::tonemap::{ToneMapParams, LOOK_NATURAL};
use crate::{drive, Route};
use anyhow::{anyhow, Context, Result};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Films and picture files write colours down in two different ways, and a picture file does
/// not say which it uses: every program expects the one of old television.
const AS_JPEG: &str = "scale=out_color_matrix=bt601:out_range=pc,format=yuvj420p";
const AS_WEBP: &str = "scale=out_color_matrix=bt601:out_range=tv,format=yuv420p";

static NEVER: AtomicBool = AtomicBool::new(false);

/// Where FFmpeg has to start for its first picture to be the one on screen at `at_ms`. It
/// begins with the first one at or after the time it is given, which is one too late, and
/// finds none at all past the last.
pub(crate) fn seek_to(clip: &Path, at_ms: u64) -> f64 {
    let at = at_ms as f64 / 1000.0;
    let on_screen = Mp4Index::read(clip)
        .ok()
        .and_then(|index| Some(index.video.on_screen(at)?.at - index.starts_at()));
    // A little early, because times in the file are rounded.
    (on_screen.unwrap_or(at) - 0.001).max(0.0)
}

/// Scaled down first: the processor has a hundredth of the pixels left to tone-map.
fn small(width: u32, is_hdr: bool, max_cll: u16) -> String {
    let mut steps = format!("scale={width}:-2:flags=lanczos");
    if is_hdr {
        steps.push(',');
        steps.push_str(&LOOK_NATURAL.filter(false, max_cll));
    }
    steps
}

fn strings<const N: usize>(args: [&str; N]) -> [String; N] {
    args.map(String::from)
}

/// Makes the Library's picture of a clip, 640 wide: the one on screen at `at_ms`, which is
/// `ClipRecord::moment` for whoever calls this.
///
/// All of it runs on the processor, below normal priority, also for HDR clips: a game may be
/// running, and the graphics card's decoder and tone mapper take 400 to 900 MB of its memory
/// to make one picture.
pub fn generate_tonemapped_thumbnail(
    mp4_path: &Path,
    thumb_path: &Path,
    at_ms: u64,
    is_hdr: bool,
    max_cll: u16,
    ffmpeg_override: Option<&Path>,
) -> Result<()> {
    let seek = format!("{:.6}", seek_to(mp4_path, at_ms));
    let steps = format!("{},{AS_WEBP}", small(640, is_hdr, max_cll));
    write_webp(&["-ss", &seek, "-i", &mp4_path.to_string_lossy()], &steps, thumb_path, ffmpeg_override)
}

/// Makes the Library thumbnail (640 wide WebP, like a clip's) of a picture that is already
/// SDR, such as a screenshot's PNG.
pub fn generate_image_thumbnail(
    image_path: &Path,
    thumb_path: &Path,
    ffmpeg_override: Option<&Path>,
) -> Result<()> {
    let steps = small(640, false, 0);
    write_webp(&["-i", &image_path.to_string_lossy()], &steps, thumb_path, ffmpeg_override)
}

fn write_webp(input: &[&str], steps: &str, dest: &Path, ffmpeg_override: Option<&Path>) -> Result<()> {
    let ffmpeg = resolve_ffmpeg_binary(ffmpeg_override)?;
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let _turn = Turn::wait(dest);
    let tmp = tmp_path_with_ext(dest, "webp");
    let made = run_by_route(&ffmpeg, Route::PROCESSOR, &NEVER, |_| {
        let mut args: Vec<String> = input.iter().map(|&arg| arg.into()).collect();
        args.extend(strings(["-an", "-sn", "-dn", "-frames:v", "1", "-vf", steps]));
        args.extend(strings(["-c:v", "libwebp", "-quality", "82", &tmp.to_string_lossy()]));
        args
    })
    .and_then(|()| finalize_tmp_file(&tmp, dest));
    if made.is_err() {
        drive::remove(&tmp);
    }
    made.context("The picture for the Library could not be made")
}

fn strip_file(cache_dir: &Path, number: u64) -> PathBuf {
    cache_dir.join(format!("filmstrip_{number}.jpg"))
}

/// Returns cached filmstrip JPEG paths if all `frame_count` frames already exist on disk.
pub fn try_load_cached_filmstrip_frames(cache_dir: &Path, frame_count: usize) -> Option<Vec<PathBuf>> {
    let files: Vec<PathBuf> = (0..frame_count as u64).map(|n| strip_file(cache_dir, n)).collect();
    files.iter().all(|file| is_nonempty_file(file)).then_some(files)
}

/// One picture for the strip and where in the clip it comes from. A key frame costs a
/// hundredth of a second; any other one can need three seconds of the clip decoded first.
#[derive(Debug, Clone, PartialEq)]
struct StripShot {
    file: PathBuf,
    seek: f64,
    key_frame: bool,
}

/// Makes `frame_count` evenly spaced pictures of the whole clip for the editor's strip
/// (160 wide JPEGs) and returns the number of the one for each place. Where none could be
/// made that is the one next to it, so that the others stay in their places.
pub fn generate_filmstrip_frames(
    mp4_path: &Path,
    cache_dir: &Path,
    duration_ms: u64,
    is_hdr: bool,
    max_cll: u16,
    frame_count: usize,
    ffmpeg_override: Option<&Path>,
) -> Result<Vec<u64>> {
    let count = frame_count.clamp(4, 24);
    let places = 0..count as u64;
    std::fs::create_dir_all(cache_dir)?;
    let _turn = Turn::wait(&cache_dir.join("filmstrip"));
    if try_load_cached_filmstrip_frames(cache_dir, count).is_some() {
        return Ok(places.collect());
    }
    let index = Mp4Index::read(mp4_path).ok();
    let secs = index.as_ref().map_or(duration_ms as f64 / 1000.0, Mp4Index::ends_at).max(0.2);
    let mut shots = whole_strip(index.as_ref(), secs, count, cache_dir);
    shots.retain(|shot| !is_nonempty_file(&shot.file));
    let ffmpeg = resolve_ffmpeg_binary(ffmpeg_override)?;
    make_one_by_one(&ffmpeg, mp4_path, &shots, &small(160, is_hdr, max_cll));

    let made: Vec<u64> =
        places.clone().filter(|&n| is_nonempty_file(&strip_file(cache_dir, n))).collect();
    if made.is_empty() {
        return Err(anyhow!("The pictures for the strip could not be made"));
    }
    Ok(places.filter_map(|place| made.iter().copied().min_by_key(|n| n.abs_diff(place))).collect())
}

/// Each picture stands for an equal piece of the clip: with the key frame nearest to the
/// middle of the piece, or, if it has none, with its first picture, which is the one that
/// needs the least decoded before it.
fn whole_strip(index: Option<&Mp4Index>, secs: f64, count: usize, cache_dir: &Path) -> Vec<StripShot> {
    let apart = secs / count as f64;
    (0..count)
        .map(|n| {
            let at = (n as f64 + 0.5) * apart;
            let near = index.and_then(|index| {
                let away = |frame: &&Frame| (frame.at - at).abs();
                let keys = index.video.shown().iter().filter(|frame| frame.key);
                let key = keys.min_by(|a, b| away(a).total_cmp(&away(b)))?;
                (away(&key) < apart / 2.0).then(|| key.at - index.starts_at())
            });
            StripShot {
                file: strip_file(cache_dir, n as u64),
                seek: near.map_or(at - apart / 2.0, |at| at + 0.001),
                key_frame: near.is_some(),
            }
        })
        .collect()
}

/// A picture of the editor's strip, in the clip's preview folder as `filmstrip_<number>.jpg`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StripFrame {
    /// When it is on screen, not when it was asked for.
    pub at_ms: u64,
    pub number: u64,
}

/// The most pictures one part of a strip gets.
const MOST_OF_A_PART: usize = 40;
/// Pictures of a part are numbered from here up, by the second they show, so that they never
/// meet those of the whole clip and the next part finds the ones it shares with this one.
const PART_NUMBERS_FROM: u64 = 1000;

/// Makes the pictures for the strip when it shows only a part of the clip: one for each key
/// frame, which a recording has every three seconds, but at most one a second and at most 40.
/// The first is the last one at or before `from_ms`, so it can lie a little before the part.
/// A clip from elsewhere can have fewer key frames, and then gets fewer pictures.
pub fn generate_filmstrip_part(
    mp4_path: &Path,
    cache_dir: &Path,
    from_ms: u64,
    to_ms: u64,
    is_hdr: bool,
    max_cll: u16,
    ffmpeg_override: Option<&Path>,
) -> Result<Vec<StripFrame>> {
    let index = match Mp4Index::read(mp4_path) {
        Ok(index) => index,
        Err(err) => {
            tracing::warn!("No strip pictures for a part of {}: {err:#}", mp4_path.display());
            return Ok(Vec::new());
        }
    };
    let keys: Vec<&Frame> = index.video.shown().iter().filter(|frame| frame.key).collect();
    let chosen = part_of_strip(&index.video, from_ms as f64 / 1000.0, to_ms as f64 / 1000.0);
    let number = |frame: &Frame| PART_NUMBERS_FROM + frame.at as u64;

    std::fs::create_dir_all(cache_dir)?;
    let _turn = Turn::wait(&cache_dir.join("filmstrip"));
    let missing = |frame: &&&Frame| !is_nonempty_file(&strip_file(cache_dir, number(frame)));
    let mut to_do: Vec<&Frame> = chosen.iter().filter(missing).copied().collect();
    if let (Some(first), Some(last)) = (to_do.first(), to_do.last()) {
        let ffmpeg = resolve_ffmpeg_binary(ffmpeg_override)?;
        let steps = small(160, is_hdr, max_cll);
        let place = |frame: &Frame| keys.iter().position(|key| key.at == frame.at).unwrap_or(0);
        let passed_over = place(last) - place(first) + 1 - to_do.len();
        // One run that decodes a few key frames too many is quicker than one run for each.
        if passed_over < 4 * to_do.len() {
            let places: Vec<usize> = to_do.iter().map(|frame| place(frame) - place(first)).collect();
            let files: Vec<PathBuf> =
                to_do.iter().map(|frame| strip_file(cache_dir, number(frame))).collect();
            let seek = first.at - index.starts_at() + 0.001;
            if let Err(err) = make_together(&ffmpeg, mp4_path, seek, &places, &files, &steps) {
                tracing::warn!("Making the strip's pictures one by one: {err:#}");
            }
            to_do.retain(|frame| missing(&frame));
        }
        let shots: Vec<StripShot> = to_do
            .iter()
            .map(|frame| StripShot {
                file: strip_file(cache_dir, number(frame)),
                seek: frame.at - index.starts_at() + 0.001,
                key_frame: true,
            })
            .collect();
        make_one_by_one(&ffmpeg, mp4_path, &shots, &steps);
    }
    Ok(chosen
        .into_iter()
        .filter(|frame| !missing(&frame))
        .map(|frame| StripFrame { at_ms: (frame.at * 1000.0).round() as u64, number: number(frame) })
        .collect())
}

/// The key frames that stand for the part between `from` and `to` (seconds).
fn part_of_strip(video: &Track, from: f64, to: f64) -> Vec<&Frame> {
    let mut one_a_second: Vec<&Frame> = video.shown().iter().filter(|frame| frame.key).collect();
    one_a_second.dedup_by_key(|frame| frame.at as u64);
    let start = one_a_second.partition_point(|frame| frame.at <= from).saturating_sub(1);
    let end = one_a_second.partition_point(|frame| frame.at < to);
    let part = &one_a_second[start..end.max(start)];
    if part.len() <= MOST_OF_A_PART {
        return part.to_vec();
    }
    (0..MOST_OF_A_PART).map(|n| part[n * (part.len() - 1) / (MOST_OF_A_PART - 1)]).collect()
}

/// Decodes only key frames, starting with the one at or before `seek`. Without these options
/// FFmpeg would still go through everything before the time it was given.
fn from_key_frame(seek: f64, clip: &Path) -> Vec<String> {
    let mut args = Vec::from(strings(["-noaccurate_seek", "-skip_frame", "nokey"]));
    args.extend(strings(["-discard:v", "nokey", "-ss", &format!("{seek:.6}")]));
    args.extend(strings(["-i", &clip.to_string_lossy(), "-fps_mode", "passthrough"]));
    args
}

/// One FFmpeg run for several key frames: `places` counts them from the one at `seek`.
fn make_together(
    ffmpeg: &Path,
    clip: &Path,
    seek: f64,
    places: &[usize],
    files: &[PathBuf],
    steps: &str,
) -> Result<()> {
    let tmp = |n: &str| files[0].with_file_name(format!("filmstrip_part{n}.tmp.jpg"));
    let picked: Vec<String> = places.iter().map(|place| format!("eq(n,{place})")).collect();
    // FFmpeg puts the number where the "%d" is, and reads "%%" as one "%".
    let folder = files[0].parent().unwrap_or(Path::new("")).to_string_lossy().replace('%', "%%");
    let pattern = Path::new(&folder).join("filmstrip_part%d.tmp.jpg");
    let made = run_by_route(ffmpeg, Route::PROCESSOR, &NEVER, |_| {
        let mut args = from_key_frame(seek, clip);
        args.extend(strings(["-map", "0:v:0", "-frames:v", &places.len().to_string(), "-vf"]));
        args.push(format!("select='{}',{steps},{AS_JPEG}", picked.join("+")));
        args.extend(strings(["-q:v", "6", &pattern.to_string_lossy()]));
        args
    });
    // One that is not there means that a key frame could not be decoded, and from there on
    // the numbers no longer say which picture is which.
    let all_there = made.is_ok() && is_nonempty_file(&tmp(&files.len().to_string()));
    for (n, file) in files.iter().enumerate() {
        let tmp = tmp(&(n + 1).to_string());
        if !all_there || finalize_tmp_file(&tmp, file).is_err() {
            drive::remove(&tmp);
        }
    }
    made?;
    all_there.then_some(()).context("a key frame is missing")
}

/// One FFmpeg run for each picture, two at a time. One that cannot be made is left out.
fn make_one_by_one(ffmpeg: &Path, clip: &Path, shots: &[StripShot], steps: &str) {
    let make = |shot: &StripShot| {
        let tmp = tmp_path_with_ext(&shot.file, "jpg");
        let made = run_by_route(ffmpeg, Route::PROCESSOR, &NEVER, |_| {
            let mut args = if shot.key_frame {
                from_key_frame(shot.seek, clip)
            } else {
                strings(["-ss", &format!("{:.6}", shot.seek), "-i", &clip.to_string_lossy()]).into()
            };
            args.extend(strings(["-map", "0:v:0", "-frames:v", "1", "-vf"]));
            args.push(format!("{steps},{AS_JPEG}"));
            args.extend(strings(["-q:v", "6", "-update", "1", &tmp.to_string_lossy()]));
            args
        });
        if made.and_then(|()| finalize_tmp_file(&tmp, &shot.file)).is_err() {
            drive::remove(&tmp);
        }
    };
    std::thread::scope(|s| {
        for half in shots.chunks(shots.len().div_ceil(2).max(1)) {
            s.spawn(move || half.iter().for_each(make));
        }
    });
}

/// Writes the picture on screen at `at_ms` to `jpeg` the way an SDR copy of the clip shows
/// it: decoded, tone-mapped (`tone`, for an HDR clip) and scaled like an export of at most
/// 1080 lines. `cancel` ends it early with an error.
#[allow(clippy::too_many_arguments)]
pub fn render_sdr_still(
    mp4_path: &Path,
    at_ms: u64,
    is_hdr: bool,
    max_cll: u16,
    tone: &ToneMapParams,
    jpeg: &Path,
    cancel: &AtomicBool,
    ffmpeg_override: Option<&Path>,
) -> Result<()> {
    let ffmpeg = resolve_ffmpeg_binary(ffmpeg_override)?;
    if let Some(parent) = jpeg.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let _turn = Turn::wait(jpeg);
    let seek = format!("{:.6}", seek_to(mp4_path, at_ms));
    let tmp = tmp_path_with_ext(jpeg, "jpg");
    let route = Route { card_decodes: true, card_tonemaps: is_hdr };
    let made = run_by_route(&ffmpeg, route, cancel, |route| {
        let mut steps = Vec::new();
        if is_hdr {
            steps.push(tone.filter(route.card_tonemaps, max_cll));
        }
        // The lines of an upright picture are its short side.
        steps.push("scale='if(gt(ih,iw),min(1080,iw),-2)':'if(gt(ih,iw),-2,min(1080,ih))':flags=lanczos".into());
        steps.push(AS_JPEG.into());
        let mut args = Vec::from(strings(["-ss", &seek, "-i", &mp4_path.to_string_lossy()]));
        args.extend(strings(["-map", "0:v:0", "-frames:v", "1", "-vf", &steps.join(",")]));
        args.extend(strings(["-q:v", "2", "-update", "1", &tmp.to_string_lossy()]));
        args
    })
    .and_then(|()| finalize_tmp_file(&tmp, jpeg));
    if made.is_err() {
        drive::remove(&tmp);
    }
    made
}

/// Copies the picture on screen at `timestamp_ms` (tone-mapped if HDR, optionally cropped) to
/// the Windows clipboard as both PNG and CF_DIB.
pub fn grab_still_frame_to_clipboard(
    mp4_path: &Path,
    timestamp_ms: u64,
    is_hdr: bool,
    max_cll: u16,
    tonemap: &ToneMapParams,
    crop_filter: Option<&str>,
    ffmpeg_override: Option<&Path>,
) -> Result<()> {
    static COUNT: AtomicU64 = AtomicU64::new(1);
    let uid = format!("{}_{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed));
    let png = std::env::temp_dir().join(format!("lumaclip_still_{uid}.png"));
    let bmp = png.with_extension("bmp");
    let ffmpeg = resolve_ffmpeg_binary(ffmpeg_override)?;
    let seek = seek_to(mp4_path, timestamp_ms);
    let route = Route { card_decodes: true, card_tonemaps: is_hdr };
    let copied = run_by_route(&ffmpeg, route, &NEVER, |route| {
        let tone = is_hdr.then(|| tonemap.filter(route.card_tonemaps, max_cll));
        still_args(mp4_path, seek, tone, crop_filter, &png, &bmp)
    })
    .and_then(|()| {
        let png_bytes = std::fs::read(&png).context("The picture is missing")?;
        let bmp_bytes = std::fs::read(&bmp).context("The picture is missing")?;
        copy_png_and_dib_to_clipboard(&png_bytes, &bmp_bytes)
    });
    drive::remove(&png);
    drive::remove(&bmp);
    copied
}

/// Eight bits a colour are stated for both files: a ten-bit recording would otherwise give a
/// PNG with sixteen, which some programs cannot paste.
pub(crate) fn still_args(
    clip: &Path,
    seek: f64,
    tone: Option<String>,
    crop: Option<&str>,
    png: &Path,
    bmp: &Path,
) -> Vec<String> {
    let mut steps: Vec<String> = tone.into_iter().collect();
    steps.extend(crop.filter(|crop| !crop.trim().is_empty()).map(String::from));
    steps.push("split[png][bmp]".into());
    let mut args = Vec::from(strings(["-ss", &format!("{seek:.6}"), "-i", &clip.to_string_lossy()]));
    args.extend(strings(["-filter_complex", &format!("[0:v:0]{}", steps.join(","))]));
    for (label, format, file) in [("[png]", "rgb24", png), ("[bmp]", "bgr24", bmp)] {
        args.extend(strings(["-map", label, "-frames:v", "1", "-pix_fmt", format]));
        args.extend(strings(["-update", "1", &file.to_string_lossy()]));
    }
    args
}
