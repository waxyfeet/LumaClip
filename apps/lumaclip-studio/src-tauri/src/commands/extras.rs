//! Commands for play sessions, dragging clips out, files the Library lost, and the daily
//! copies of the catalogue.

use crate::jobs::NOT_BUILT;
use crate::*;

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
pub(crate) async fn start_drag_out(_app: AppHandle, clip_ids: Vec<String>) -> Result<bool, String> {
    let _ = clip_ids;
    Err(NOT_BUILT.into())
}

/// The recordings themselves on the clipboard, as files. Says how many.
#[tauri::command]
pub(crate) async fn copy_clip_files(_state: State<'_, StudioState>, clip_ids: Vec<String>) -> Result<u32, String> {
    let _ = clip_ids;
    Err(NOT_BUILT.into())
}

#[tauri::command]
pub(crate) async fn find_lost_clips(_state: State<'_, StudioState>) -> Result<Vec<LostClip>, String> {
    Ok(Vec::new())
}

/// Adds files that [`find_lost_clips`] found; says how many became clips.
#[tauri::command]
pub(crate) async fn add_lost_clips(_state: State<'_, StudioState>, paths: Vec<String>) -> Result<u32, String> {
    let _ = paths;
    Err(NOT_BUILT.into())
}

#[tauri::command]
pub(crate) async fn list_catalogue_copies(_state: State<'_, StudioState>) -> Result<Vec<CatalogueCopy>, String> {
    Ok(Vec::new())
}

#[tauri::command]
pub(crate) async fn restore_catalogue_copy(_state: State<'_, StudioState>, name: String) -> Result<u32, String> {
    let _ = name;
    Err(NOT_BUILT.into())
}
