//! Commands about the program itself: the version, start with Windows, sounds, monitors,
//! what the recorder has done since the game started.

use crate::*;
use chrono::{DateTime, Utc};
use lumaclip_core::RecorderState;
use lumaclip_daemon::game_detect::current_process_ram_mb;
use lumaclip_daemon::pipeline::RecorderDetails;

#[derive(Debug, Clone, Serialize)]
pub(crate) struct AutostartState {
    pub(crate) on: bool,
    /// It is switched on here and switched off in Task Manager, which wins.
    pub(crate) blocked_by_windows: bool,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct VersionInfo {
    pub(crate) version: String,
    /// "2026-12-25", from the build.
    pub(crate) built: Option<String>,
    /// Short commit id; ends in "+" when the build had changes that were not committed.
    pub(crate) commit: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SoundKind {
    /// The key was pressed.
    Pressed,
    /// The clip is safe.
    Saved,
    /// There was nothing to save.
    Nothing,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct MonitorInfo {
    /// `video.monitor_id`.
    pub(crate) id: String,
    /// `video.monitor_index`.
    pub(crate) index: u32,
    /// "DELL AW3423DW"
    pub(crate) name: String,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) hz: u32,
    pub(crate) hdr: bool,
    pub(crate) primary: bool,
}

/// What a sound lane is doing.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct SoundLane {
    pub(crate) name: String,
    /// "Headset (Realtek)", "Discord, TeamSpeak"
    pub(crate) source: Option<String>,
    pub(crate) recording: bool,
    /// Last loudest value in dB; -96 is silence.
    pub(crate) peak_db: f32,
}

/// What a click on the lamp shows.
#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct RecorderReport {
    /// The session under way.
    pub(crate) game: Option<String>,
    pub(crate) since_ms: Option<u64>,
    pub(crate) recorded_secs: u32,
    pub(crate) clips_saved: u32,
    pub(crate) gaps: Vec<SessionGap>,
    /// "The game's own window, 3840 x 2160, 60 fps, HDR"
    pub(crate) picture: String,
    pub(crate) lanes: Vec<SoundLane>,
    /// Frames that were late, of those since the start.
    pub(crate) late_frames: u64,
    pub(crate) frames: u64,
    pub(crate) processor_percent: Option<f32>,
    pub(crate) video_memory_mb: Option<f32>,
    pub(crate) memory_mb: f32,
    /// Written to the disk since the session began, estimated from the bitrate.
    pub(crate) written_bytes: u64,
}

#[tauri::command]
pub(crate) async fn get_autostart(_state: State<'_, StudioState>) -> Result<AutostartState, String> {
    tokio::task::spawn_blocking(read_autostart).await.map_err(|e| e.to_string())
}

/// Both from `build.rs`; only release builds know them, and only those made with git.
pub(crate) const COMMIT: Option<&str> = option_env!("LUMACLIP_COMMIT");
const BUILT: Option<&str> = option_env!("LUMACLIP_BUILT");

#[tauri::command]
pub(crate) fn get_version_info() -> VersionInfo {
    VersionInfo {
        version: env!("CARGO_PKG_VERSION").into(),
        built: BUILT.map(String::from),
        commit: COMMIT.map(String::from),
    }
}

const DOWNLOAD_PAGE: &str = "https://github.com/waxyfeet/LumaClip/releases/latest";

/// Opens the page with the releases in the browser. LumaClip itself asks no server.
#[tauri::command]
pub(crate) async fn open_download_page() -> Result<(), String> {
    tokio::task::spawn_blocking(|| open_url_shell(DOWNLOAD_PAGE))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|_| format!("The browser could not be opened. The address is {DOWNLOAD_PAGE}"))
}

/// Plays one of the sounds at the volume given (the one being tried in Settings), also
/// when sounds are switched off.
#[tauri::command]
pub(crate) fn play_sound(kind: SoundKind, volume: u8) -> Result<(), String> {
    sounds::play(kind, volume);
    Ok(())
}

/// The window says whether the Library is on screen, so that work for it can wait.
#[tauri::command]
pub(crate) fn library_visible(state: State<'_, StudioState>, visible: bool) {
    state.recorder.thumbnails.set_library_visible(visible);
}

