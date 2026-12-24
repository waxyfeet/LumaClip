//! Commands for the Library that came with evenings: several clips at once, deleting with
//! Undo, the moment, what is kept with a clip, the storage rule.

use crate::tray::RecorderEventPayload;
use crate::*;
use anyhow::Context;
use chrono::Utc;
use lumaclip_core::{storage_outlook, ClipsInUse, DeletesFinished, CLIP_IS_IN_USE, UNDO_SECS};
use lumaclip_daemon::recycle;
use std::collections::HashSet;
use std::thread::JoinHandle;
use std::time::Duration;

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

/// Runs `work` where it can take its time, away from the threads that answer the window.
pub(super) async fn in_background<T: Send + 'static>(
    work: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("{e:#}"))
}

/// Runs something short on the program's connection to the catalogue. What asks Windows
/// about drives or moves files opens a connection of its own, or everything else would have
/// to wait for it.
pub(super) async fn with_catalogue<T: Send + 'static>(
    state: &StudioState,
    work: impl FnOnce(&ClipCatalog) -> anyhow::Result<T> + Send + 'static,
) -> Result<T, String> {
    let db = Arc::clone(&state.db);
    in_background(move || work(&*db.lock().map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?)).await
}

fn validate_clip_ids(clip_ids: &[String]) -> Result<(), String> {
    clip_ids.iter().try_for_each(|id| validate_safe_id(id, "clip_id"))
}

/// Removes what the editor has prepared for a clip that is gone.
pub(super) fn drop_editor_cache(paths: &LumaClipPaths, clip_id: &str) {
    if is_safe_id(clip_id) {
        let _ = std::fs::remove_dir_all(paths.previews_dir.join(clip_id));
    }
}

#[tauri::command]
pub(crate) async fn get_clip(state: State<'_, StudioState>, clip_id: String) -> Result<Option<ClipRecord>, String> {
    validate_safe_id(&clip_id, "clip_id")?;
    with_catalogue(&state, move |db| db.get_clip(&clip_id)).await
}

#[tauri::command]
pub(crate) async fn set_clips_starred(
    state: State<'_, StudioState>,
    clip_ids: Vec<String>,
    starred: bool,
) -> Result<(), String> {
    validate_clip_ids(&clip_ids)?;
    with_catalogue(&state, move |db| db.set_starred(&clip_ids, starred)).await
}

/// Sets the moment the clip is about (`null`: back to the one worked out) and makes its
/// picture again, which is announced with `thumbnail_ready`.
#[tauri::command]
pub(crate) async fn set_clip_moment(
    state: State<'_, StudioState>,
    clip_id: String,
    moment_ms: Option<u64>,
) -> Result<ClipRecord, String> {
    validate_safe_id(&clip_id, "clip_id")?;
    let clip = with_catalogue(&state, move |db| {
        db.set_moment(&clip_id, moment_ms)?;
        db.get_clip(&clip_id)?.context("The clip is not in the Library any more.")
    })
    .await?;
    state.recorder.thumbnails.request(&clip.id);
    Ok(clip)
}

#[tauri::command]
pub(crate) async fn mark_clips_reviewed(state: State<'_, StudioState>, clip_ids: Vec<String>) -> Result<(), String> {
    validate_clip_ids(&clip_ids)?;
    with_catalogue(&state, move |db| db.mark_reviewed(&clip_ids, Utc::now())).await
}

/// Keeps the editor's work with the clip (`null` forgets it). The recording is not touched.
#[tauri::command]
pub(crate) async fn save_clip_edit(
    state: State<'_, StudioState>,
    clip_id: String,
    edit: Option<jobs::ClipEdit>,
) -> Result<(), String> {
    validate_safe_id(&clip_id, "clip_id")?;
    let edit = edit.map(|e| edit_as_json(&e)).transpose()?;
    with_catalogue(&state, move |db| db.save_edit(&clip_id, edit.as_ref())).await
}

/// Every list of clips carries the edits with it, so one must not be of any size.
const LARGEST_EDIT: usize = 64 * 1024;

