//! Commands for the Library that came with evenings: several clips at once, deleting with
//! Undo, the moment, what is kept with a clip, the storage rule.

use crate::jobs::NOT_BUILT;
use crate::*;

/// A clip that was not deleted, and why.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct NotDeleted {
    pub(crate) clip_id: String,
    pub(crate) title: String,
    /// "it is open in the editor", "F:\ is not connected".
    pub(crate) reason: String,
}

/// Clips that are gone from the Library and not yet from the disk.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct DeleteBatch {
    /// For [`undo_delete`].
    pub(crate) token: String,
    pub(crate) clip_ids: Vec<String>,
    /// How long Undo is offered; after that the files go.
    pub(crate) undo_secs: u32,
    /// `false`: at least one is on a drive without a Recycle Bin and will be deleted for good.
    pub(crate) to_recycle_bin: bool,
    pub(crate) kept: Vec<NotDeleted>,
}

/// The storage rule in figures. The window makes the sentence.
#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct StorageOutlook {
    pub(crate) used_bytes: u64,
    pub(crate) starred_bytes: u64,
    /// 0: no limit.
    pub(crate) cap_bytes: u64,
    /// How many more clips of the usual size fit before the rule removes one. `None`: not
    /// enough clips to tell, or no limit.
    pub(crate) room_for: Option<u32>,
    /// The clips that go first, in that order (at most 12).
    pub(crate) next_ids: Vec<String>,
    pub(crate) next_bytes: u64,
    /// Clips that go at the next save because the limit is already passed (with a limit that
    /// is only being tried in Settings: what it would cost).
    pub(crate) over_count: u32,
    pub(crate) over_bytes: u64,
    /// The drive, and what is free on it.
    pub(crate) drive: String,
    pub(crate) drive_free_bytes: Option<u64>,
}

#[tauri::command]
pub(crate) async fn get_clip(state: State<'_, StudioState>, clip_id: String) -> Result<Option<ClipRecord>, String> {
    validate_safe_id(&clip_id, "clip_id")?;
    let db = state.db.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
    db.get_clip(&clip_id).map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub(crate) async fn set_clips_starred(
    _state: State<'_, StudioState>,
    clip_ids: Vec<String>,
    starred: bool,
) -> Result<(), String> {
    let _ = (clip_ids, starred);
    Err(NOT_BUILT.into())
}

/// Sets the moment the clip is about (`null`: back to the one worked out) and makes its
/// picture again, which is announced with `thumbnail_ready`.
#[tauri::command]
pub(crate) async fn set_clip_moment(
    _state: State<'_, StudioState>,
    clip_id: String,
    moment_ms: Option<u64>,
) -> Result<ClipRecord, String> {
    let _ = (clip_id, moment_ms);
    Err(NOT_BUILT.into())
}

#[tauri::command]
pub(crate) async fn mark_clips_reviewed(_state: State<'_, StudioState>, clip_ids: Vec<String>) -> Result<(), String> {
    let _ = clip_ids;
    Err(NOT_BUILT.into())
}

/// Keeps the editor's work with the clip (`null` forgets it). The recording is not touched.
#[tauri::command]
pub(crate) async fn save_clip_edit(
    _state: State<'_, StudioState>,
    clip_id: String,
    edit: Option<jobs::ClipEdit>,
) -> Result<(), String> {
    let _ = (clip_id, edit);
    Err(NOT_BUILT.into())
}

/// Which clip is open in the editor (`null`: none): it is not deleted or tidied away.
#[tauri::command]
pub(crate) fn set_open_clip(state: State<'_, StudioState>, clip_id: Option<String>) -> Result<(), String> {
    if let Some(id) = &clip_id {
        validate_safe_id(id, "clip_id")?;
    }
    let hold = clip_id.map(|id| state.recorder.clips_in_use.hold(&id));
    *state.open_clip.lock().map_err(|_| "Lock poisoned".to_string())? = hold;
    Ok(())
}

/// Takes the clips out of the Library now and moves their files to the Recycle Bin when
/// the time for Undo is over.
#[tauri::command]
pub(crate) async fn delete_clips(_state: State<'_, StudioState>, clip_ids: Vec<String>) -> Result<DeleteBatch, String> {
    let _ = clip_ids;
    Err(NOT_BUILT.into())
}

/// Puts back what a [`delete_clips`] took; says how many clips came back.
#[tauri::command]
pub(crate) async fn undo_delete(_state: State<'_, StudioState>, token: String) -> Result<u32, String> {
    let _ = token;
    Err(NOT_BUILT.into())
}

/// `cap_gb`: a limit that is being tried in Settings; `None`: the one that is saved.
#[tauri::command]
pub(crate) async fn get_storage_outlook(
    _state: State<'_, StudioState>,
    cap_gb: Option<u32>,
) -> Result<StorageOutlook, String> {
    let _ = cap_gb;
    Err(NOT_BUILT.into())
}

/// A little after start, in the background: finishes deletes whose time for Undo ended
/// while LumaClip was not running, and forgets clips that have been gone for long.
pub(crate) fn spawn_housekeeping(_paths: &LumaClipPaths) {}
