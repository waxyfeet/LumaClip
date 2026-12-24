//! Commands for the Library: the list, stars, names, deleting, storage.

use super::library::{drop_editor_cache, in_background, with_catalogue};
use crate::*;
use lumaclip_core::{Reconciled, TidyRules, CLIP_IS_IN_USE};
use lumaclip_daemon::{recycle, thumbnails::ThumbnailQueue};

#[derive(Debug, Clone, Serialize)]
pub(crate) struct StorageStats {
    pub(crate) unstarred_bytes: u64,
    pub(crate) cap_gb: u32,
}

/// Which clips cannot be reached right now, and whether new clips have somewhere to go.
/// Asked for apart from the clip list: finding out means asking Windows about drives and
/// shares, which can take seconds when one is offline, and the list must not wait for it.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct OfflineState {
    /// Clip id to the place its file is in, for the clips that cannot be reached.
    pub(crate) clips: std::collections::HashMap<String, UnreachablePlace>,
    /// The drive new clips are saved to, when it is not connected right now.
    pub(crate) clips_drive_offline: Option<String>,
}

/// What deleting a clip from the Library did. The interface says which of its two
/// questions the user answered (`keep_file`), and the answer is carried out only as given.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub(crate) enum DeleteClipOutcome {
    /// The entry and the video file are gone.
    Deleted,
    /// The entry is gone; the file was left in a place that cannot be reached.
    EntryRemoved { place: UnreachablePlace },
    /// Nothing was changed: the clip can be reached again.
    PlaceIsBack,
    /// Nothing was changed: the clip's place cannot be reached, so its file cannot be deleted.
    PlaceIsAway { place: UnreachablePlace },
    /// The clip was no longer in the Library.
    NotFound,
}

impl From<ConfirmedDelete> for DeleteClipOutcome {
    fn from(done: ConfirmedDelete) -> Self {
        match done {
            ConfirmedDelete::Deleted => Self::Deleted,
            ConfirmedDelete::EntryRemoved(place) => Self::EntryRemoved { place },
            ConfirmedDelete::PlaceIsBack => Self::PlaceIsBack,
            ConfirmedDelete::PlaceIsAway(place) => Self::PlaceIsAway { place },
            ConfirmedDelete::NotFound => Self::NotFound,
        }
    }
}

/// Compares the Library with the files. Clips that are back have pictures made of them, and
/// the window is told when it has not asked for this itself, or would not see it.
fn reconcile(
    catalog: &ClipCatalog,
    clips_dir: &Path,
    thumbnails: &ThumbnailQueue,
) -> anyhow::Result<Reconciled> {
    let done = catalog.reconcile_missing_files(&resolve_storage_layout(clips_dir).clips_dir)?;
    for id in &done.came_back {
        thumbnails.request(id);
    }
    Ok(done)
}

