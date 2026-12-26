//! Commands for the Library that came with evenings: several clips at once, deleting with
//! Undo, the moment, what is kept with a clip, the storage rule.

use crate::events::RecorderEventPayload;
use crate::*;
use anyhow::Context;
use chrono::Utc;
use lumaclip_core::{
    on_same_drive, storage_outlook, ClipsInUse, DeletesFinished, KeptClip, StoredClip, TidyReceipt, CLIP_IS_IN_USE,
    UNDO_SECS,
};
use lumaclip_daemon::recycle::{self, Bins, ForGood};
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

impl From<KeptClip> for NotDeleted {
    fn from(KeptClip { id, title, reason }: KeptClip) -> Self {
        Self { clip_id: id, title, reason }
    }
}

/// Clips that are gone from the Library and not yet from the disk.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct DeleteBatch {
    /// For [`undo_delete`].
    pub(crate) token: String,
    pub(crate) clip_ids: Vec<String>,
    /// How long Undo is offered; after that the files go.
    pub(crate) undo_secs: u32,
    /// How many clips Undo brings back: these, and the ones deleted just before, which wait
    /// as long as these do.
    pub(crate) undo_count: u32,
    /// So many of those will be deleted for good: there is no Recycle Bin for them, or it is
    /// too small for all of them.
    pub(crate) for_good_count: u32,
    /// `false`: at least one will be deleted for good.
    pub(crate) to_recycle_bin: bool,
    pub(crate) kept: Vec<NotDeleted>,
}

/// The storage rule in figures. The window makes the sentence. The rule is about the drive
/// that new clips go to, and so is all of this.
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
    /// So many of those are deleted for good.
    pub(crate) over_for_good: u32,
    /// Why what goes next is deleted for good: "no_bin", "bin_too_small" (for all of it),
    /// "nearly_full" (by the time it goes). `None`: it goes to the Recycle Bin, as far as
    /// Windows says.
    pub(crate) for_good: Option<&'static str>,
    /// Clips on other drives: they stay, and do not count.
    pub(crate) elsewhere: u32,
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
pub(crate) fn drop_editor_cache(paths: &LumaClipPaths, clip_id: &str) {
    if is_safe_id(clip_id) {
        let _ = std::fs::remove_dir_all(paths.previews_dir.join(clip_id));
    }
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
        let mut bins = Bins::default();
        let batch = begin_delete(&catalog, &clip_ids, &in_use, &mut |file| bins.turns_away(file).is_some())?;
        if !batch.clip_ids.is_empty() {
            finish_when_undo_is_over(app, paths, in_use, batch.token.clone());
        }
        Ok(batch)
    })
    .await
}

/// Takes clips out of the Library, apart from those that something is working with or whose
/// place is away. Finds out for each what will become of its file, so that the user can be
/// told while there is still Undo. `goes_for_good` is asked about one file after the other
/// and takes into account what it has said before.
fn begin_delete(
    catalog: &ClipCatalog,
    clip_ids: &[String],
    in_use: &ClipsInUse,
    goes_for_good: &mut dyn FnMut(&Path) -> bool,
) -> anyhow::Result<DeleteBatch> {
    let wanted: HashSet<&String> = clip_ids.iter().collect();
    let mut clips = catalog.stored_clips()?;
    clips.retain(|c| wanted.contains(&c.id));
    let files: Vec<_> = clips.iter().map(|c| (c.id.clone(), c.file_path.clone())).collect();
    let away = unreachable_clips(&files);

    // What was deleted just before goes into the same Recycle Bins, and was promised that.
    for file in catalog.files_for_the_bin()? {
        goes_for_good(&file);
    }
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
            None => going.push((clip.id, goes_for_good(&clip.file_path))),
        }
    }
    let token = Uuid::new_v4().to_string();
    let begun = catalog.begin_delete(&token, &going, Utc::now())?;
    Ok(DeleteBatch {
        token,
        clip_ids: begun.taken_out,
        undo_secs: UNDO_SECS,
        undo_count: begun.undo_count,
        for_good_count: begun.for_good_count,
        to_recycle_bin: begun.for_good_count == 0,
        kept,
    })
}

