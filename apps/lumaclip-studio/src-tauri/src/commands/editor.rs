//! Commands that get a clip ready for the editor: sound lanes, filmstrip, previews, stills.

use super::exports::cached_supports_av1_hw;
use crate::*;
use lumaclip_export::{generate_filmstrip_part, render_sdr_still};

fn clip_by_id(state: &StudioState, clip_id: &str) -> Result<ClipRecord, String> {
    validate_safe_id(clip_id, "clip_id")?;
    let db = state.db.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
    db.get_clip(clip_id)
        .map_err(|e| format!("{e:#}"))?
        .ok_or_else(|| "This clip is no longer in the Library.".to_string())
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
                audio_url: format!(
                    "{media_base}/audio/{}/{}?v={}",
                    clip.id, t.track_index, clip.file_size_bytes
                ),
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

        let cache_dir = paths.previews_dir.join(&clip.id);
        let proxy_path = cache_dir.join("proxy.mp4");
        let proxy_url = proxy_path.is_file().then(|| {
            format!(
                "{media_base}/proxy/{}?v={}",
                clip.id, clip.file_size_bytes
            )
        });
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
                (build_audio_lanes_from_previews(&clip, &media_base, cached), true)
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
                    .map(|idx| {
                        format!(
                            "{media_base}/filmstrip/{}/{}?v={}",
                            clip.id, idx, clip.file_size_bytes
                        )
                    })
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
    let clip = clip_by_id(&state, &clip_id)?;
    let paths = state.paths.clone();
    let media_base = state.media_base.clone();
    let cfg = load_config_for(&paths)?;

    tokio::task::spawn_blocking(move || -> Result<Vec<PreparedAudioLane>, String> {
        let cache_dir = paths.previews_dir.join(&clip.id);
        let track_count = editor_track_count(&clip, || cfg.ffmpeg_path.clone());
        if track_count == 0 {
            return Ok(Vec::new());
        }
        let extracted = extract_audio_tracks_and_peaks(
            &clip.file_path,
            &cache_dir,
            track_count,
            cfg.ffmpeg_path.as_deref(),
        )
        .map_err(|e| format!("Audio demux failed: {e:#}"))?;
        Ok(build_audio_lanes_from_previews(&clip, &media_base, extracted))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn prepare_editor_filmstrip(
    state: State<'_, StudioState>,
    clip_id: String,
) -> Result<Vec<String>, String> {
    let clip = clip_by_id(&state, &clip_id)?;
    let paths = state.paths.clone();
    let media_base = state.media_base.clone();
    let cfg = load_config_for(&paths)?;

    tokio::task::spawn_blocking(move || -> Result<Vec<String>, String> {
        let cache_dir = paths.previews_dir.join(&clip.id);
        let numbers = generate_filmstrip_frames(
            &clip.file_path,
            &cache_dir,
            clip.duration_ms,
            clip.is_hdr,
            clip.hdr_stats.max_cll,
            12,
            cfg.ffmpeg_path.as_deref(),
        )
        .map_err(|e| format!("Filmstrip generation failed: {e:#}"))?;
        Ok(numbers
            .into_iter()
            .map(|number| {
                format!(
                    "{media_base}/filmstrip/{}/{}?v={}",
                    clip.id, number, clip.file_size_bytes
                )
            })
            .collect())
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
    let clip = clip_by_id(&state, &clip_id)?;
    let paths = state.paths.clone();
    let media_base = state.media_base.clone();
    let ffmpeg = state.recorder.config.read().ffmpeg_path.clone();
    tokio::task::spawn_blocking(move || -> Result<Vec<StripPicture>, String> {
        let frames = generate_filmstrip_part(
            &clip.file_path,
            &paths.previews_dir.join(&clip.id),
            from_ms,
            to_ms,
            clip.is_hdr,
            clip.hdr_stats.max_cll,
            ffmpeg.as_deref(),
        )
        .map_err(|e| format!("The pictures for the strip could not be made: {e:#}"))?;
        Ok(frames
            .into_iter()
            .map(|frame| StripPicture {
                at_ms: frame.at_ms,
                url: format!(
                    "{media_base}/filmstrip/{}/{}?v={}",
                    clip.id, frame.number, clip.file_size_bytes
                ),
            })
            .collect())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn generate_hdr_preview_proxy(
    state: State<'_, StudioState>,
    clip_id: String,
) -> Result<String, String> {
    let clip = clip_by_id(&state, &clip_id)?;
    let paths = state.paths.clone();
    let media_base = state.media_base.clone();
    let cfg = load_config_for(&paths)?;

    tokio::task::spawn_blocking(move || -> Result<String, String> {
        let proxy_path = paths.previews_dir.join(&clip.id).join("proxy.mp4");
        generate_preview_proxy(
            &clip.file_path,
            &proxy_path,
            clip.is_hdr,
            clip.hdr_stats.max_cll,
            cfg.ffmpeg_path.as_deref(),
        )
        .map_err(|e| format!("Preview proxy failed: {e:#}"))?;
        Ok(format!(
            "{media_base}/proxy/{}?v={}",
            clip.id, clip.file_size_bytes
        ))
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
    /// The longest length that would still get the next better picture; `None` when this
    /// is the best there is.
    pub(crate) better: Option<BetterLength>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub(crate) struct BetterLength {
    pub(crate) secs: f64,
    /// The number the picture goes by: 1080 for 1920 x 1080 and for 1080 x 1920.
    pub(crate) height: u32,
    pub(crate) fps: u32,
}

/// `plan` gives the plan for a length in seconds.
fn length_plan(secs: f64, plan: impl Fn(f64) -> DiscordFitPlan) -> LengthPlan {
    let picture = |plan: &DiscordFitPlan| (plan.out_width.min(plan.out_height), plan.out_fps);
    let now = plan(secs);
    let changes_at = |secs: f64| picture(&plan(secs)) != picture(&now);
    // The shorter, the better: so the longest one with another picture is found by halving.
    let (mut better, mut same) = (1.0, secs);
    let better = changes_at(better).then(|| {
        while same - better > 0.005 {
            let middle = (better + same) / 2.0;
            if changes_at(middle) {
                better = middle;
            } else {
                same = middle;
            }
        }
        // Down to what the window can show, so that a clip of that length really gets it.
        let secs = ((better * 100.0).floor() / 100.0).max(1.0);
        let (height, fps) = picture(&plan(secs));
        BetterLength { secs, height, fps }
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

    #[test]
    fn the_better_length_is_the_longest_that_gets_a_better_picture() {
        for (limit_mb, width, height) in
            [(10, 2560, 1440), (10, 810, 1440), (25, 3840, 2160), (10, 1080, 1080), (50, 1920, 1200)]
        {
            let plan = |secs: f64| compute_discord_fit_plan(limit_mb, secs, width, height, 60, false);
            let picture = |secs: f64| {
                let plan = plan(secs);
                (plan.out_width.min(plan.out_height), plan.out_fps)
            };
            let mut found = 0;
            for tenths in 5..3_000 {
                let secs = tenths as f64 / 10.0;
                let this = length_plan(secs, plan);
                assert_eq!((this.width.min(this.height), this.fps), picture(secs));
                let Some(better) = this.better else {
                    // Nothing shorter gets more than this.
                    assert_eq!(picture(secs), picture(1.0), "{secs} s of {width}x{height}");
                    continue;
                };
                found += 1;
                assert!(better.secs < secs);
                assert_eq!((better.height, better.fps), picture(better.secs));
                assert_ne!(picture(better.secs), picture(secs), "{secs} s: {better:?}");
                assert_eq!(picture(better.secs + 0.02), picture(secs), "{secs} s: {better:?}");
            }
            assert!(found > 1_000, "{width}x{height}: only {found} lengths have a better one");
        }
    }
}
