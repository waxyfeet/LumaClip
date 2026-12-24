//! Commands for the recorder: status, save, pause, pins, recordings that could not be saved.

use crate::*;

#[tauri::command]
pub(crate) fn get_media_base_url(state: State<'_, StudioState>) -> String {
    state.media_base.clone()
}

#[tauri::command]
pub(crate) async fn get_daemon_telemetry(state: State<'_, StudioState>) -> Result<DaemonTelemetry, String> {
    let rec = Arc::clone(&state.recorder);
    Ok(rec.telemetry_snapshot())
}

#[tauri::command]
pub(crate) async fn daemon_save_replay(
    state: State<'_, StudioState>,
    duration_secs: Option<u32>,
) -> Result<String, String> {
    let rec = Arc::clone(&state.recorder);
    tokio::task::spawn_blocking(move || rec.save_replay_blocking(duration_secs))
        .await
        .map_err(|e| e.to_string())?
        .map(|(clip_id, _)| clip_id)
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub(crate) async fn daemon_set_paused(state: State<'_, StudioState>, paused: bool) -> Result<(), String> {
    let rec = Arc::clone(&state.recorder);
    tokio::task::spawn_blocking(move || rec.set_paused(paused).map_err(|e| format!("{e:#}")))
        .await
        .map_err(|e| e.to_string())?
}

/// A picture of what is being recorded, as with the key. How it went is told as with the
/// key too: by an event.
#[tauri::command]
pub(crate) fn take_picture(state: State<'_, StudioState>) {
    state.recorder.send_take_screenshot();
}

#[tauri::command]
pub(crate) async fn daemon_drop_marker(state: State<'_, StudioState>, label: Option<String>) -> Result<(), String> {
    let rec = Arc::clone(&state.recorder);
    tokio::task::spawn_blocking(move || rec.drop_marker(label).map_err(|e| format!("{e:#}")))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn daemon_toggle_manual_record(state: State<'_, StudioState>) -> Result<(), String> {
    let rec = Arc::clone(&state.recorder);
    tokio::task::spawn_blocking(move || rec.toggle_manual_record().map_err(|e| format!("{e:#}")))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn daemon_set_replay_enabled(state: State<'_, StudioState>, enabled: bool) -> Result<(), String> {
    let rec = Arc::clone(&state.recorder);
    tokio::task::spawn_blocking(move || rec.set_replay_enabled(enabled).map_err(|e| format!("{e:#}")))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn ignore_game_exe(state: State<'_, StudioState>, exe_name: String) -> Result<(), String> {
    let rec = Arc::clone(&state.recorder);
    tokio::task::spawn_blocking(move || rec.ignore_game_exe(exe_name).map_err(|e| format!("{e:#}")))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn capture_test_clip(state: State<'_, StudioState>) -> Result<String, String> {
    let rec = Arc::clone(&state.recorder);
    tokio::task::spawn_blocking(move || rec.capture_test_clip_blocking(4))
        .await
        .map_err(|e| e.to_string())?
        .map(|(clip_id, _)| clip_id)
        .map_err(|e| format!("{e:#}"))
}

/// Releases / restores the global hotkeys while Settings is capturing a new combination.
#[tauri::command]
pub(crate) fn set_hotkeys_suspended(state: State<'_, StudioState>, suspended: bool) {
    state.recorder.set_hotkeys_suspended(suspended);
}

/// Recordings that could not be saved and were set aside (see the recorder's
/// `unsaved-recordings` folder), for the Storage tab in Settings.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct UnsavedRecordingsInfo {
    pub(crate) count: usize,
    pub(crate) total_bytes: u64,
    pub(crate) folders: Vec<String>,
}

#[tauri::command]
pub(crate) async fn get_unsaved_recordings(state: State<'_, StudioState>) -> Result<UnsavedRecordingsInfo, String> {
    let paths = state.paths.clone();
    tokio::task::spawn_blocking(move || -> Result<UnsavedRecordingsInfo, String> {
        let cfg = load_config_for(&paths)?;
        let found = list_unsaved_recordings(&cfg, &paths);
        Ok(UnsavedRecordingsInfo {
            count: found.count,
            total_bytes: found.total_bytes,
            folders: found
                .folders
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect(),
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn open_unsaved_recordings_folder(state: State<'_, StudioState>) -> Result<(), String> {
    let paths = state.paths.clone();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let cfg = load_config_for(&paths)?;
        let found = list_unsaved_recordings(&cfg, &paths);
        if found.folders.is_empty() {
            return Err("There are no unsaved recordings.".into());
        }
        // The folders come from the recorder's own layout, never from the caller.
        for folder in &found.folders {
            // The trailing separator makes it unmistakably a folder for the shell.
            let target = format!("{}\\", folder.to_string_lossy().trim_end_matches(['\\', '/']));
            open_url_shell(&target).map_err(|e| format!("{e:#}"))?;
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct UnsavedRetryInfo {
    pub(crate) saved: usize,
    pub(crate) failed: usize,
    pub(crate) discarded: usize,
    pub(crate) last_error: Option<String>,
}

/// One more attempt at saving the set-aside recordings. Answers when all have been tried,
/// which can take minutes for long recordings.
#[tauri::command]
pub(crate) async fn retry_unsaved_recordings(state: State<'_, StudioState>) -> Result<UnsavedRetryInfo, String> {
    let rec = Arc::clone(&state.recorder);
    tokio::task::spawn_blocking(move || {
        let outcome = rec.retry_unsaved_recordings();
        UnsavedRetryInfo {
            saved: outcome.saved,
            failed: outcome.failed,
            discarded: outcome.discarded,
            last_error: outcome.last_error,
        }
    })
    .await
    .map_err(|e| e.to_string())
}
