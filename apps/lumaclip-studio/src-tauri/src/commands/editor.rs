//! Commands that get a clip ready for the editor: sound lanes, filmstrip, previews, stills.

use super::exports::cached_supports_av1_hw;
use crate::*;
use lumaclip_export::{generate_filmstrip_part, render_sdr_still};
use std::sync::{Condvar, MutexGuard};
use std::time::{Duration, Instant};

fn clip_by_id(state: &StudioState, clip_id: &str) -> Result<ClipRecord, String> {
    validate_safe_id(clip_id, "clip_id")?;
    clip_in(&state.db, clip_id)
}

fn clip_in(db: &Mutex<ClipCatalog>, clip_id: &str) -> Result<ClipRecord, String> {
    let db = db.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
    db.get_clip(clip_id)
        .map_err(|e| format!("{e:#}"))?
        .ok_or_else(|| "This clip is no longer in the Library.".to_string())
}

/// Names the very file that a clip has now. What is prepared of it for the editor lies in a
/// folder of this name, and is asked for by it: what was made of a recording that has been
/// replaced since can never be taken for the new one.
pub(crate) fn version_of(clip: &ClipRecord) -> String {
    // The file itself is asked: somebody can have put another one there.
    let bytes = std::fs::metadata(&clip.file_path).map_or(clip.file_size_bytes, |file| file.len());
    format!("{bytes}-{}", clip.duration_ms)
}

/// The same as far as the Library knows, which is nearly always right.
pub(crate) fn listed_version_of(clip: &ClipRecord) -> String {
    format!("{}-{}", clip.file_size_bytes, clip.duration_ms)
}

/// Where that lies which is prepared of this version of a clip.
pub(crate) fn prepared_in(paths: &LumaClipPaths, clip_id: &str, version: &str) -> PathBuf {
    paths.previews_dir.join(clip_id).join(version)
}

/// What is made of a clip only when the window asks for it. For a long recording the film and
/// the sound take minutes, and take from the game that runs meanwhile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Slow {
    /// The film for normal screens.
    Film,
    /// The sound tracks one by one.
    Sound,
    /// Those of the strip. They take seconds, and the window does not stop them.
    #[serde(skip)]
    Pictures,
}

/// Somebody who makes one of these, or waits until he may.
struct Maker {
    what: Slow,
    clip_id: String,
    is_at_work: AtomicBool,
    /// Ends the work.
    stop: AtomicBool,
    /// Nobody in the window waits for it any more.
    is_given_up: AtomicBool,
}

struct Makers {
    all: Vec<Arc<Maker>>,
    /// The clips that are [`LeftAlone`].
    left_alone: Vec<String>,
}

static MAKERS_CHANGED: Condvar = Condvar::new();

fn makers() -> MutexGuard<'static, Makers> {
    static MAKERS: Mutex<Makers> = Mutex::new(Makers { all: Vec::new(), left_alone: Vec::new() });
    MAKERS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Makes something of a clip. `make` gets the clip as the Library has it by then, and a switch
/// that ends the work. What had to end because the recording was about to be replaced is made
/// anew when that is over, of the file that is there then.
pub(crate) fn make_of<T>(
    what: Slow,
    clip_id: &str,
    clip: impl Fn() -> Result<ClipRecord, String>,
    make: impl Fn(&ClipRecord, &AtomicBool) -> Result<T, String>,
) -> Result<T, String> {
    /// Off the list also after a crash: nobody shall wait for it then.
    struct Listed(Arc<Maker>);
    impl Drop for Listed {
        fn drop(&mut self) {
            makers().all.retain(|other| !Arc::ptr_eq(other, &self.0));
            MAKERS_CHANGED.notify_all();
        }
    }
    let listed = Listed(Arc::new(Maker {
        what,
        clip_id: clip_id.into(),
        is_at_work: AtomicBool::new(false),
        stop: AtomicBool::new(false),
        is_given_up: AtomicBool::new(false),
    }));
    let me = &listed.0;
    makers().all.push(Arc::clone(me));
    loop {
        let mut now = makers();
        while now.left_alone.iter().any(|id| id == clip_id) && !me.is_given_up.load(Ordering::Relaxed) {
            now = MAKERS_CHANGED.wait(now).unwrap_or_else(|e| e.into_inner());
        }
        if me.is_given_up.load(Ordering::Relaxed) {
            return Err("Nobody waits for this any more.".into());
        }
        me.stop.store(false, Ordering::Relaxed);
        me.is_at_work.store(true, Ordering::Relaxed);
        drop(now);
        let made = clip().and_then(|clip| make(&clip, &me.stop));
        let _now = makers();
        me.is_at_work.store(false, Ordering::Relaxed);
        MAKERS_CHANGED.notify_all();
        if !me.stop.load(Ordering::Relaxed) || me.is_given_up.load(Ordering::Relaxed) {
            return made;
        }
    }
}

