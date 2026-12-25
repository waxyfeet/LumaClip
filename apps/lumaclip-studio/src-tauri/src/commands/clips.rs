//! Commands for the Library: the list, stars, names, deleting, storage.

use super::library::{drop_editor_cache, in_background, with_catalogue};
use crate::*;
use lumaclip_core::Reconciled;
use lumaclip_daemon::thumbnails::ThumbnailQueue;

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

/// Compares the Library with the files, and asks for a picture of every clip that is back.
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
            tracing::info!("Removed what the editor had made of {swept} clip(s) that are gone or have changed");
        }
        Ok(done.missing)
    })
    .await
}

/// An empty title takes the clip's own name back: it is called by its game and time again.
#[tauri::command]
pub(crate) async fn rename_clip(state: State<'_, StudioState>, clip_id: String, title: String) -> Result<(), String> {
    validate_safe_id(&clip_id, "clip_id")?;
    with_catalogue(&state, move |db| db.rename_clip(&clip_id, &title)).await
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