#[tauri::command]
pub(crate) async fn list_monitors() -> Result<Vec<MonitorInfo>, String> {
    let monitors = tokio::task::spawn_blocking(lumaclip_capture::list_monitors)
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("{e:#}"))?;
    Ok(monitors
        .into_iter()
        .map(|m| MonitorInfo {
            id: m.id,
            index: m.index,
            name: m.name,
            width: m.width,
            height: m.height,
            hz: m.hz,
            hdr: m.hdr,
            primary: m.primary,
        })
        .collect())
}

/// The window asks once a second while the panel behind the light is open.
#[tauri::command]
pub(crate) async fn get_recorder_report(state: State<'_, StudioState>) -> Result<RecorderReport, String> {
    let rec = Arc::clone(&state.recorder);
    let db = Arc::clone(&state.db);
    tokio::task::spawn_blocking(move || {
        let status = rec.telemetry_snapshot();
        let session = sessions::current();
        let clips_saved = match (&session, db.lock()) {
            (Some(session), Ok(catalog)) => clips_since(&catalog, session.started_at),
            _ => 0,
        };
        RecorderReport {
            clips_saved,
            processor_percent: usage::processor_percent(),
            // The recorder is the only one that holds any. Asking wakes a card that sleeps.
            video_memory_mb: (!matches!(status.state, RecorderState::Off | RecorderState::Idle))
                .then(usage::video_memory_mb)
                .flatten(),
            memory_mb: current_process_ram_mb(),
            ..report_of(session, rec.details())
        }
    })
    .await
    .map_err(|e| e.to_string())
}

fn report_of(session: Option<PlaySession>, details: RecorderDetails) -> RecorderReport {
    let mut report = RecorderReport {
        picture: details.picture,
        lanes: details
            .lanes
            .into_iter()
            .map(|lane| SoundLane {
                name: lane.name,
                source: lane.source,
                recording: lane.recording,
                peak_db: lane.peak_db,
            })
            .collect(),
        late_frames: details.late_frames,
        frames: details.frames,
        written_bytes: details.written_bytes,
        ..Default::default()
    };
    if let Some(session) = session {
        let left_out: i64 = session
            .gaps
            .iter()
            .map(|gap| (gap.to.min(session.ended_at) - gap.from.max(session.started_at)).num_seconds().max(0))
            .sum();
        let recorded = (session.ended_at - session.started_at).num_seconds() - left_out;
        report.since_ms = u64::try_from(session.started_at.timestamp_millis()).ok();
        report.recorded_secs = recorded.max(0) as u32;
        report.game = Some(session.game_name);
        report.gaps = session.gaps;
    }
    report
}

/// How many clips the recorder has saved since then. What was made from them in the editor
/// does not count.
fn clips_since(catalog: &ClipCatalog, start: DateTime<Utc>) -> u32 {
    // Newest first. The clips of one evening are nearly always among the first few.
    let mut limit = 20;
    loop {
        let query = ClipQuery { limit: Some(limit), ..Default::default() };
        let clips = catalog.list_clips(&query).unwrap_or_default();
        let is_all = clips.len() < limit as usize;
        if !is_all && clips.last().is_some_and(|oldest| oldest.created_at >= start) {
            limit *= 10;
            continue;
        }
        let is_saved_since = |clip: &&ClipRecord| {
            matches!(clip.origin, ClipOrigin::Replay | ClipOrigin::Recording) && clip.happened_at() >= start
        };
        return clips.iter().filter(is_saved_since).count() as u32;
    }
}

