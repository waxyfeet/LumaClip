//! Commands for the Library: the list, stars, names, deleting, storage.

use crate::*;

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

#[tauri::command]
pub(crate) async fn list_clips(
    app: AppHandle,
    state: State<'_, StudioState>,
    query: ClipQuery,
) -> Result<Vec<ClipRecord>, String> {
    let db_arc = Arc::clone(&state.db);
    let last_reconcile = Arc::clone(&state.last_reconcile_ms);
    let db_file = state.paths.db_file.clone();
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
                    if let Ok(cat) = ClipCatalog::open(&db_file) {
                        if let Ok(removed) = cat.reconcile_missing_files() {
                            if removed > 0 {
                                let _ = app.emit("library-reconciled", removed);
                            }
                        }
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
            db.clip_files().map_err(|e| format!("{e:#}"))?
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

#[tauri::command]
pub(crate) async fn reconcile_library(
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

    let db_file = state.paths.db_file.clone();
    let previews_dir = state.paths.previews_dir.clone();
    tokio::task::spawn_blocking(move || -> Result<usize, String> {
        let cat = ClipCatalog::open(&db_file).map_err(|e| format!("{e:#}"))?;
        let removed = cat.reconcile_missing_files().map_err(|e| format!("{e:#}"))?;
        let swept = sweep_orphan_previews(&previews_dir, &cat);
        if swept > 0 {
            tracing::info!("Removed {swept} orphaned editor cache folder(s)");
        }
        Ok(removed)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn star_clip(state: State<'_, StudioState>, clip_id: String, starred: bool) -> Result<(), String> {
    validate_safe_id(&clip_id, "clip_id")?;
    let db_arc = Arc::clone(&state.db);
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let db = db_arc.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
        db.set_starred(&clip_id, starred).map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn rename_clip(state: State<'_, StudioState>, clip_id: String, title: String) -> Result<(), String> {
    validate_safe_id(&clip_id, "clip_id")?;
    let trimmed = title.trim().to_string();
    if trimmed.is_empty() {
        return Err("Clip title cannot be empty".into());
    }
    let db_arc = Arc::clone(&state.db);
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let db = db_arc.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
        db.rename_clip(&clip_id, &trimmed).map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Deletes a clip as the user confirmed it. `keep_file` says which question they were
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
    let db_arc = Arc::clone(&state.db);
    let preview_dir = state.paths.previews_dir.join(&clip_id);
    tokio::task::spawn_blocking(move || -> Result<DeleteClipOutcome, String> {
        let outcome: DeleteClipOutcome = {
            let db = db_arc.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
            db.delete_clip_as_confirmed(&clip_id, keep_file.unwrap_or(false))
                .map_err(|e| format!("{e:#}"))?
                .into()
        };
        // The editor's cache goes with the entry, and only with it.
        if matches!(
            outcome,
            DeleteClipOutcome::Deleted
                | DeleteClipOutcome::EntryRemoved { .. }
                | DeleteClipOutcome::NotFound
        ) {
            let _ = std::fs::remove_dir_all(preview_dir);
        }
        Ok(outcome)
    })
    .await
    .map_err(|e| e.to_string())?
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
    let db_arc = Arc::clone(&state.db);
    let previews_dir = state.paths.previews_dir.clone();
    tokio::task::spawn_blocking(move || -> Result<usize, String> {
        let removed = {
            let db = db_arc.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
            db.remove_unreachable_entries(&clip_ids)
                .map_err(|e| format!("{e:#}"))?
        };
        for id in &removed {
            let _ = std::fs::remove_dir_all(previews_dir.join(id));
        }
        Ok(removed.len())
    })
    .await
    .map_err(|e| e.to_string())?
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

#[tauri::command]
pub(crate) async fn prune_unstarred(state: State<'_, StudioState>) -> Result<usize, String> {
    let paths = state.paths.clone();
    let db_arc = Arc::clone(&state.db);
    tokio::task::spawn_blocking(move || -> Result<usize, String> {
        let cfg = load_config_for(&paths)?;
        let db = db_arc.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
        db.prune_unstarred_to_cap(cfg.buffer.max_unstarred_storage_gb)
            .map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| e.to_string())?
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