/// For as long as this is there, nothing is made of the clip.
pub(crate) struct LeftAlone(String);

/// An FFmpeg that is told to end is gone within a tenth of a second.
const ENDS_WITHIN: Duration = Duration::from_secs(10);

/// Ends what is being made of a clip and waits until it has ended. Windows does not let a file
/// be replaced that somebody reads, and what is made while it is replaced belongs to neither.
pub(crate) fn leave_alone(clip_id: &str, cancel: &AtomicBool) -> LeftAlone {
    let mut now = makers();
    now.left_alone.push(clip_id.into());
    let left_alone = LeftAlone(clip_id.into());
    let until = Instant::now() + ENDS_WITHIN;
    loop {
        let at_work = |maker: &&Arc<Maker>| maker.clip_id == clip_id && maker.is_at_work.load(Ordering::Relaxed);
        let left = now.all.iter().filter(at_work).inspect(|maker| maker.stop.store(true, Ordering::Relaxed)).count();
        if left == 0 || cancel.load(Ordering::Relaxed) || Instant::now() > until {
            return left_alone;
        }
        let waited = MAKERS_CHANGED.wait_timeout(now, Duration::from_millis(50));
        now = waited.unwrap_or_else(|e| e.into_inner()).0;
    }
}

impl Drop for LeftAlone {
    fn drop(&mut self) {
        let mut now = makers();
        if let Some(at) = now.left_alone.iter().position(|id| *id == self.0) {
            now.left_alone.swap_remove(at);
        }
        MAKERS_CHANGED.notify_all();
    }
}

fn stop_where(is_meant: impl Fn(Slow, &str) -> bool) {
    for maker in makers().all.iter().filter(|maker| is_meant(maker.what, &maker.clip_id)) {
        maker.is_given_up.store(true, Ordering::Relaxed);
        maker.stop.store(true, Ordering::Relaxed);
    }
    MAKERS_CHANGED.notify_all();
}

/// Nobody in the window waits for it any more.
#[tauri::command]
pub(crate) fn stop_making(what: Slow, clip_id: String) {
    stop_where(|made, made_for| made == what && made_for == clip_id);
}

