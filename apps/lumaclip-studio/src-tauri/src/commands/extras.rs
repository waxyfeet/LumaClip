//! Commands for play sessions, dragging clips out, files the Library lost, and the daily
//! copies of the catalogue.

use crate::*;
use lumaclip_core::copies::{copies_in, is_damaged, CopyFile};
use lumaclip_core::lost::{OwnFileName, UnlistedVideo};
use lumaclip_core::HdrLightStats;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

/// A video in the clips folder that the Library does not know.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct LostClip {
    pub(crate) path: String,
    pub(crate) file_size_bytes: u64,
    pub(crate) modified_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct CatalogueCopy {
    pub(crate) name: String,
    pub(crate) made_ms: u64,
    pub(crate) clips: u32,
}

/// The sessions of the last `days` days, oldest first.
#[tauri::command]
pub(crate) async fn list_play_sessions(state: State<'_, StudioState>, days: u32) -> Result<Vec<PlaySession>, String> {
    let db_arc = Arc::clone(&state.db);
    tokio::task::spawn_blocking(move || -> Result<Vec<PlaySession>, String> {
        let since = chrono::Utc::now() - chrono::TimeDelta::days(days.min(400).into());
        let mut sessions = {
            let db = db_arc.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
            db.sessions_since(since).map_err(|e| format!("{e:#}"))?
        };
        // The one under way is written once a minute. This is how far it is now.
        if let Some(under_way) = sessions::current() {
            sessions.retain(|s| s.id != under_way.id);
            sessions.push(under_way);
        }
        Ok(sessions)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Starts dragging the clips' files out of the window (called while the mouse button is
/// down) and answers when they have been dropped: `true` when something took them.
#[tauri::command]
pub(crate) async fn start_drag_out(
    app: AppHandle,
    state: State<'_, StudioState>,
    clip_ids: Vec<String>,
) -> Result<bool, String> {
    let _in_use: Vec<_> = clip_ids.iter().map(|id| state.recorder.clips_in_use.hold(id)).collect();
    let (files, away) = files_of(&state.db, clip_ids).await?;
    // Not without a word only the others: it would be noticed when it is too late.
    if let Some(why) = away.into_iter().next() {
        return Err(why);
    }
    drag_out::drag(&app, files).await
}

/// The recordings themselves on the clipboard, as files. Says how many.
#[tauri::command]
pub(crate) async fn copy_clip_files(state: State<'_, StudioState>, clip_ids: Vec<String>) -> Result<u32, String> {
    let (files, away) = files_of(&state.db, clip_ids).await?;
    if let (true, Some(why)) = (files.is_empty(), away.into_iter().next()) {
        return Err(why);
    }
    tokio::task::spawn_blocking(move || {
        let files: Vec<&Path> = files.iter().map(PathBuf::as_path).collect();
        lumaclip_export::copy_files_to_clipboard(&files).map_err(|e| format!("{e:#}"))?;
        Ok(files.len() as u32)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The files of these clips that are there, and a sentence for each one that is not.
async fn files_of(
    db: &Arc<Mutex<ClipCatalog>>,
    clip_ids: Vec<String>,
) -> Result<(Vec<PathBuf>, Vec<String>), String> {
    let db = Arc::clone(db);
    tokio::task::spawn_blocking(move || {
        let mut clips = Vec::with_capacity(clip_ids.len());
        for id in &clip_ids {
            validate_safe_id(id, "clip_id")?;
            let db = db.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
            let clip = db.get_clip(id).map_err(|e| format!("{e:#}"))?;
            clips.push(clip.ok_or("This clip is not in the Library any more.")?);
        }
        if clips.is_empty() {
            return Err("No clip is chosen.".into());
        }
        // A drive that has gone to sleep takes seconds to answer: not with the lock held.
        let (there, away): (Vec<_>, Vec<_>) = clips.into_iter().partition(|clip| clip.file_path.is_file());
        Ok((there.into_iter().map(|clip| clip.file_path).collect(), away.iter().map(why_away).collect()))
    })
    .await
    .map_err(|e| e.to_string())?
}

fn why_away(clip: &ClipRecord) -> String {
    let name = if clip.title.trim().is_empty() { &clip.game_name } else { &clip.title };
    match ClipCatalog::unreachable_location(&clip.file_path) {
        Some(UnreachablePlace { place, is_drive: true }) => {
            format!("\"{name}\" is on {place}, which is not connected right now. Reconnect it and try again.")
        }
        Some(UnreachablePlace { place, is_drive: false }) => {
            format!("The folder of \"{name}\" was not found: {place}. It may have been moved, renamed or deleted.")
        }
        None => format!("The video of \"{name}\" is not there any more."),
    }
}

/// The videos in the clips folder that no clip names, newest first.
#[tauri::command]
pub(crate) async fn find_lost_clips(state: State<'_, StudioState>) -> Result<Vec<LostClip>, String> {
    let paths = state.paths.clone();
    let making = is_making_clips(&state);
    tokio::task::spawn_blocking(move || -> Result<Vec<LostClip>, String> {
        let mut lost = lost_videos(&paths, making)?.1;
        lost.sort_by(|a, b| b.modified.cmp(&a.modified));
        Ok(lost
            .into_iter()
            .map(|video| LostClip {
                path: video.path.to_string_lossy().into_owned(),
                file_size_bytes: video.file_size_bytes,
                modified_ms: video.modified.duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64,
            })
            .collect())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Adds files that [`find_lost_clips`] found; says how many became clips.
#[tauri::command]
pub(crate) async fn add_lost_clips(state: State<'_, StudioState>, paths: Vec<String>) -> Result<u32, String> {
    let chosen: HashSet<String> = paths.into_iter().collect();
    let paths = state.paths.clone();
    let making = is_making_clips(&state);
    let recorder = Arc::clone(&state.recorder);
    tokio::task::spawn_blocking(move || -> Result<u32, String> {
        // A second click waits, and then finds that there is nothing left to add.
        static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
        let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());

        // Looked for again: only what is in the clips folder and still without a clip can
        // be added, whatever the window asks for.
        let (cat, mut videos) = lost_videos(&paths, making)?;
        videos.retain(|v| chosen.contains(v.path.to_string_lossy().as_ref()));
        let ffmpeg = load_config_for(&paths)?.ffmpeg_path;
        let ffmpeg = resolve_ffmpeg_binary(ffmpeg.as_deref()).map_err(|e| format!("{e:#}"))?;
        let added = add_videos(&cat, &ffmpeg, videos)?;
        for id in &added {
            recorder.thumbnails.request(id);
        }
        Ok(added.len() as u32)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Gives the videos back to the clips that lost them, and makes clips of the others.
/// Returns the ids of all these clips.
fn add_videos(cat: &ClipCatalog, ffmpeg: &Path, mut videos: Vec<UnlistedVideo>) -> Result<Vec<String>, String> {
    let given_back = cat.reattach_videos(&videos).map_err(|e| format!("{e:#}"))?;
    videos.retain(|v| !given_back.iter().any(|(_, file)| *file == v.path));
    let mut added: Vec<String> = given_back.into_iter().map(|(id, _)| id).collect();

    let games = cat.games_by_file_name().map_err(|e| format!("{e:#}"))?;
    // The Library has the newest entry first.
    videos.sort_by_key(recorded_at);
    let mut refused = 0;
    for video in videos {
        let Some(facts) = VideoFacts::read(ffmpeg, &video.path)? else {
            tracing::info!("Not added to the Library, it cannot be read: {}", video.path.display());
            refused += 1;
            continue;
        };
        // Reading takes a moment, and LumaClip may have added it itself by now.
        if !cat.is_listed(&video.path).map_err(|e| format!("{e:#}"))? {
            let clip = clip_from_file(&video, facts, &games, chrono::Utc::now());
            cat.insert_clip(&clip).map_err(|e| format!("{e:#}"))?;
            added.push(clip.id);
        }
    }
    if added.is_empty() && refused > 0 {
        return Err("LumaClip cannot open these videos. They may be damaged, or in a format that it does not play.".into());
    }
    Ok(added)
}

/// A clip is being saved, trimmed or made right now: its file comes before its entry.
fn is_making_clips(state: &StudioState) -> bool {
    !state.recorder.telemetry_snapshot().saves_in_progress.is_empty()
        || !state.jobs.unfinished().is_empty()
        || state.active_export_cancel.lock().is_ok_and(|active| active.is_some())
}

/// With a connection of its own: looking through a large folder on a slow drive must not
/// keep the Library waiting.
fn lost_videos(paths: &LumaClipPaths, making: bool) -> Result<(ClipCatalog, Vec<UnlistedVideo>), String> {
    let cfg = load_config_for(paths)?;
    let clips_dir = resolve_storage_layout(&cfg.buffer.clips_dir).clips_dir;
    if let Some(drive) = ClipCatalog::offline_drive(&clips_dir) {
        return Err(format!(
            "{drive} is not connected, and that is where your clips are saved. Reconnect it and look again."
        ));
    }
    let cat = ClipCatalog::open(&paths.db_file).map_err(|e| format!("{e:#}"))?;
    let mut videos = if clips_dir.is_dir() {
        cat.unlisted_videos(&clips_dir).map_err(|e| format!("{e:#}"))?
    } else {
        Vec::new()
    };
    let now = SystemTime::now();
    videos.retain(|v| is_left_alone(now, v.modified, making) && !is_being_written(&v.path));
    Ok((cat, videos))
}

/// Nothing has happened to the file for a while. LumaClip makes a file first and adds the
/// clip a moment later; such a file is not lost.
fn is_left_alone(now: SystemTime, modified: SystemTime, making: bool) -> bool {
    let quiet = Duration::from_secs(if making { 120 } else { 30 });
    // A time that is still to come was written by a clock that is wrong.
    now.duration_since(modified).map_or(true, |age| age >= quiet)
}

/// Somebody has it open for writing: Explorer is still copying it, for example.
fn is_being_written(file: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;
    const FILE_SHARE_DELETE: u32 = 4;
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
        .open(file)
        .is_err()
}

/// What a clip needs to know about its file.
#[derive(Debug, Clone, PartialEq)]
struct VideoFacts {
    duration_ms: u64,
    width: u32,
    height: u32,
    fps: u32,
    codec: ClipCodec,
    is_hdr: bool,
    /// Brightest pixel and brightest average, in nits.
    light: (u16, u16),
    /// The names of the sound tracks.
    tracks: Vec<String>,
}

impl VideoFacts {
    /// Asks ffprobe, at below-normal priority. `None`: this is no video that LumaClip can open.
    fn read(ffmpeg: &Path, file: &Path) -> Result<Option<Self>, String> {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
        let answer = std::process::Command::new(lumaclip_export::ffmpeg::resolve_ffprobe_binary(ffmpeg))
            .args([
                "-v",
                "error",
                "-show_entries",
                "format=duration:stream=codec_type,codec_name,width,height,avg_frame_rate,color_transfer\
                 :stream_disposition=attached_pic:stream_tags=handler_name:stream_side_data=max_content,max_average",
                "-of",
                "json",
            ])
            .arg(file)
            .creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS)
            .output()
            .map_err(|e| format!("FFmpeg was not found. LumaClip needs it to read these videos ({e})."))?;
        Ok(serde_json::from_slice(&answer.stdout).ok().as_ref().and_then(Self::from_ffprobe))
    }

    fn from_ffprobe(answer: &serde_json::Value) -> Option<Self> {
        let streams = answer["streams"].as_array()?;
        // A cover picture is a video stream as well.
        let video = streams
            .iter()
            .find(|s| s["codec_type"] == "video" && s["disposition"]["attached_pic"] != 1)?;
        let secs: f64 = answer["format"]["duration"].as_str()?.parse().ok()?;
        let side = |name: &str| video[name].as_u64().filter(|v| (1..=16_384).contains(v)).map(|v| v as u32);
        let rate = video["avg_frame_rate"].as_str().and_then(|rate| {
            let (frames, secs) = rate.split_once('/')?;
            Some(frames.parse::<f64>().ok()? / secs.parse::<f64>().ok()?)
        });
        let light = |name: &str| {
            let sides = video["side_data_list"].as_array().into_iter().flatten();
            sides.filter_map(|side| side[name].as_u64()).max().unwrap_or(0).min(10_000) as u16
        };
        let name = |stream: &serde_json::Value| stream["tags"]["handler_name"].as_str().map(str::to_string);
        // In other files that is the name of the program that wrote them.
        let ours = name(video).as_deref() == Some("LumaClip Video");
        Some(Self {
            duration_ms: (secs.is_finite() && secs > 0.0).then(|| (secs * 1000.0).round() as u64)?,
            width: side("width")?,
            height: side("height")?,
            fps: rate.filter(|fps| (1.0..1000.0).contains(fps)).map_or(60, |fps| fps.round() as u32),
            codec: ClipCodec::from_ffmpeg_name(video["codec_name"].as_str()?)?,
            is_hdr: video["color_transfer"] == "smpte2084",
            light: (light("max_content"), light("max_average")),
            tracks: streams
                .iter()
                .filter(|s| s["codec_type"] == "audio")
                .enumerate()
                .map(|(n, s)| name(s).filter(|_| ours).unwrap_or_else(|| format!("Track {}", n + 1)))
                .collect(),
        })
    }
}

fn own_name(video: &UnlistedVideo) -> Option<OwnFileName> {
    OwnFileName::read(&video.path.file_stem()?.to_string_lossy())
}

/// As the name says it, else when the file was last written.
fn recorded_at(video: &UnlistedVideo) -> chrono::DateTime<chrono::Utc> {
    own_name(video).map_or_else(|| video.modified.into(), |own| own.recorded_at)
}

/// `games`: see [`ClipCatalog::games_by_file_name`].
fn clip_from_file(
    video: &UnlistedVideo,
    facts: VideoFacts,
    games: &HashMap<String, (String, String)>,
    now: chrono::DateTime<chrono::Utc>,
) -> ClipRecord {
    let stem = video.path.file_stem().unwrap_or_default().to_string_lossy().trim().to_string();
    let own = own_name(video);
    let recorded_at = recorded_at(video);
    let (game_name, game_exe) = match &own {
        Some(own) => games
            .get(&own.game.to_lowercase())
            .cloned()
            .unwrap_or_else(|| (own.game.replace('_', " "), "unknown.exe".into())),
        None => ("Other videos".into(), "unknown.exe".into()),
    };
    ClipRecord {
        id: Uuid::new_v4().to_string(),
        title: match &own {
            // The title a saved clip gets.
            Some(own) if !own.extended => format!(
                "{game_name} — {}{}",
                recorded_at.with_timezone(&chrono::Local).format("%b %d %H:%M"),
                if own.trimmed { " (Trim)" } else { "" }
            ),
            _ => stem,
        },
        game_name,
        game_exe,
        file_path: video.path.clone(),
        // When the space for clips is used up, the oldest by this time go first and those
        // of the last days stay. An old video that was only just added is not the first.
        created_at: now,
        recorded_at: Some(recorded_at),
        duration_ms: facts.duration_ms,
        width: facts.width,
        height: facts.height,
        fps: facts.fps,
        codec: facts.codec,
        is_hdr: facts.is_hdr,
        hdr_stats: HdrLightStats { max_cll: facts.light.0, max_fall: facts.light.1 },
        file_size_bytes: video.file_size_bytes,
        tracks: facts
            .tracks
            .into_iter()
            .enumerate()
            .map(|(n, name)| AudioTrackMeta { index: n as u8, name, sample_rate: 48_000, channels: 2 })
            .collect(),
        origin: ClipOrigin::Added,
        ..Default::default()
    }
}

/// The daily copies of the catalogue that can be read, newest first.
#[tauri::command]
pub(crate) async fn list_catalogue_copies(state: State<'_, StudioState>) -> Result<Vec<CatalogueCopy>, String> {
    let dir = state.paths.catalogue_copies_dir();
    tokio::task::spawn_blocking(move || {
        copies_in(&dir)
            .iter()
            .filter_map(|copy| match copy.clips() {
                Ok(clips) => Some(CatalogueCopy { name: copy.name(), made_ms: copy.made_ms(), clips }),
                Err(e) => {
                    tracing::warn!("The copy {} of the catalogue cannot be read: {e:#}", copy.name());
                    None
                }
            })
            .collect()
    })
    .await
    .map_err(|e| e.to_string())
}

/// Goes back to a copy, while LumaClip runs; says how many clips the Library has then. How
/// it is now is kept as a copy too.
#[tauri::command]
pub(crate) async fn restore_catalogue_copy(state: State<'_, StudioState>, name: String) -> Result<u32, String> {
    let paths = state.paths.clone();
    let db = Arc::clone(&state.db);
    let recorder = Arc::clone(&state.recorder);
    tokio::task::spawn_blocking(move || -> Result<u32, String> {
        let copy = copies_in(&paths.catalogue_copies_dir())
            .into_iter()
            .find(|copy| copy.name() == name)
            .ok_or("This copy is not there any more. Choose another one.")?;
        let clips_dir = resolve_storage_layout(&recorder.config.read().buffer.clips_dir).clips_dir;
        let clips = go_back_to(&copy, &db, &paths.db_file, &clips_dir)?;
        tracing::info!("Went back to the copy {name} of the catalogue: {clips} clips");
        // Pictures of clips that were deleted since then are gone.
        recorder.thumbnails.request_missing();
        Ok(clips)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Makes `copy` the catalogue, and says how many clips the Library has then: the ones whose
/// files were deleted since the copy was made are not back.
fn go_back_to(
    copy: &CopyFile,
    db: &Mutex<ClipCatalog>,
    db_file: &Path,
    clips_dir: &Path,
) -> Result<u32, String> {
    let lock = || db.lock().map_err(|_| "Catalog lock poisoned".to_string());
    lock()?.go_back_to(copy, chrono::Local::now().naive_local()).map_err(|e| {
        tracing::error!("Could not go back to the copy {} of the catalogue: {e:#}", copy.name());
        if is_damaged(&e) {
            "This copy is damaged. Nothing was changed. Choose another one.".to_string()
        } else {
            format!("Could not go back to this copy. Nothing was changed. ({e:#})")
        }
    })?;
    // Without the lock: a drive that has gone to sleep takes seconds to answer.
    let looked = ClipCatalog::open(db_file).and_then(|cat| cat.reconcile_missing_files(clips_dir));
    if let Err(e) = looked {
        tracing::warn!("Could not compare the Library with the files: {e:#}");
    }
    lock()?.clip_count().map_err(|e| format!("{e:#}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWN_NAME: &str = "Hades_II_2026-03-14_20-11-05_123_1a2b3c4d";

    fn facts() -> VideoFacts {
        VideoFacts {
            duration_ms: 60_000,
            width: 2560,
            height: 1440,
            fps: 60,
            codec: ClipCodec::Av110Bit,
            is_hdr: true,
            light: (812, 203),
            tracks: vec!["Game".into(), "Microphone".into()],
        }
    }

    fn video(name: &str) -> UnlistedVideo {
        UnlistedVideo {
            path: Path::new(r"D:\Clips").join(name),
            file_size_bytes: 5_000_000,
            modified: UNIX_EPOCH + Duration::from_secs(1_800_000_000),
        }
    }

    fn clip(name: &str, games: &HashMap<String, (String, String)>) -> ClipRecord {
        clip_from_file(&video(name), facts(), games, chrono::DateTime::from_timestamp(1_900_000_000, 0).unwrap())
    }

    #[test]
    fn a_clip_that_lost_its_entry_gets_the_one_it_would_have_had() {
        let games = HashMap::from([("hades_ii".to_string(), ("Hades II".to_string(), "Hades2.exe".to_string()))]);
        let found = clip(&format!("{OWN_NAME}.mp4"), &games);
        assert_eq!((found.game_name.as_str(), found.game_exe.as_str()), ("Hades II", "Hades2.exe"));
        assert_eq!(found.title, "Hades II — Mar 14 20:11");
        assert_eq!(found.origin, ClipOrigin::Added);
        assert_eq!(found.recorded_at, OwnFileName::read(OWN_NAME).map(|own| own.recorded_at));
        assert_eq!((found.duration_ms, found.file_size_bytes, found.is_hdr), (60_000, 5_000_000, true));
        assert_eq!((found.hdr_stats.max_cll, found.hdr_stats.max_fall), (812, 203));
        let tracks: Vec<_> = found.tracks.iter().map(|t| (t.index, t.name.as_str())).collect();
        assert_eq!(tracks, [(0, "Game"), (1, "Microphone")]);

        // A game that has no other clip: as well as the file name tells it.
        let found = clip(&format!("{OWN_NAME}_trim_5e6f7a8b.mp4"), &HashMap::new());
        assert_eq!((found.game_name.as_str(), found.title.as_str()), ("Hades II", "Hades II — Mar 14 20:11 (Trim)"));
    }

    #[test]
    fn an_old_video_that_was_just_added_is_not_the_oldest_clip() {
        let found = clip("First win.mp4", &HashMap::new());
        assert_eq!(found.happened_at().timestamp(), 1_800_000_000);
        assert_eq!(found.created_at.timestamp(), 1_900_000_000);
    }

    #[test]
    fn a_name_that_somebody_typed_is_the_title() {
        let found = clip("First win.mp4", &HashMap::new());
        assert_eq!((found.title.as_str(), found.game_name.as_str()), ("First win", "Other videos"));
        let named = format!("{OWN_NAME} first win");
        let found = clip(&format!("{named}.mp4"), &HashMap::new());
        assert_eq!((found.title, found.game_name.as_str()), (named, "Hades II"));
    }

    #[test]
    fn ffprobe_says_what_a_clip_needs_to_know() {
        let read = |answer: &str| VideoFacts::from_ffprobe(&serde_json::from_str(answer).unwrap());
        let own = r#"{ "streams": [
            { "codec_name": "av1", "codec_type": "video", "width": 2560, "height": 1440,
              "color_transfer": "smpte2084", "avg_frame_rate": "60/1", "disposition": { "attached_pic": 0 },
              "tags": { "handler_name": "LumaClip Video" },
              "side_data_list": [ {}, { "max_content": 812, "max_average": 203 } ] },
            { "codec_name": "aac", "codec_type": "audio", "avg_frame_rate": "0/0", "tags": { "handler_name": "Game" } },
            { "codec_name": "aac", "codec_type": "audio", "avg_frame_rate": "0/0", "tags": { "handler_name": "Microphone" } }
          ], "format": { "duration": "60.000000" } }"#;
        assert_eq!(read(own), Some(facts()));

        // From another program: a cover picture, an odd rate, names that mean nothing here.
        let other = r#"{ "streams": [
            { "codec_name": "mjpeg", "codec_type": "video", "width": 9, "height": 9, "disposition": { "attached_pic": 1 } },
            { "codec_name": "aac", "codec_type": "audio", "tags": { "handler_name": "SoundHandler" } },
            { "codec_name": "h264", "codec_type": "video", "width": 1920, "height": 1080, "avg_frame_rate": "60000/1001" }
          ], "format": { "duration": "1.5" } }"#;
        let facts = read(other).unwrap();
        assert_eq!((facts.codec, facts.width, facts.fps, facts.is_hdr), (ClipCodec::H264, 1920, 60, false));
        assert_eq!((facts.duration_ms, facts.tracks), (1500, vec!["Track 1".to_string()]));

        for no_clip in [
            r#"{}"#,
            r#"{ "streams": [], "format": { "duration": "3" } }"#,
            r#"{ "streams": [ { "codec_type": "audio" } ], "format": { "duration": "3" } }"#,
            // Not a codec that LumaClip opens.
            r#"{ "streams": [ { "codec_name": "vp9", "codec_type": "video", "width": 9, "height": 9 } ], "format": { "duration": "3" } }"#,
            // Broken off before its length was written.
            r#"{ "streams": [ { "codec_name": "h264", "codec_type": "video", "width": 9, "height": 9 } ], "format": {} }"#,
        ] {
            assert_eq!(read(no_clip), None, "{no_clip}");
        }
    }

    #[test]
    fn files_that_are_away_are_named_with_the_reason() {
        let dir = std::env::temp_dir().join(format!("lumaclip_files_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("here.mp4"), "video").unwrap();
        let no_drive = ('D'..='Z').rev().map(|l| format!(r"{l}:\")).find(|d| !Path::new(d).exists()).unwrap();
        let cat = ClipCatalog::open_in_memory().unwrap();
        for (id, title, file) in [
            ("here", "Here", dir.join("here.mp4")),
            ("deleted", "Deleted", dir.join("deleted.mp4")),
            ("moved", "", dir.join("moved").join("a.mp4")),
            ("unplugged", "Unplugged", Path::new(&no_drive).join("a.mp4")),
        ] {
            cat.insert_clip(&ClipRecord {
                id: id.into(),
                title: title.into(),
                game_name: "Hades II".into(),
                file_path: file,
                ..Default::default()
            })
            .unwrap();
        }
        let db = Arc::new(Mutex::new(cat));
        let ask = |ids: &[&str]| {
            tauri::async_runtime::block_on(files_of(&db, ids.iter().map(|id| id.to_string()).collect()))
        };
        assert_eq!(ask(&["here"]), Ok((vec![dir.join("here.mp4")], vec![])));
        let (files, away) = ask(&["deleted", "here", "moved", "unplugged"]).unwrap();
        assert_eq!(files, [dir.join("here.mp4")]);
        assert_eq!(away[0], "The video of \"Deleted\" is not there any more.");
        assert!(away[1].starts_with("The folder of \"Hades II\" was not found: "), "{}", away[1]);
        assert_eq!(
            away[2],
            format!("\"Unplugged\" is on {no_drive}, which is not connected right now. Reconnect it and try again.")
        );
        assert!(ask(&["here", "unknown"]).is_err());
        assert!(ask(&["../here"]).is_err());
        assert!(ask(&[]).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_copy_brings_back_the_clips_that_have_a_file() {
        let dir = std::env::temp_dir().join(format!("lumaclip_back_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_file = dir.join("clips.db");
        let cat = ClipCatalog::open(&db_file).unwrap();
        for id in ["here", "deleted", "away"] {
            let file = if id == "away" { dir.join("moved").join("a.mp4") } else { dir.join(format!("{id}.mp4")) };
            cat.insert_clip(&ClipRecord { id: id.into(), file_path: file, ..Default::default() }).unwrap();
        }
        std::fs::write(dir.join("here.mp4"), "video").unwrap();
        let copy = cat.copy_to(&dir.join("copies"), chrono::NaiveDateTime::default()).unwrap();
        assert_eq!(copy.clips().unwrap(), 3);
        let db = Mutex::new(cat);
        assert_eq!(go_back_to(&copy, &db, &db_file, &dir), Ok(2));
        assert!(db.lock().unwrap().get_clip("deleted").unwrap().is_none());
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_that_is_being_made_is_not_lost() {
        let now = UNIX_EPOCH + Duration::from_secs(1_000_000);
        let ago = |secs| now - Duration::from_secs(secs);
        assert!(!is_left_alone(now, ago(20), false));
        assert!(is_left_alone(now, ago(40), false));
        assert!(!is_left_alone(now, ago(40), true));
        assert!(is_left_alone(now, ago(200), true));
        assert!(is_left_alone(now, now + Duration::from_secs(9000), false));

        let file = std::env::temp_dir().join(format!("lumaclip_lost_{}.mp4", Uuid::new_v4()));
        let writer = std::fs::File::create(&file).unwrap();
        assert!(is_being_written(&file));
        drop(writer);
        // Being watched is no reason to leave it out.
        let reader = std::fs::File::open(&file).unwrap();
        assert!(!is_being_written(&file));
        drop(reader);
        std::fs::remove_file(&file).unwrap();
        assert!(is_being_written(&file), "a file that is gone is not offered either");
    }

    /// A video of so many seconds with a sound track; `false` when there is no FFmpeg on
    /// this computer.
    fn film(ffmpeg: &Path, file: &Path, secs: u32) -> bool {
        std::process::Command::new(ffmpeg)
            .args(["-y", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i"])
            .arg(format!("testsrc=size=320x180:rate=30:duration={secs}"))
            .args(["-f", "lavfi", "-i", &format!("sine=frequency=440:duration={secs}")])
            .args(["-pix_fmt", "yuv420p", "-c:v", "libx264", "-c:a", "aac"])
            .arg(file)
            .status()
            .is_ok_and(|status| status.success())
    }

    #[test]
    fn a_video_is_read_with_ffprobe() {
        let dir = std::env::temp_dir().join(format!("lumaclip_read_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let ffmpeg = resolve_ffmpeg_binary(None).unwrap();
        let file = dir.join("Größe & 100%.mp4");
        if film(&ffmpeg, &file, 2) {
            let facts = VideoFacts::read(&ffmpeg, &file).unwrap().expect("a video");
            assert_eq!((facts.width, facts.height, facts.fps, facts.codec), (320, 180, 30, ClipCodec::H264));
            assert!((1_900..=2_100).contains(&facts.duration_ms), "{}", facts.duration_ms);
            assert_eq!(facts.tracks, ["Track 1"]);
            std::fs::write(dir.join("text.mp4"), "no video").unwrap();
            assert_eq!(VideoFacts::read(&ffmpeg, &dir.join("text.mp4")), Ok(None));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn lost_videos_go_back_to_their_clips_or_become_new_ones() {
        let dir = std::env::temp_dir().join(format!("lumaclip_add_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let ffmpeg = resolve_ffmpeg_binary(None).unwrap();
        let (moved, lost) = (dir.join("Moved.mp4"), dir.join(format!("{OWN_NAME}.mp4")));
        if film(&ffmpeg, &moved, 1) && film(&ffmpeg, &lost, 2) {
            std::fs::write(dir.join("broken.mp4"), "no video").unwrap();
            let cat = ClipCatalog::open_in_memory().unwrap();
            // The Library knows this one, in a folder that is no longer there.
            cat.insert_clip(&ClipRecord {
                id: "known".into(),
                title: "The good one".into(),
                file_path: dir.join("before").join("a.mp4"),
                file_size_bytes: std::fs::metadata(&moved).unwrap().len(),
                duration_ms: 1000,
                starred: true,
                ..Default::default()
            })
            .unwrap();

            let found = cat.unlisted_videos(&dir).unwrap();
            assert_eq!(found.len(), 3);
            let added = add_videos(&cat, &ffmpeg, found.clone()).unwrap();
            assert_eq!(added.len(), 2, "all but the broken one");
            let known = cat.get_clip("known").unwrap().unwrap();
            assert_eq!((known.file_path, known.title.as_str(), known.starred), (moved, "The good one", true));
            let new = cat.get_clip(added.iter().find(|id| *id != "known").unwrap()).unwrap().unwrap();
            assert_eq!((&new.file_path, new.game_name.as_str(), new.origin), (&lost, "Hades II", ClipOrigin::Added));
            assert!((1_900..=2_100).contains(&new.duration_ms));

            // A second time there is nothing to do, also when the window asks for all again.
            assert!(cat.unlisted_videos(&dir).unwrap().iter().all(|v| v.path.ends_with("broken.mp4")));
            let known_by_now: Vec<_> = found.into_iter().filter(|v| !v.path.ends_with("broken.mp4")).collect();
            assert_eq!(add_videos(&cat, &ffmpeg, known_by_now), Ok(vec![]));
            assert!(add_videos(&cat, &ffmpeg, cat.unlisted_videos(&dir).unwrap()).is_err());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