#[tauri::command]
pub(crate) async fn list_clips(
    app: AppHandle,
    state: State<'_, StudioState>,
    query: ClipQuery,
) -> Result<Vec<ClipRecord>, String> {
    let db_arc = Arc::clone(&state.db);
    let last_reconcile = Arc::clone(&state.last_reconcile_ms);
    let db_file = state.paths.db_file.clone();
    let clips_dir = state.recorder.config.read().buffer.clips_dir.clone();
    let thumbnails = state.recorder.thumbnails.clone();
    tokio::task::spawn_blocking(move || -> Result<Vec<ClipRecord>, String> {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let prev = last_reconcile.load(Ordering::Relaxed);
        if now_ms.saturating_sub(prev) >= 60_000
            && last_reconcile
                .compare_exchange(prev, now_ms, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            std::thread::Builder::new()
                .name("lumaclip-reconcile".into())
                .spawn(move || {
                    let done = ClipCatalog::open(&db_file)
                        .and_then(|catalog| reconcile(&catalog, &clips_dir, &thumbnails));
                    match done {
                        Ok(done) if done.changed_the_library() => {
                            let _ = app.emit("library-reconciled", done.missing);
                        }
                        Ok(_) => {}
                        Err(e) => tracing::warn!("Could not compare the Library with the files: {e:#}"),
                    }
                })
                .ok();
        }

        let db = db_arc.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
        db.list_clips(&query).map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Which clips of the Library cannot be reached right now (see [`OfflineState`]).
#[tauri::command]
pub(crate) async fn get_offline_state(state: State<'_, StudioState>) -> Result<OfflineState, String> {
    let paths = state.paths.clone();
    let db_arc = Arc::clone(&state.db);
    tokio::task::spawn_blocking(move || -> Result<OfflineState, String> {
        let files = {
            let db = db_arc.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
            db.library_files().map_err(|e| format!("{e:#}"))?
        };
        // Outside the lock: nothing else has to wait while Windows is asked about drives.
        let clips = unreachable_clips(&files);
        // A clips folder that does not exist yet on a drive that is there is not a
        // problem: saving creates it. Settings that cannot be read are not this command's
        // to report.
        let clips_drive_offline = load_config_for(&paths).ok().and_then(|cfg| {
            ClipCatalog::offline_drive(&resolve_storage_layout(&cfg.buffer.clips_dir).clips_dir)
        });
        Ok(OfflineState {
            clips,
            clips_drive_offline,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Compares the Library with the files now. Says how many clips are hidden because their
/// file is gone; the window reads the list again by itself then, and is told to when only
/// others came back.
#[tauri::command]
pub(crate) async fn reconcile_library(
    app: AppHandle,
    state: State<'_, StudioState>,
    force: Option<bool>,
) -> Result<usize, String> {
    let force_now = force.unwrap_or(false);
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let prev = state.last_reconcile_ms.load(Ordering::Relaxed);
    if !force_now && now_ms.saturating_sub(prev) < 2_000 {
        return Ok(0);
    }
    if !force_now
        && state
            .last_reconcile_ms
            .compare_exchange(prev, now_ms, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
    {
        return Ok(0);
    }
    if force_now {
        state.last_reconcile_ms.store(now_ms, Ordering::Relaxed);
    }

    let paths = state.paths.clone();
    let clips_dir = state.recorder.config.read().buffer.clips_dir.clone();
    let thumbnails = state.recorder.thumbnails.clone();
    in_background(move || {
        let catalog = ClipCatalog::open(&paths.db_file)?;
        let done = reconcile(&catalog, &clips_dir, &thumbnails)?;
        if done.missing == 0 && done.changed_the_library() {
            let _ = app.emit("library-reconciled", 0);
        }
        let swept = sweep_orphan_previews(&paths.previews_dir, &catalog);
        if swept > 0 {
            tracing::info!("Removed {swept} orphaned editor cache folder(s)");
        }
        Ok(done.missing)
    })
    .await
}

#[tauri::command]
pub(crate) async fn star_clip(state: State<'_, StudioState>, clip_id: String, starred: bool) -> Result<(), String> {
    validate_safe_id(&clip_id, "clip_id")?;
    with_catalogue(&state, move |db| db.set_starred(&[clip_id], starred)).await
}

/// An empty title takes the clip's own name back: it is called by its game and time again.
#[tauri::command]
pub(crate) async fn rename_clip(state: State<'_, StudioState>, clip_id: String, title: String) -> Result<(), String> {
    validate_safe_id(&clip_id, "clip_id")?;
    with_catalogue(&state, move |db| db.rename_clip(&clip_id, &title)).await
}

/// Deletes a clip as the user confirmed it, at once and without Undo
/// ([`super::library::delete_clips`] has it). `keep_file` says which question they were
/// asked: `true` for "remove from the Library; the file stays where it is" (a clip that
/// could not be reached), absent or `false` for "delete the file". On that first path no
/// video file is ever deleted, whatever has changed since the question was put.
#[tauri::command]
pub(crate) async fn delete_clip(
    state: State<'_, StudioState>,
    clip_id: String,
    keep_file: Option<bool>,
) -> Result<DeleteClipOutcome, String> {
    validate_safe_id(&clip_id, "clip_id")?;
    let keep_file = keep_file.unwrap_or(false);
    if !keep_file && state.recorder.clips_in_use.contains(&clip_id) {
        return Err(format!("It was not deleted: {CLIP_IS_IN_USE}."));
    }
    let paths = state.paths.clone();
    in_background(move || {
        let outcome: DeleteClipOutcome = ClipCatalog::open(&paths.db_file)?
            // For good where there is no Recycle Bin: that is what they were asked.
            .delete_clip_as_confirmed(&clip_id, keep_file, &mut |file| recycle::remove_as_told(file, true))?
            .into();
        // The editor's cache goes with the entry, and only with it.
        if matches!(
            outcome,
            DeleteClipOutcome::Deleted
                | DeleteClipOutcome::EntryRemoved { .. }
                | DeleteClipOutcome::NotFound
        ) {
            drop_editor_cache(&paths, &clip_id);
        }
        Ok(outcome)
    })
    .await
}

/// Removes from the Library the clips in `clip_ids` that still cannot be reached, and says
/// how many went. `clip_ids` are the clips the user was shown and confirmed. Only entries
/// (and LumaClip's own thumbnails and editor caches) go: no video file is touched.
#[tauri::command]
pub(crate) async fn remove_offline_clips(
    state: State<'_, StudioState>,
    clip_ids: Vec<String>,
) -> Result<usize, String> {
    for id in &clip_ids {
        validate_safe_id(id, "clip_id")?;
    }
    let paths = state.paths.clone();
    in_background(move || {
        let removed = ClipCatalog::open(&paths.db_file)?.remove_unreachable_entries(&clip_ids)?;
        for id in &removed {
            drop_editor_cache(&paths, id);
        }
        Ok(removed.len())
    })
    .await
}

#[tauri::command]
pub(crate) async fn get_storage_stats(state: State<'_, StudioState>) -> Result<StorageStats, String> {
    let paths = state.paths.clone();
    let db_arc = Arc::clone(&state.db);
    tokio::task::spawn_blocking(move || -> Result<StorageStats, String> {
        let cfg = load_config_for(&paths)?;
        let db = db_arc.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
        let unstarred_bytes = db.unstarred_storage_bytes().map_err(|e| format!("{e:#}"))?;
        Ok(StorageStats {
            unstarred_bytes,
            cap_gb: cfg.buffer.max_unstarred_storage_gb,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Applies the storage rule now instead of after the next save. Says how many clips went.
#[tauri::command]
pub(crate) async fn prune_unstarred(state: State<'_, StudioState>) -> Result<usize, String> {
    let db_file = state.paths.db_file.clone();
    let buffer = state.recorder.config.read().buffer.clone();
    let in_use = state.recorder.clips_in_use.clone();
    in_background(move || {
        let rules = TidyRules {
            max_gb: buffer.max_unstarred_storage_gb,
            keep: &|id| in_use.contains(id),
            clips_dir: &resolve_storage_layout(&buffer.clips_dir).clips_dir,
            now: chrono::Utc::now(),
        };
        let receipt = ClipCatalog::open(&db_file)?.tidy(&rules, &mut recycle::remove_by_the_rule)?;
        Ok(receipt.removed.len())
    })
    .await
}

#[tauri::command]
pub(crate) async fn open_clips_folder(state: State<'_, StudioState>) -> Result<(), String> {
    let paths = state.paths.clone();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let cfg = load_config_for(&paths)?;
        let layout = resolve_storage_layout(&cfg.buffer.clips_dir);
        let _ = std::fs::create_dir_all(&layout.clips_dir);
        let _ = std::fs::create_dir_all(&layout.exports_dir);
        let url = layout.root.to_string_lossy().into_owned();
        open_url_shell(&url).map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn open_exports_folder(state: State<'_, StudioState>) -> Result<(), String> {
    let paths = state.paths.clone();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let cfg = load_config_for(&paths)?;
        let layout = resolve_storage_layout(&cfg.buffer.clips_dir);
        let _ = std::fs::create_dir_all(&layout.exports_dir);
        let url = layout.exports_dir.to_string_lossy().into_owned();
        open_url_shell(&url).map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| e.to_string())?
}