/// The address of a short film of the last seconds, for the window to play. It is replaced
/// by the next one and never enters the Library.
#[tauri::command]
pub(crate) async fn play_last_seconds(state: State<'_, StudioState>, secs: u32) -> Result<String, String> {
    let rec = Arc::clone(&state.recorder);
    let folder = state.paths.proof_dir();
    let name = tokio::task::spawn_blocking(move || -> anyhow::Result<String> {
        let film = rec.proof_clip_blocking(secs.clamp(1, 60))?;
        Ok(keep_as_the_only_film(&film, &folder)?)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| format!("{e:#}"))?;
    Ok(format!("{}/proof/{name}", state.media_base))
}

/// Moves the film to the folder the window can play it from, in place of the one before.
/// Returns its new name.
fn keep_as_the_only_film(film: &Path, folder: &Path) -> std::io::Result<String> {
    std::fs::create_dir_all(folder)?;
    for entry in std::fs::read_dir(folder)?.flatten() {
        // The recorder may have written the new one here already.
        if Some(entry.file_name().as_os_str()) != film.file_name() {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    // A new name: under the old one the window would go on with the film it has.
    let name = format!("{}.mp4", Uuid::new_v4().simple());
    let place = folder.join(&name);
    if std::fs::rename(film, &place).is_err() {
        // It lies on another drive.
        std::fs::copy(film, &place)?;
        let _ = std::fs::remove_file(film);
    }
    Ok(name)
}

#[tauri::command]
pub(crate) async fn pause_until_next_game(state: State<'_, StudioState>) -> Result<(), String> {
    let rec = Arc::clone(&state.recorder);
    tokio::task::spawn_blocking(move || rec.pause_until_next_game().map_err(|e| format!("{e:#}")))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn restart_recorder(state: State<'_, StudioState>) -> Result<(), String> {
    let rec = Arc::clone(&state.recorder);
    tokio::task::spawn_blocking(move || {
        let restarted = rec.restart();
        // A recording that was running has ended with it.
        keys::set_recording(false);
        restarted.map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeDelta;

    fn at(minute: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_766_000_000, 0).unwrap() + TimeDelta::minutes(minute)
    }

    #[test]
    fn the_report_counts_what_was_recorded_without_the_gaps() {
        let gap = |from, to| SessionGap { from: at(from), to: at(to), reason: "Paused".into() };
        let session = PlaySession {
            id: "s".into(),
            game_name: "Hades II".into(),
            game_exe: "hades2.exe".into(),
            started_at: at(0),
            ended_at: at(40),
            // The last one is still open.
            gaps: vec![gap(10, 13), gap(38, 45)],
        };
        let report = report_of(Some(session.clone()), RecorderDetails::default());
        assert_eq!(report.recorded_secs, 35 * 60);
        assert_eq!(report.since_ms, Some(1_766_000_000_000));
        assert_eq!(report.game.as_deref(), Some("Hades II"));
        assert_eq!(report.gaps, session.gaps);

        let none = report_of(None, RecorderDetails { frames: 7, ..Default::default() });
        assert_eq!((none.game, none.since_ms, none.recorded_secs, none.frames), (None, None, 0, 7));
    }

    #[test]
    fn only_what_the_recorder_saved_since_then_is_counted() {
        let catalog = ClipCatalog::open_in_memory().unwrap();
        let add = |id: &str, made: i64, happened: i64, origin: ClipOrigin| {
            catalog
                .insert_clip(&ClipRecord {
                    id: id.into(),
                    file_path: format!("{id}.mp4").into(),
                    created_at: at(made),
                    recorded_at: Some(at(happened)),
                    origin,
                    ..Default::default()
                })
                .unwrap();
        };
        for i in 0..30 {
            add(&format!("before{i}"), i, i, ClipOrigin::Replay);
        }
        assert_eq!(clips_since(&catalog, at(100)), 0);
        for i in 0..25 {
            add(&format!("since{i}"), 100 + i, 100 + i, ClipOrigin::Replay);
        }
        add("recording", 130, 130, ClipOrigin::Recording);
        add("cut", 131, 101, ClipOrigin::Edit);
        add("found", 132, 20, ClipOrigin::Added);
        add("recovered", 133, 20, ClipOrigin::Recording);
        assert_eq!(clips_since(&catalog, at(100)), 26);
    }

    #[test]
    fn one_film_of_the_last_seconds_is_kept() {
        let root = std::env::temp_dir().join(format!("lumaclip_proof_{}", Uuid::new_v4().simple()));
        let folder = root.join("proof");
        std::fs::create_dir_all(&root).unwrap();
        let films = |folder: &Path| -> Vec<(String, Vec<u8>)> {
            let entries = std::fs::read_dir(folder).unwrap().flatten();
            entries.map(|e| (e.file_name().into_string().unwrap(), std::fs::read(e.path()).unwrap())).collect()
        };
        std::fs::write(root.join("a.mp4"), b"first").unwrap();
        let first = keep_as_the_only_film(&root.join("a.mp4"), &folder).unwrap();
        assert_eq!(films(&folder), [(first.clone(), b"first".to_vec())]);
        assert!(!root.join("a.mp4").exists());

        std::fs::write(folder.join("b.mp4"), b"second").unwrap();
        let second = keep_as_the_only_film(&folder.join("b.mp4"), &folder).unwrap();
        assert_ne!(first, second);
        assert_eq!(films(&folder), [(second, b"second".to_vec())]);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
