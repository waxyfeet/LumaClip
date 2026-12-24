//! Commands about the program itself: the version, start with Windows, sounds, monitors,
//! what the recorder has done since the game started.

use crate::jobs::NOT_BUILT;
use crate::*;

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
    Ok(AutostartState {
        on: autostart::get_autostart_enabled().await?,
        blocked_by_windows: false,
    })
}

#[tauri::command]
pub(crate) fn get_version_info() -> VersionInfo {
    VersionInfo {
        version: env!("CARGO_PKG_VERSION").into(),
        built: None,
        commit: None,
    }
}

/// Opens the page with the releases in the browser. LumaClip itself asks no server.
#[tauri::command]
pub(crate) fn open_download_page() -> Result<(), String> {
    Err(NOT_BUILT.into())
}

/// Plays one of the sounds at the volume given (the one being tried in Settings).
#[tauri::command]
pub(crate) fn play_sound(kind: SoundKind, volume: u8) -> Result<(), String> {
    let _ = (kind, volume);
    Err(NOT_BUILT.into())
}

/// The window says whether the Library is on screen, so that work for it can wait.
#[tauri::command]
pub(crate) fn library_visible(state: State<'_, StudioState>, visible: bool) {
    state.recorder.thumbnails.set_library_visible(visible);
}

#[tauri::command]
pub(crate) async fn list_monitors() -> Result<Vec<MonitorInfo>, String> {
    Ok(Vec::new())
}

#[tauri::command]
pub(crate) async fn get_recorder_report(_state: State<'_, StudioState>) -> Result<RecorderReport, String> {
    Ok(RecorderReport::default())
}

/// The address of a short film of the last seconds, for the window to play. It is replaced
/// by the next one and never enters the Library.
#[tauri::command]
pub(crate) async fn play_last_seconds(_state: State<'_, StudioState>, secs: u32) -> Result<String, String> {
    let _ = secs;
    Err(NOT_BUILT.into())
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
    tokio::task::spawn_blocking(move || rec.restart().map_err(|e| format!("{e:#}")))
        .await
        .map_err(|e| e.to_string())?
}
