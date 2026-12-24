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
pub(crate) async fn list_play_sessions(_state: State<'_, StudioState>, days: u32) -> Result<Vec<PlaySession>, String> {
    let _ = days;
    Ok(Vec::new())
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