fn edit_as_json(edit: &jobs::ClipEdit) -> Result<serde_json::Value, String> {
    let json = serde_json::to_value(edit).map_err(|e| e.to_string())?;
    if json.to_string().len() > LARGEST_EDIT {
        return Err("There is too much in this edit to keep it with the clip.".into());
    }
    Ok(json)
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
pub(crate) async fn delete_clips(
    app: AppHandle,
    state: State<'_, StudioState>,
    clip_ids: Vec<String>,
) -> Result<DeleteBatch, String> {
    validate_clip_ids(&clip_ids)?;
    let paths = state.paths.clone();
    let in_use = state.recorder.clips_in_use.clone();
    in_background(move || {
        let catalog = ClipCatalog::open(&paths.db_file)?;
        let batch = begin_delete(&catalog, &clip_ids, &in_use, &recycle::has_recycle_bin)?;
        if !batch.clip_ids.is_empty() {
            finish_when_undo_is_over(app, paths, in_use, batch.token.clone());
        }
        Ok(batch)
    })
    .await
}

/// Takes clips out of the Library, apart from those that something is working with or whose
/// place is away. Finds out for each what will become of its file, so that the user can be
/// told while there is still Undo.
fn begin_delete(
    catalog: &ClipCatalog,
    clip_ids: &[String],
    in_use: &ClipsInUse,
    has_recycle_bin: &dyn Fn(&Path) -> bool,
) -> anyhow::Result<DeleteBatch> {
    let wanted: HashSet<&String> = clip_ids.iter().collect();
    let mut clips = catalog.stored_clips()?;
    clips.retain(|c| wanted.contains(&c.id));
    let files: Vec<_> = clips.iter().map(|c| (c.id.clone(), c.file_path.clone())).collect();
    let away = unreachable_clips(&files);

    let mut going = Vec::new();
    let mut kept = Vec::new();
    for clip in clips {
        let hindered = if in_use.contains(&clip.id) {
            Some(CLIP_IS_IN_USE.to_string())
        } else {
            away.get(&clip.id).map(|place| place.in_words())
        };
        match hindered {
            Some(reason) => kept.push(NotDeleted {
                clip_id: clip.id,
                title: clip.title,
                reason,
            }),
            None => going.push((clip.id, !has_recycle_bin(&clip.file_path))),
        }
    }
    let token = Uuid::new_v4().to_string();
    Ok(DeleteBatch {
        clip_ids: catalog.begin_delete(&token, &going, Utc::now())?,
        token,
        undo_secs: UNDO_SECS,
        to_recycle_bin: going.iter().all(|(_, for_good)| !for_good),
        kept,
    })
}

/// Sees to it that the files of a batch go. When LumaClip is quit before that, or the
/// catalogue cannot be written, the next start does it ([`spawn_housekeeping`]).
fn finish_when_undo_is_over(app: AppHandle, paths: LumaClipPaths, in_use: ClipsInUse, token: String) {
    // The window counts from when it has the answer, and its Undo takes a moment to arrive.
    const FIRST_TRY: u32 = UNDO_SECS + 2;
    const LATER_TRIES: [u32; 2] = [30, 300];
    let finish = move || {
        for secs in std::iter::once(FIRST_TRY).chain(LATER_TRIES) {
            std::thread::sleep(Duration::from_secs(secs.into()));
            let in_use = |id: &str| in_use.contains(id);
            match finish_deletes(&paths, Some(&token), &in_use, &mut recycle::remove_as_told) {
                Ok(done) => {
                    for clip in &done.kept {
                        let message = format!("\"{}\" was not deleted: {}.", clip.title, clip.reason);
                        let _ = app.emit("recorder-event", RecorderEventPayload::PipelineError { message });
                    }
                    if !done.kept.is_empty() {
                        // They are in the Library again.
                        let _ = app.emit("library-reconciled", 0);
                    }
                    if done.put_off == 0 {
                        return;
                    }
                }
                Err(e) => tracing::warn!("Could not finish a delete: {e:#}"),
            }
        }
    };
    if let Err(e) = std::thread::Builder::new().name("lumaclip-delete".into()).spawn(finish) {
        tracing::warn!("The files of deleted clips go at the next start: {e}");
    }
}

/// [`ClipCatalog::finish_deletes`], and what the editor had prepared for the clips goes too.
fn finish_deletes(
    paths: &LumaClipPaths,
    batch: Option<&str>,
    in_use: &dyn Fn(&str) -> bool,
    remove: &mut dyn FnMut(&Path, bool) -> anyhow::Result<bool>,
) -> anyhow::Result<DeletesFinished> {
    let done = ClipCatalog::open(&paths.db_file)?.finish_deletes(batch, Utc::now(), in_use, remove)?;
    for id in &done.gone {
        drop_editor_cache(paths, id);
    }
    Ok(done)
}

/// Puts back what a [`delete_clips`] took; says how many clips came back.
#[tauri::command]
pub(crate) async fn undo_delete(state: State<'_, StudioState>, token: String) -> Result<u32, String> {
    validate_safe_id(&token, "token")?;
    with_catalogue(&state, move |db| Ok(db.undo_delete(&token, Utc::now())?.len() as u32)).await
}

/// `cap_gb`: a limit that is being tried in Settings; `None`: the one that is saved.
#[tauri::command]
pub(crate) async fn get_storage_outlook(
    state: State<'_, StudioState>,
    cap_gb: Option<u32>,
) -> Result<StorageOutlook, String> {
    let db_file = state.paths.db_file.clone();
    let buffer = state.recorder.config.read().buffer.clone();
    in_background(move || {
        let clips_dir = resolve_storage_layout(&buffer.clips_dir).clips_dir;
        let clips = ClipCatalog::open(&db_file)?.stored_clips()?;
        Ok(outlook(clips, &clips_dir, cap_gb.unwrap_or(buffer.max_unstarred_storage_gb)))
    })
    .await
}

fn outlook(mut clips: Vec<lumaclip_core::StoredClip>, clips_dir: &Path, cap_gb: u32) -> StorageOutlook {
    let drive = ClipCatalog::drive_name(clips_dir);
    let files: Vec<_> = clips.iter().map(|c| (c.id.clone(), c.file_path.clone())).collect();
    let (dir, root) = (clips_dir.to_path_buf(), PathBuf::from(&drive));
    let answer = ask_windows(DRIVES_ANSWER_WITHIN, move || {
        // The folder does not exist before the first clip.
        let free = recycle::free_space_bytes(&dir).or_else(|| recycle::free_space_bytes(&root));
        (free, unreachable_clips(&files))
    });
    // Without an answer everything counts: a drive that sleeps is still there.
    let (drive_free_bytes, away) = answer.unwrap_or_default();
    clips.retain(|c| !away.contains_key(&c.id));

    let figures = storage_outlook(&clips, cap_gb, Utc::now());
    StorageOutlook {
        used_bytes: figures.used_bytes,
        starred_bytes: figures.starred_bytes,
        cap_bytes: figures.cap_bytes,
        room_for: figures.room_for,
        next_ids: figures.next_ids,
        next_bytes: figures.next_bytes,
        over_count: figures.over_count,
        over_bytes: figures.over_bytes,
        drive,
        drive_free_bytes,
    }
}

const DRIVES_ANSWER_WITHIN: Duration = Duration::from_secs(2);

/// Waits only so long for an answer from Windows: about a network drive that sleeps or is
/// off it can take a minute. While that answer is outstanding nothing more is asked, so
/// that the questions do not pile up.
fn ask_windows<T: Send + 'static>(
    patience: Duration,
    question: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    static UNANSWERED: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);
    let mut unanswered = UNANSWERED.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if unanswered.as_ref().is_some_and(|thread| !thread.is_finished()) {
        return None;
    }
    let (tell, hear) = std::sync::mpsc::channel();
    let asking = std::thread::Builder::new().name("lumaclip-drives".into()).spawn(move || {
        let _ = tell.send(question());
    });
    *unanswered = asking.ok();
    let answer = hear.recv_timeout(patience).ok();
    if answer.is_some() {
        *unanswered = None;
    }
    answer
}

/// A little after start, in the background: finishes deletes whose time for Undo ended
/// while LumaClip was not running.
pub(crate) fn spawn_housekeeping(paths: &LumaClipPaths) {
    let paths = paths.clone();
    let _ = std::thread::Builder::new().name("lumaclip-housekeeping".into()).spawn(move || {
        std::thread::sleep(Duration::from_secs(20));
        // Nothing can be working with a clip that has been out of the Library since before.
        match finish_deletes(&paths, None, &|_| false, &mut recycle::remove_as_told) {
            Ok(done) if done == DeletesFinished::default() => {}
            Ok(done) => tracing::info!(
                "Deletes from before this start: {} clip(s) gone, {} back in the Library",
                done.gone.len(),
                done.kept.len()
            ),
            Err(e) => tracing::warn!("Could not finish deletes from before this start: {e:#}"),
        }
    });
}