/// Sees to it that the files of a batch go, unless they have become a part of a later one.
/// When LumaClip is quit before that, or the catalogue cannot be written, the next start
/// does it ([`spawn_housekeeping`]).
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
                    if !done.kept.is_empty() {
                        let kept = done.kept.into_iter().map(NotDeleted::from).collect();
                        let _ = app.emit("recorder-event", RecorderEventPayload::ClipsKept { kept });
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

/// `cap_gb`, `clips_dir`: a limit and a clips folder that are being tried in Settings;
/// `None`: the ones that are saved.
#[tauri::command]
pub(crate) async fn get_storage_outlook(
    state: State<'_, StudioState>,
    cap_gb: Option<u32>,
    clips_dir: Option<PathBuf>,
) -> Result<StorageOutlook, String> {
    let db_file = state.paths.db_file.clone();
    let buffer = state.recorder.config.read().buffer.clone();
    in_background(move || {
        let clips_dir = resolve_storage_layout(&clips_dir.unwrap_or(buffer.clips_dir)).clips_dir;
        let clips = ClipCatalog::open(&db_file)?.stored_clips()?;
        Ok(outlook(clips, &clips_dir, cap_gb.unwrap_or(buffer.max_unstarred_storage_gb)))
    })
    .await
}

fn outlook(mut clips: Vec<StoredClip>, clips_dir: &Path, cap_gb: u32) -> StorageOutlook {
    let drive = ClipCatalog::drive_name(clips_dir);
    let all = clips.len();
    clips.retain(|c| on_same_drive(&c.file_path, clips_dir));
    let elsewhere = (all - clips.len()) as u32;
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

    let mut figures = storage_outlook(&clips, cap_gb, Utc::now());
    let a_clip = clips_dir.join("clip.mp4");
    let mut going = std::mem::take(&mut figures.going);
    if going.is_empty() {
        going.push((a_clip.clone(), 0));
    }
    // Until the limit is reached the clips take some more of what is free now.
    let until_then = figures.cap_bytes.saturating_sub(figures.used_bytes);
    let free_then = drive_free_bytes.map(|free| free.saturating_sub(until_then));
    let (gone, why) = ask_windows(DRIVES_ANSWER_WITHIN, move || {
        // Of a drive without a bin only once: each answer about a network drive takes long.
        let there_is_one = recycle::has_recycle_bin(&a_clip);
        let mut bins = Bins::default();
        deleted_for_good(&going, free_then, &mut |file| {
            if there_is_one { bins.turns_away(file) } else { Some(ForGood::NoBin) }
        })
    })
    .unwrap_or_default();
    StorageOutlook {
        used_bytes: figures.used_bytes,
        starred_bytes: figures.starred_bytes,
        cap_bytes: figures.cap_bytes,
        room_for: figures.room_for,
        next_ids: figures.next_ids,
        next_bytes: figures.next_bytes,
        over_count: figures.over_count,
        over_bytes: figures.over_bytes,
        over_for_good: gone.min(figures.over_count),
        for_good: why.filter(|_| cap_gb > 0).map(|why| match why {
            ForGood::NoBin => "no_bin",
            ForGood::BinTooSmall => "bin_too_small",
            ForGood::NearlyFull => "nearly_full",
        }),
        elsewhere,
        drive,
        drive_free_bytes,
    }
}

/// How many of these clips the storage rule deletes for good, in this order, and why the
/// first of them. `free`: what is free when it begins. `turned_away`: why the Recycle Bin
/// does not take a file; only asked about those that are to go there.
fn deleted_for_good(
    going: &[(PathBuf, u64)],
    mut free: Option<u64>,
    turned_away: &mut dyn FnMut(&Path) -> Option<ForGood>,
) -> (u32, Option<ForGood>) {
    let (mut gone, mut why) = (0, None);
    for (file, bytes) in going {
        if let Some(reason) = recycle::nearly_full(free).or_else(|| turned_away(file)) {
            gone += 1;
            why = why.or(Some(reason));
            // In the Recycle Bin it would take as much room as before.
            free = free.map(|free| free.saturating_add(*bytes));
        }
    }
    (gone, why)
}

/// What the storage rule has deleted and nobody has read about yet; `null`: nothing.
#[tauri::command]
pub(crate) async fn get_tidy_receipt(state: State<'_, StudioState>) -> Result<Option<TidyReceipt>, String> {
    with_catalogue(&state, |db| db.unread_receipt()).await
}

/// The user has read that these clips are gone.
#[tauri::command]
pub(crate) async fn confirm_tidy_receipt(state: State<'_, StudioState>, clip_ids: Vec<String>) -> Result<(), String> {
    validate_clip_ids(&clip_ids)?;
    with_catalogue(&state, move |db| db.receipt_was_read(&clip_ids)).await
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
        super::pictures::finish_old_deletes(&paths);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Everything LumaClip keeps, in a folder of its own for one test.
    struct Home(LumaClipPaths);

    impl Home {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("lumaclip_library_{}", Uuid::new_v4()));
            for dir in ["clips", "pictures", "previews"] {
                std::fs::create_dir_all(root.join(dir)).unwrap();
            }
            Self(LumaClipPaths {
                config_dir: root.clone(),
                data_dir: root.clone(),
                cache_dir: root.clone(),
                default_clips_dir: root.join("clips"),
                config_file: root.join("config.toml"),
                db_file: root.join("clips.db"),
                ring_file: root.join("ring.luma"),
                thumbnails_dir: root.join("pictures"),
                previews_dir: root.join("previews"),
            })
        }

        fn catalog(&self) -> ClipCatalog {
            ClipCatalog::open(&self.0.db_file).unwrap()
        }

        /// A clip in `folder`, with its picture and what the editor has prepared for it. Its
        /// file is there when the folder is.
        fn clip(&self, id: &str, folder: &str) -> PathBuf {
            let file = self.0.data_dir.join(folder).join(format!("{id}.mp4"));
            let _ = std::fs::write(&file, b"video");
            std::fs::write(self.picture(id), b"picture").unwrap();
            std::fs::create_dir_all(self.prepared(id)).unwrap();
            self.catalog()
                .insert_clip(&ClipRecord {
                    id: id.into(),
                    title: format!("Clip {id}"),
                    file_path: file.clone(),
                    thumbnail_path: Some(self.picture(id)),
                    created_at: Utc::now(),
                    file_size_bytes: 1000,
                    ..Default::default()
                })
                .unwrap();
            file
        }

        fn picture(&self, id: &str) -> PathBuf {
            self.0.thumbnails_dir.join(format!("{id}.jpg"))
        }

        fn prepared(&self, id: &str) -> PathBuf {
            self.0.previews_dir.join(id)
        }

        fn library(&self) -> Vec<String> {
            let clips = self.catalog().list_clips(&ClipQuery::default()).unwrap();
            sorted(clips.into_iter().map(|c| c.id).collect())
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0.data_dir);
        }
    }

    fn sorted(mut ids: Vec<String>) -> Vec<String> {
        ids.sort();
        ids
    }

    fn ids(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|id| id.to_string()).collect()
    }

    #[test]
    fn a_delete_says_of_every_clip_what_will_become_of_it() {
        let home = Home::new();
        let plain = home.clip("plain", "clips");
        home.clip("open", "clips");
        home.clip("card", "clips");
        home.clip("away", "folder that is away");
        let in_use = ClipsInUse::default();
        let _editor = in_use.hold("open");
        let mut no_bin = |file: &Path| file.ends_with("card.mp4");
        let mut delete =
            |wanted: &[&str]| begin_delete(&home.catalog(), &ids(wanted), &in_use, &mut no_bin).unwrap();

        let first = delete(&["plain", "open", "away", "unknown"]);
        assert_eq!((&first.clip_ids, first.undo_count), (&ids(&["plain"]), 1));
        assert!(first.to_recycle_bin);
        assert_eq!(first.undo_secs, 10);
        let away = home.0.data_dir.join("folder that is away");
        let mut kept: Vec<_> = first.kept.iter().map(|k| (k.title.as_str(), k.reason.clone())).collect();
        kept.sort();
        assert_eq!(
            kept,
            [
                ("Clip away", format!("its folder was not found: {}", away.display())),
                ("Clip open", CLIP_IS_IN_USE.to_string()),
            ]
        );
        assert_eq!(home.library(), ids(&["away", "card", "open"]));
        assert!(plain.exists(), "nothing happens to a file before the time for Undo is over");

        // One without a Recycle Bin is enough for the warning. Undo is for both deletes.
        home.clip("other", "clips");
        let second = delete(&["other", "card"]);
        assert_eq!(sorted(second.clip_ids), ids(&["card", "other"]));
        assert_eq!((second.undo_count, second.for_good_count, second.to_recycle_bin), (3, 1, false));
        assert_ne!(first.token, second.token);
        assert_eq!(home.catalog().undo_delete(&second.token, Utc::now()).unwrap().len(), 3);
        assert_eq!(home.library(), ids(&["away", "card", "open", "other", "plain"]));
    }

    /// Windows makes room in a full Recycle Bin by throwing out what went in first.
    #[test]
    fn what_does_not_fit_into_the_recycle_bin_with_the_others_is_said_to_go_for_good() {
        let home = Home::new();
        for id in ["a", "b", "c", "d"] {
            home.clip(id, "clips");
        }
        let delete = |wanted: &[&str]| {
            let mut room = 2;
            let mut no_room = |_: &Path| {
                room -= 1;
                room < 0
            };
            let batch = begin_delete(&home.catalog(), &ids(wanted), &ClipsInUse::default(), &mut no_room).unwrap();
            (batch.undo_count, batch.for_good_count, batch.token)
        };
        let (count, for_good, token) = delete(&["a", "b", "c"]);
        assert_eq!((count, for_good), (3, 1));
        home.catalog().undo_delete(&token, Utc::now()).unwrap();
        // One after the other within the time for Undo: together they are no smaller.
        assert_eq!((delete(&["a"]).1, delete(&["b"]).1, delete(&["c"]).1, delete(&["d"]).1), (0, 0, 1, 2));
    }

    #[test]
    fn what_was_prepared_for_a_clip_goes_when_its_file_does() {
        let home = Home::new();
        let gone = home.clip("gone", "clips");
        let locked = home.clip("locked", "clips");
        let batch =
            begin_delete(&home.catalog(), &ids(&["gone", "locked"]), &ClipsInUse::default(), &mut |_| false).unwrap();
        // The Library is looked at in between: Undo still needs all of it.
        assert_eq!(sweep_orphan_previews(&home.0.previews_dir, &home.catalog()), 0);
        assert!(home.picture("gone").exists());

        let mut remove = |file: &Path, for_good: bool| {
            assert!(!for_good);
            anyhow::ensure!(!file.ends_with("locked.mp4"), "another program has the file open");
            std::fs::remove_file(file)?;
            Ok(true)
        };
        let done = finish_deletes(&home.0, Some(&batch.token), &|_| false, &mut remove).unwrap();
        assert_eq!(done.gone, ids(&["gone"]));
        assert!(!gone.exists() && !home.picture("gone").exists() && !home.prepared("gone").exists());
        assert_eq!(done.kept.len(), 1);
        assert_eq!(done.kept[0].reason, "another program has the file open");
        assert!(locked.exists() && home.picture("locked").exists() && home.prepared("locked").exists());
        assert_eq!(home.library(), ids(&["locked"]));
    }

    #[test]
    fn the_next_start_finishes_what_was_deleted_before_it_and_leaves_what_undo_can_bring_back() {
        let home = Home::new();
        let before = home.clip("before", "clips");
        let just_now = home.clip("just-now", "clips");
        let a_minute_ago = Utc::now() - chrono::Duration::minutes(1);
        // LumaClip was quit in between, so nobody has moved the first file.
        home.catalog().begin_delete("a", &[("before".into(), true)], a_minute_ago).unwrap();
        home.catalog().begin_delete("b", &[("just-now".into(), false)], Utc::now()).unwrap();

        let mut told = Vec::new();
        let mut remove = |file: &Path, for_good: bool| {
            told.push((file.to_path_buf(), for_good));
            std::fs::remove_file(file)?;
            Ok(false)
        };
        let done = finish_deletes(&home.0, None, &|_| false, &mut remove).unwrap();
        assert_eq!(done.gone, ids(&["before"]));
        // As the user was told when it was deleted.
        assert_eq!(told, [(before, true)]);
        assert!(!home.prepared("before").exists());
        assert!(just_now.exists());
        assert_eq!(home.catalog().undo_delete("b", Utc::now()).unwrap(), ids(&["just-now"]));
        assert_eq!(home.library(), ids(&["just-now"]));
    }

    #[test]
    fn the_outlook_says_how_many_clips_are_deleted_for_good_and_why() {
        const GB: u64 = 1 << 30;
        let going = ["a.mp4", "b.mp4", "c.mp4"].map(|file| (PathBuf::from(file), 3 * GB));
        let mut bin = |_: &Path| None;
        assert_eq!(deleted_for_good(&going, Some(50 * GB), &mut bin), (0, None));
        assert_eq!(deleted_for_good(&going, Some(50 * GB), &mut |_| Some(ForGood::NoBin)), (3, Some(ForGood::NoBin)));
        // Windows does not say what is free.
        assert_eq!(deleted_for_good(&going, None, &mut bin), (0, None));

        // A bin that has room for one of them.
        let small_bin = |asked: &mut u32| {
            *asked += 1;
            (*asked > 1).then_some(ForGood::BinTooSmall)
        };
        let mut asked = 0;
        let told = deleted_for_good(&going, Some(50 * GB), &mut |_| small_bin(&mut asked));
        assert_eq!(told, (2, Some(ForGood::BinTooSmall)));
        // On a drive that is nearly full two of them make enough room for the third to go to
        // the bin, and take none of its own.
        let mut asked = 0;
        let told = deleted_for_good(&going, Some(5 * GB), &mut |_| small_bin(&mut asked));
        assert_eq!((told, asked), ((2, Some(ForGood::NearlyFull)), 1));
    }

    #[test]
    fn the_storage_figures_are_about_the_drive_that_new_clips_go_to() {
        let home = Home::new();
        home.clip("here", "clips");
        let elsewhere = ClipRecord {
            id: "elsewhere".into(),
            file_path: r"\\no-such-server-lumaclip\share\clip.mp4".into(),
            file_size_bytes: 5000,
            created_at: Utc::now(),
            ..Default::default()
        };
        home.catalog().insert_clip(&elsewhere).unwrap();
        let begun = Instant::now();
        let figures = outlook(home.catalog().stored_clips().unwrap(), &home.0.data_dir.join("clips"), 1);
        assert_eq!((figures.used_bytes, figures.elsewhere), (1000, 1));
        assert!(begun.elapsed() < DRIVES_ANSWER_WITHIN, "and nobody asks for the others");
    }

    #[test]
    fn the_storage_figures_do_not_wait_for_a_drive_that_does_not_answer() {
        let home = Home::new();
        home.clip("here", "clips");
        home.clip("away", "folder that is away");
        let clips_dir = home.0.data_dir.join("not made yet");
        let figures = || outlook(home.catalog().stored_clips().unwrap(), &clips_dir, 1);

        let now = figures();
        assert_eq!((now.used_bytes, now.cap_bytes), (1000, 1 << 30));
        assert!(now.drive_free_bytes.is_some_and(|free| free > 0));
        assert!(clips_dir.starts_with(&now.drive) && !now.drive.is_empty(), "{}", now.drive);

        // A drive that sleeps: neither this question nor the next one waits for it, and what
        // is on it is not taken for gone.
        let (wake_up, sleeping) = std::sync::mpsc::channel::<()>();
        let begun = Instant::now();
        assert_eq!(ask_windows(Duration::from_millis(50), move || sleeping.recv().is_ok()), None);
        let asleep = figures();
        assert!(begun.elapsed() < DRIVES_ANSWER_WITHIN);
        assert_eq!((asleep.used_bytes, asleep.drive_free_bytes), (2000, None));

        wake_up.send(()).unwrap();
        while figures().drive_free_bytes.is_none() {
            assert!(begun.elapsed() < Duration::from_secs(10), "it is awake again");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(figures().used_bytes, 1000);
    }

    #[test]
    fn an_edit_is_kept_with_the_clip_unless_it_is_huge() {
        let edit = |cuts: u64| -> jobs::ClipEdit {
            let cuts: Vec<_> = (0..cuts).map(|n| serde_json::json!({"start_ms": n * 10, "end_ms": n * 10 + 5})).collect();
            serde_json::from_value(serde_json::json!({
                "start_ms": 0, "end_ms": 60_000, "options": {"cut_ranges": cuts}
            }))
            .unwrap()
        };
        let home = Home::new();
        home.clip("a", "clips");
        let json = edit_as_json(&edit(100)).unwrap();
        home.catalog().save_edit("a", Some(&json)).unwrap();
        assert_eq!(home.catalog().get_clip("a").unwrap().unwrap().edit, Some(json));
        assert!(edit_as_json(&edit(5000)).is_err());
    }
}