/// The window is gone, and with it everybody who waited.
pub(crate) fn stop_making_anything() {
    stop_where(|_, _| true);
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct PreparedEditorBundle {
    pub(crate) clip: ClipRecord,
    pub(crate) video_url: String,
    pub(crate) proxy_url: Option<String>,
    pub(crate) audio_tracks: Vec<PreparedAudioLane>,
    pub(crate) audio_ready: bool,
    pub(crate) filmstrip_urls: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct PreparedAudioLane {
    pub(crate) track_index: u8,
    pub(crate) name: String,
    pub(crate) audio_url: String,
    pub(crate) peaks: Vec<f32>,
}

/// How many audio lanes the editor shows for `clip`. The Library knows that for the clips
/// it has track details of. Without them (a row from an early version, or a clip saved
/// with every lane muted, which has no audio at all) the file is asked. The editor used to
/// assume exactly one lane: it then tried, on every opening, to extract audio that a clip
/// without sound does not have, and showed only the first lane of an old clip with
/// several. `ffmpeg_override` is only asked for when the file has to be looked at.
/// Unknown (ffprobe missing or failing) stays one.
pub(crate) fn editor_track_count(
    clip: &ClipRecord,
    ffmpeg_override: impl FnOnce() -> Option<PathBuf>,
) -> usize {
    if !clip.tracks.is_empty() {
        return clip.tracks.len();
    }
    resolve_ffmpeg_binary(ffmpeg_override().as_deref())
        .ok()
        .and_then(|ffmpeg| count_audio_streams(&ffmpeg, &clip.file_path))
        .unwrap_or(1)
}

pub(crate) fn build_audio_lanes_from_previews(
    clip: &ClipRecord,
    media_base: &str,
    version: &str,
    extracted: Vec<AudioTrackPreview>,
) -> Vec<PreparedAudioLane> {
    extracted
        .into_iter()
        .map(|t| {
            let name = clip
                .tracks
                .get(t.track_index as usize)
                .map(|m| m.name.clone())
                .unwrap_or_else(|| format!("Track {}", t.track_index + 1));
            PreparedAudioLane {
                track_index: t.track_index,
                name,
                audio_url: format!("{media_base}/audio/{}/{}?v={version}", clip.id, t.track_index),
                peaks: t.peaks,
            }
        })
        .collect()
}

#[tauri::command]
pub(crate) async fn prepare_clip_editor(
    state: State<'_, StudioState>,
    clip_id: String,
) -> Result<PreparedEditorBundle, String> {
    validate_safe_id(&clip_id, "clip_id")?;
    let paths = state.paths.clone();
    let media_base = state.media_base.clone();
    let db_arc = Arc::clone(&state.db);

    tokio::task::spawn_blocking(move || -> Result<PreparedEditorBundle, String> {
        let clip = {
            let db = db_arc.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
            db.get_clip(&clip_id)
                .map_err(|e| format!("{e:#}"))?
                .ok_or_else(|| format!("Clip {clip_id} not found"))?
        };

        if !clip.file_path.is_file() {
            // A drive that is not connected is not a deleted clip: say which, so the next
            // step (plug it back in) is obvious.
            return Err(match ClipCatalog::unreachable_location(&clip.file_path) {
                Some(UnreachablePlace { place, is_drive: true }) => format!(
                    "this clip is on {place}, which is not connected right now. Reconnect it and try again."
                ),
                Some(UnreachablePlace { place, is_drive: false }) => format!(
                    "this clip's folder was not found: {place}. It may have been moved, renamed or deleted."
                ),
                None => format!(
                    "Clip video file is missing from disk: {}",
                    clip.file_path.display()
                ),
            });
        }

        let version = version_of(&clip);
        let cache_dir = prepared_in(&paths, &clip.id, &version);
        let has_film = cache_dir.join("proxy.mp4").is_file();
        let proxy_url = has_film.then(|| format!("{media_base}/proxy/{}?v={version}", clip.id));
        let video_url = format!(
            "{media_base}/video/{}?v={}",
            clip.id, clip.file_size_bytes
        );

        let track_count = editor_track_count(&clip, || {
            load_config_for(&paths).ok().and_then(|cfg| cfg.ffmpeg_path)
        });
        let (audio_tracks, audio_ready) =
            if track_count == 0 {
                // No audio in the file: no lane to show and nothing to prepare.
                (Vec::new(), true)
            } else if let Some(cached) =
                try_load_cached_audio_tracks_and_peaks(&cache_dir, track_count)
            {
                (build_audio_lanes_from_previews(&clip, &media_base, &version, cached), true)
            } else {
                let stubs = if clip.tracks.is_empty() {
                    (0..track_count)
                        .map(|idx| PreparedAudioLane {
                            track_index: idx as u8,
                            // The name `build_audio_lanes_from_previews` gives it too.
                            name: format!("Track {}", idx + 1),
                            audio_url: String::new(),
                            peaks: Vec::new(),
                        })
                        .collect()
                } else {
                    clip.tracks
                        .iter()
                        .map(|t| PreparedAudioLane {
                            track_index: t.index,
                            name: t.name.clone(),
                            audio_url: String::new(),
                            peaks: Vec::new(),
                        })
                        .collect()
                };
                (stubs, false)
            };

        let filmstrip_urls = try_load_cached_filmstrip_frames(&cache_dir, 12)
            .map(|frames| {
                (0..frames.len())
                    .map(|idx| format!("{media_base}/filmstrip/{}/{idx}?v={version}", clip.id))
                    .collect()
            })
            .unwrap_or_default();

        Ok(PreparedEditorBundle {
            clip,
            video_url,
            proxy_url,
            audio_tracks,
            audio_ready,
            filmstrip_urls,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn prepare_editor_audio(
    state: State<'_, StudioState>,
    clip_id: String,
) -> Result<Vec<PreparedAudioLane>, String> {
    validate_safe_id(&clip_id, "clip_id")?;
    let db = Arc::clone(&state.db);
    let paths = state.paths.clone();
    let media_base = state.media_base.clone();
    let cfg = load_config_for(&paths)?;

    tokio::task::spawn_blocking(move || -> Result<Vec<PreparedAudioLane>, String> {
        make_of(Slow::Sound, &clip_id, || clip_in(&db, &clip_id), |clip, stop| {
            let track_count = editor_track_count(clip, || cfg.ffmpeg_path.clone());
            if track_count == 0 {
                return Ok(Vec::new());
            }
            let version = version_of(clip);
            let extracted = extract_audio_tracks_and_peaks(
                &clip.file_path,
                &prepared_in(&paths, &clip.id, &version),
                track_count,
                cfg.ffmpeg_path.as_deref(),
                stop,
            )
            .map_err(|e| format!("Audio demux failed: {e:#}"))?;
            Ok(build_audio_lanes_from_previews(clip, &media_base, &version, extracted))
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn prepare_editor_filmstrip(
    state: State<'_, StudioState>,
    clip_id: String,
) -> Result<Vec<String>, String> {
    validate_safe_id(&clip_id, "clip_id")?;
    let db = Arc::clone(&state.db);
    let paths = state.paths.clone();
    let media_base = state.media_base.clone();
    let cfg = load_config_for(&paths)?;

    tokio::task::spawn_blocking(move || -> Result<Vec<String>, String> {
        make_of(Slow::Pictures, &clip_id, || clip_in(&db, &clip_id), |clip, stop| {
            let version = version_of(clip);
            let numbers = generate_filmstrip_frames(
                &clip.file_path,
                &prepared_in(&paths, &clip.id, &version),
                clip.duration_ms,
                clip.is_hdr,
                clip.hdr_stats.max_cll,
                12,
                cfg.ffmpeg_path.as_deref(),
                stop,
            )
            .map_err(|e| format!("Filmstrip generation failed: {e:#}"))?;
            let url = |number: u64| format!("{media_base}/filmstrip/{}/{number}?v={version}", clip.id);
            Ok(numbers.into_iter().map(url).collect())
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// A picture for the editor's strip.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct StripPicture {
    /// When it is on screen in the clip.
    pub(crate) at_ms: u64,
    pub(crate) url: String,
}

/// Pictures for the strip when it shows only a part of the clip, in order: about one every
/// three seconds and at most 40. The first can lie a little before `from_ms`, and a clip that
/// LumaClip did not record can have fewer, or none.
#[tauri::command]
pub(crate) async fn prepare_filmstrip_part(
    state: State<'_, StudioState>,
    clip_id: String,
    from_ms: u64,
    to_ms: u64,
) -> Result<Vec<StripPicture>, String> {
    validate_safe_id(&clip_id, "clip_id")?;
    let db = Arc::clone(&state.db);
    let paths = state.paths.clone();
    let media_base = state.media_base.clone();
    let ffmpeg = state.recorder.config.read().ffmpeg_path.clone();
    tokio::task::spawn_blocking(move || -> Result<Vec<StripPicture>, String> {
        make_of(Slow::Pictures, &clip_id, || clip_in(&db, &clip_id), |clip, stop| {
            let version = version_of(clip);
            let frames = generate_filmstrip_part(
                &clip.file_path,
                &prepared_in(&paths, &clip.id, &version),
                from_ms,
                to_ms,
                clip.is_hdr,
                clip.hdr_stats.max_cll,
                ffmpeg.as_deref(),
                stop,
            )
            .map_err(|e| format!("The pictures for the strip could not be made: {e:#}"))?;
            Ok(frames
                .into_iter()
                .map(|frame| StripPicture {
                    at_ms: frame.at_ms,
                    url: format!("{media_base}/filmstrip/{}/{}?v={version}", clip.id, frame.number),
                })
                .collect())
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn generate_hdr_preview_proxy(
    state: State<'_, StudioState>,
    clip_id: String,
) -> Result<String, String> {
    validate_safe_id(&clip_id, "clip_id")?;
    let db = Arc::clone(&state.db);
    let paths = state.paths.clone();
    let media_base = state.media_base.clone();
    let cfg = load_config_for(&paths)?;

    tokio::task::spawn_blocking(move || -> Result<String, String> {
        make_of(Slow::Film, &clip_id, || clip_in(&db, &clip_id), |clip, stop| {
            let version = version_of(clip);
            let film = prepared_in(&paths, &clip.id, &version).join("proxy.mp4");
            let (peak, ffmpeg) = (clip.hdr_stats.max_cll, cfg.ffmpeg_path.as_deref());
            generate_preview_proxy(&clip.file_path, &film, clip.is_hdr, peak, ffmpeg, stop)
                .map_err(|e| format!("Preview proxy failed: {e:#}"))?;
            Ok(format!("{media_base}/proxy/{}?v={version}", clip.id))
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn grab_still_frame(
    state: State<'_, StudioState>,
    clip_id: String,
    timestamp_ms: u64,
    tonemap: ToneMapParams,
    crop: Option<CropSettings>,
) -> Result<(), String> {
    let clip = clip_by_id(&state, &clip_id)?;
    let cfg = load_config_for(&state.paths)?;

    let crop_filter = crop
        .as_ref()
        .and_then(|c| compute_crop_rect(clip.width, clip.height, c))
        .map(|(w, h, x, y)| format!("crop={w}:{h}:{x}:{y}"));

    tokio::task::spawn_blocking(move || {
        grab_still_frame_to_clipboard(
            &clip.file_path,
            timestamp_ms,
            clip.is_hdr,
            clip.hdr_stats.max_cll,
            &tonemap,
            crop_filter.as_deref(),
            cfg.ffmpeg_path.as_deref(),
        )
        .map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) fn default_tonemap_params() -> ToneMapParams {
    ToneMapParams::default()
}

/// What a copy of a given length would look like, for the length buttons.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct LengthPlan {
    pub(crate) secs: f64,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) fps: u32,
    pub(crate) estimated_size_bytes: u64,
    pub(crate) fits: bool,
    pub(crate) soft: bool,
    /// The longest length that is better: it fits at all, or it is no longer soft, or it gets
    /// more frames or a larger picture. `None` when this is the best there is.
    pub(crate) better: Option<BetterLength>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub(crate) struct BetterLength {
    pub(crate) secs: f64,
    /// The number the picture goes by: 1080 for 1920 x 1080 and for 1080 x 1920.
    pub(crate) height: u32,
    pub(crate) fps: u32,
}

/// How good a copy looks, the best one the largest: whether it fits at all, whether it is
/// sharp, its frame rate, its size. In this order they get worse as a copy gets longer.
fn look(plan: &DiscordFitPlan) -> (bool, bool, u32, u32) {
    let side = plan.out_width.min(plan.out_height);
    (plan.fits_limit, !plan.below_sharpness_floor, plan.out_fps, side)
}

/// `plan` gives the plan for a length in seconds.
fn length_plan(secs: f64, plan: impl Fn(f64) -> DiscordFitPlan) -> LengthPlan {
    let now = plan(secs);
    // In hundredths of a second, which is what the window can show and set.
    let look_at = |length: u32| look(&plan(f64::from(length) / 100.0));
    let is_better = |length: u32| look_at(length) > look(&now);
    // Down in small steps, for a shorter copy is not always the better one: where the sound
    // is given more, the picture gets a little less.
    let mut same = (secs * 100.0).ceil() as u32;
    let mut better = None;
    while better.is_none() && same > 100 {
        let shorter = (same - same / 200 - 1).max(100);
        if is_better(shorter) {
            better = Some(shorter);
        } else {
            same = shorter;
        }
    }
    let better = better.map(|mut better| {
        while same - better > 1 {
            let middle = (better + same) / 2;
            if is_better(middle) {
                better = middle;
            } else {
                same = middle;
            }
        }
        let (.., fps, height) = look_at(better);
        BetterLength { secs: f64::from(better) / 100.0, height, fps }
    });
    LengthPlan {
        secs,
        width: now.out_width,
        height: now.out_height,
        fps: now.out_fps,
        estimated_size_bytes: now.estimated_size_bytes,
        fits: now.fits_limit,
        soft: now.below_sharpness_floor,
        better,
    }
}

/// The plan for each of `seconds` (output seconds, after cuts and speed) of a clip at
/// `limit_mb`, with the crop that would be applied.
#[tauri::command]
pub(crate) async fn plan_discord_lengths(
    state: State<'_, StudioState>,
    clip_id: String,
    seconds: Vec<f64>,
    limit_mb: u32,
    crop: Option<CropSettings>,
) -> Result<Vec<LengthPlan>, String> {
    let clip = clip_by_id(&state, &clip_id)?;
    let wants_av1 = state.recorder.config.read().upload.default_discord_use_av1;
    // Asking what the graphics card can do takes a while the first time.
    tokio::task::spawn_blocking(move || {
        let use_av1 = wants_av1 && cached_supports_av1_hw();
        let (width, height) = crop
            .as_ref()
            .and_then(|crop| compute_crop_rect(clip.width, clip.height, crop))
            .map_or((clip.width, clip.height), |(w, h, _, _)| (w, h));
        seconds
            .into_iter()
            .map(|secs| {
                length_plan(secs, |secs| {
                    compute_discord_fit_plan(limit_mb, secs, width, height, clip.fps, use_av1)
                })
            })
            .collect()
    })
    .await
    .map_err(|e| e.to_string())
}

/// Ends the picture that is being made when another one is asked for.
static NEWEST_STILL: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);

/// The frame at `at_ms` of the clip exactly as a copy for a normal screen shows it, made
/// by the exporter itself. Returns the address of the picture. There is one for each clip:
/// load it before asking for the next. A question that comes while the last one is still
/// being answered ends that one, with an error that is not worth showing.
#[tauri::command]
pub(crate) async fn render_friend_still(
    state: State<'_, StudioState>,
    clip_id: String,
    at_ms: u64,
    tone: ToneMapParams,
) -> Result<String, String> {
    let clip = clip_by_id(&state, &clip_id)?;
    let picture = state.paths.friend_still(&clip.id);
    let ffmpeg = state.recorder.config.read().ffmpeg_path.clone();
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut newest = NEWEST_STILL.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(older) = newest.replace(Arc::clone(&cancel)) {
            older.store(true, Ordering::Relaxed);
        }
    }
    let media_base = state.media_base.clone();
    tokio::task::spawn_blocking(move || {
        render_sdr_still(
            &clip.file_path,
            at_ms,
            clip.is_hdr,
            clip.hdr_stats.max_cll,
            &tone,
            &picture,
            &cancel,
            ffmpeg.as_deref(),
        )
        .map_err(|e| {
            if cancel.load(Ordering::Relaxed) {
                return "Another picture was asked for.".to_string();
            }
            tracing::warn!("No picture of {} at {at_ms} ms: {e:#}", clip.file_path.display());
            "The exact picture could not be made from this clip.".to_string()
        })?;
        let made_at = chrono::Utc::now().timestamp_millis();
        Ok(format!("{media_base}/friend/{}?v={made_at}", clip.id))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a_moment() {
        std::thread::sleep(Duration::from_millis(2));
    }

    fn makers_at_work(clip_id: &str) -> usize {
        let at_work = |maker: &&Arc<Maker>| maker.clip_id == clip_id && maker.is_at_work.load(Ordering::Relaxed);
        makers().all.iter().filter(at_work).count()
    }

    #[test]
    fn only_what_nobody_waits_for_is_stopped() {
        /// Goes on until it is stopped; an error when nobody does.
        fn begin(what: Slow, clip_id: &'static str) -> std::thread::JoinHandle<Result<(), String>> {
            let before = makers_at_work(clip_id);
            let making = std::thread::spawn(move || {
                make_of(what, clip_id, || Ok(ClipRecord::default()), |_, stop| {
                    let stopped = (0..5000).any(|_| {
                        a_moment();
                        stop.load(Ordering::Relaxed)
                    });
                    stopped.then_some(()).ok_or_else(|| "nobody stopped it".to_string())
                })
            });
            while makers_at_work(clip_id) == before {
                a_moment();
            }
            making
        }
        let film = begin(Slow::Film, "a");
        let others = [begin(Slow::Sound, "a"), begin(Slow::Film, "b")];
        stop_making(Slow::Film, "a".into());
        film.join().unwrap().unwrap();
        // Asked for again, it is a new film.
        let again = begin(Slow::Film, "a");
        std::thread::sleep(Duration::from_millis(20));
        assert!(!again.is_finished() && !others.iter().any(|other| other.is_finished()));

        // Not all there are: other tests have some, too.
        stop_where(|_, clip_id| ["a", "b"].contains(&clip_id));
        again.join().unwrap().unwrap();
        for other in others {
            other.join().unwrap().unwrap();
        }
        assert_eq!(makers_at_work("a") + makers_at_work("b"), 0);
    }

    #[test]
    fn nothing_is_made_of_a_recording_that_is_being_replaced_and_then_of_the_new_one() {
        let never = AtomicBool::new(false);
        // The size that the Library has for the clip.
        let size = AtomicU64::new(100);
        let made_of = Mutex::new(Vec::new());
        let clip = || Ok(ClipRecord { file_size_bytes: size.load(Ordering::Relaxed), ..Default::default() });
        // Of the first recording it goes on until it is stopped.
        let make = |clip: &ClipRecord, stop: &AtomicBool| {
            made_of.lock().unwrap().push(clip.file_size_bytes);
            while clip.file_size_bytes == 100 && !stop.load(Ordering::Relaxed) {
                a_moment();
            }
            Ok(clip.file_size_bytes)
        };
        std::thread::scope(|s| {
            let sound = s.spawn(|| make_of(Slow::Sound, "replaced", clip, make));
            while makers_at_work("replaced") == 0 {
                a_moment();
            }
            let left_alone = leave_alone("replaced", &never);
            assert_eq!(makers_at_work("replaced"), 0, "it has ended by now");
            // Neither the one that was at work nor another begins, and one that nobody waits
            // for any more is not begun afterwards.
            let strip = s.spawn(|| make_of(Slow::Pictures, "replaced", clip, make));
            let film = s.spawn(|| make_of(Slow::Film, "replaced", clip, make));
            while makers().all.iter().filter(|maker| maker.clip_id == "replaced").count() < 3 {
                a_moment();
            }
            stop_making(Slow::Film, "replaced".into());
            assert!(film.join().unwrap().is_err());
            std::thread::sleep(Duration::from_millis(30));
            assert_eq!(*made_of.lock().unwrap(), [100]);
            // Other clips have nothing to do with it.
            assert_eq!(make_of(Slow::Sound, "other", clip, |_, _| Ok(7)), Ok(7));

            size.store(60, Ordering::Relaxed);
            drop(left_alone);
            assert_eq!((sound.join().unwrap(), strip.join().unwrap()), (Ok(60), Ok(60)));
        });
        assert_eq!(*made_of.lock().unwrap(), [100, 60, 60]);
    }

    #[test]
    fn what_is_prepared_belongs_to_one_file_of_the_clip() {
        let dir = std::env::temp_dir().join(format!("lumaclip_version_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let clip = ClipRecord {
            file_path: dir.join("clip.mp4"),
            file_size_bytes: 5,
            duration_ms: 60_000,
            ..Default::default()
        };
        // On a drive that is away the Library knows the size.
        assert_eq!(version_of(&clip), "5-60000");
        std::fs::write(&clip.file_path, "a file that was put there by hand").unwrap();
        assert_eq!(version_of(&clip), "33-60000");
        assert_ne!(version_of(&ClipRecord { duration_ms: 10_000, ..clip.clone() }), version_of(&clip));
        assert!(is_safe_id(&version_of(&clip)), "the media server takes nothing else");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// "720p30", "720p30 soft", "too long": what a copy of this length looks like.
    fn seen(plan: &DiscordFitPlan) -> String {
        let side = plan.out_width.min(plan.out_height);
        match (plan.fits_limit, plan.below_sharpness_floor) {
            (false, _) => "too long".into(),
            (true, soft) => format!("{side}p{}{}", plan.out_fps, if soft { " soft" } else { "" }),
        }
    }

    /// For real clips: at every length the better one is the longest that is better, and
    /// the way up from the longest copy goes over these steps.
    #[test]
    fn the_better_length_is_the_longest_that_gets_a_better_picture() {
        let steps_of = [
            // Ten minutes in 1440p.
            (10, 2560, 1440, 600.0, "too long, 244.58 720p30 soft, 38.84 720p30, 19.74 720p60, 8.90 1080p60, 5.05 1440p60"),
            (20, 2560, 1440, 600.0, "too long, 489.17 720p30 soft, 77.69 720p30, 39.49 720p60, 17.81 1080p60, 10.10 1440p60"),
            (25, 2560, 1440, 600.0, "720p30 soft, 97.11 720p30, 49.37 720p60, 22.27 1080p60, 12.63 1440p60"),
            (50, 2560, 1440, 600.0, "720p30 soft, 194.23 720p30, 98.74 720p60, 44.54 1080p60, 25.26 1440p60"),
            (100, 2560, 1440, 600.0, "720p30 soft, 388.46 720p30, 197.48 720p60, 89.08 1080p60, 50.52 1440p60"),
            // In 4K, and an upright cut from 1440p.
            (100, 3840, 2160, 600.0, "720p30 soft, 388.46 720p30, 197.48 720p60, 89.08 1080p60, 50.52 1440p60"),
            (10, 810, 1440, 600.0, "too long, 244.58 720p30 soft, 38.84 720p30, 30.62 810p30, 19.74 720p60, 15.71 810p60"),
            // As good as it gets.
            (50, 1920, 1080, 30.0, "1080p60"),
            // So long that only a small part of it fits.
            (10, 2560, 1440, 10_800.0, "too long, 244.58 720p30 soft, 38.84 720p30, 19.74 720p60, 8.90 1080p60, 5.05 1440p60"),
        ];
        for (limit_mb, width, height, longest, steps) in steps_of {
            let plan = |secs: f64| compute_discord_fit_plan(limit_mb, secs, width, height, 60, false);
            let name = format!("{longest} s of {width}x{height} at {limit_mb} MB");
            let mut way = vec![seen(&plan(longest))];
            let mut next = length_plan(longest, plan).better;
            while let Some(better) = next {
                way.push(format!("{:.2} {}", better.secs, seen(&plan(better.secs))));
                next = length_plan(better.secs, plan).better;
            }
            assert_eq!(way.join(", "), steps, "{name}");

            // Every hundredth of a second, put together where a copy looks the same.
            let tried = longest.min(300.0);
            let mut runs: Vec<(f64, (bool, bool, u32, u32))> = Vec::new();
            for hundredths in 100..=(tried * 100.0) as u32 {
                let secs = f64::from(hundredths) / 100.0;
                let look = look(&plan(secs));
                match runs.last_mut().filter(|(_, last)| *last == look) {
                    Some((end, _)) => *end = secs,
                    None => runs.push((secs, look)),
                }
            }
            for tenths in (12..=(tried * 10.0) as u32).step_by(7) {
                let secs = f64::from(tenths) / 10.0;
                let now = look(&plan(secs));
                let longest = runs.iter().rev().find(|(end, look)| *end < secs && *look > now);
                let better = length_plan(secs, plan).better;
                assert_eq!(better.map(|b| b.secs), longest.map(|(end, _)| *end), "{secs} s, {name}");
                if let Some(better) = better {
                    let at = plan(better.secs);
                    assert_eq!((better.height, better.fps), (at.out_width.min(at.out_height), at.out_fps));
                }
            }
        }
    }
}
