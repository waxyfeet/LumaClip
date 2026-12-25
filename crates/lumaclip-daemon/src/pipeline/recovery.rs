//! Recordings that could not be saved at once: found again, tried again, or set aside.
//!
//! One that waits lies in the folder it was made in, which can be another one than the
//! settings name by now. One that LumaClip has given up on lies in `unsaved-recordings` in
//! that folder. So does a damaged one, as `manual_x.luma.damaged`, after everything that can
//! be read from it was saved. Neither is ever deleted by LumaClip.

use super::*;
use crossbeam_channel::RecvTimeoutError;
use windows::Win32::System::Threading::THREAD_MODE_BACKGROUND_END;

/// Folder (next to the recordings) for those that LumaClip has given up on.
pub(super) const UNSAVED_RECORDINGS_DIR: &str = "unsaved-recordings";

/// In the cache folder: the other folders that recordings were made in and still lie in.
pub(super) const RECORDING_FOLDERS_FILE: &str = "unsaved-recordings-folders.txt";

static FOLDERS_FILE_LOCK: Mutex<()> = Mutex::new(());

pub(super) fn same_folder(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

/// The folders of [`RECORDING_FOLDERS_FILE`].
pub(super) fn remembered_folders(cache_dir: &Path) -> Vec<PathBuf> {
    let text = std::fs::read_to_string(cache_dir.join(RECORDING_FOLDERS_FILE)).unwrap_or_default();
    let folder = |line: &str| {
        let folder = PathBuf::from(line);
        // Earlier versions noted the folder for the ones that were set aside.
        match folder.parent() {
            Some(parent) if folder.ends_with(UNSAVED_RECORDINGS_DIR) => parent.to_path_buf(),
            _ => folder,
        }
    };
    text.lines().map(str::trim).filter(|line| !line.is_empty()).map(folder).collect()
}

fn write_remembered_folders(cache_dir: &Path, folders: &[PathBuf]) {
    let text: String = folders.iter().map(|dir| format!("{}\r\n", dir.display())).collect();
    if let Err(e) = std::fs::write(cache_dir.join(RECORDING_FOLDERS_FILE), text) {
        tracing::warn!("Could not note the folders that recordings lie in: {e}");
    }
}

/// Notes that recordings are made in this folder, so that they are found there also after
/// another one was chosen in Settings.
pub(super) fn remember_folder(cache_dir: &Path, folder: &Path) {
    let _lock = FOLDERS_FILE_LOCK.lock();
    let mut folders = remembered_folders(cache_dir);
    if same_folder(folder, cache_dir) || folders.iter().any(|known| same_folder(known, folder)) {
        return;
    }
    folders.push(folder.to_path_buf());
    write_remembered_folders(cache_dir, &folders);
}

/// Drops the folders that hold no recording any more. One on a drive that is away stays.
pub(super) fn forget_empty_folders(cache_dir: &Path) {
    let _lock = FOLDERS_FILE_LOCK.lock();
    let mut folders = remembered_folders(cache_dir);
    let before = folders.len();
    folders.retain(|dir| {
        let aside = dir.join(UNSAVED_RECORDINGS_DIR);
        ClipCatalog::offline_drive(dir).is_some()
            || !recordings_in(dir).is_empty()
            || !recordings_in(&aside).is_empty()
    });
    if folders.len() != before {
        write_remembered_folders(cache_dir, &folders);
    }
}

/// Everywhere that recordings may lie: LumaClip's own folder, the one in the settings, and
/// those that were in the settings before.
fn recording_folders(cfg: &AppConfig, paths: &LumaClipPaths) -> Vec<PathBuf> {
    let mut folders = vec![paths.cache_dir.clone()];
    let others = cfg.buffer.ring_dir.iter().cloned().chain(remembered_folders(&paths.cache_dir));
    for folder in others {
        if !folders.iter().any(|known| same_folder(known, &folder)) {
            folders.push(folder);
        }
    }
    folders
}

/// The files of recordings in one folder; none when it cannot be looked into.
pub(super) fn recordings_in(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.starts_with("manual_")
                && name.ends_with(".luma")
                && e.metadata().is_ok_and(|m| m.is_file())
        })
        .map(|e| e.path())
        .collect();
    found.sort();
    found
}

/// The recordings that are neither being made nor being saved, and that LumaClip has not
/// given up on: the PC or LumaClip went down, or something was in the way of the save.
pub(super) fn waiting_recordings(cfg: &AppConfig, paths: &LumaClipPaths) -> Vec<PathBuf> {
    let folders = recording_folders(cfg, paths).into_iter();
    folders.flat_map(|dir| recordings_in(&dir)).filter(|spill| is_left_over(spill)).collect()
}

fn set_aside_recordings(cfg: &AppConfig, paths: &LumaClipPaths) -> Vec<PathBuf> {
    let folders = recording_folders(cfg, paths).into_iter();
    folders.flat_map(|dir| recordings_in(&dir.join(UNSAVED_RECORDINGS_DIR))).collect()
}

/// Recordings that are not in the library: the ones that wait to be saved and the ones that
/// LumaClip has given up on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnsavedRecordings {
    pub count: usize,
    pub total_bytes: u64,
    /// The folders that hold at least one of them.
    pub folders: Vec<PathBuf>,
}

/// Counts the recordings that wait and the ones that were set aside, wherever they lie.
pub fn list_unsaved_recordings(cfg: &AppConfig, paths: &LumaClipPaths) -> UnsavedRecordings {
    let mut found = UnsavedRecordings::default();
    for spill in waiting_recordings(cfg, paths).into_iter().chain(set_aside_recordings(cfg, paths)) {
        found.count += 1;
        found.total_bytes += spill_size(&spill);
        let folder = spill.parent().unwrap_or(&spill).to_path_buf();
        if !found.folders.contains(&folder) {
            found.folders.push(folder);
        }
    }
    found
}

/// Called when a manual recording begins. Notes beside it which game it is of and when it
/// was, for the case that it cannot be saved at once, and that it lies in this folder. On a
/// thread of its own: whoever records must not wait for a drive.
pub(super) fn note_new_recording(spill_path: &Path, game_name: &str, game_exe: &str, paths: &LumaClipPaths) {
    let about = AboutFootage::now(game_name, game_exe);
    let (spill_path, cache_dir) = (spill_path.to_path_buf(), paths.cache_dir.clone());
    let started = thread::Builder::new().name("lumaclip-recording-note".into()).spawn(move || {
        if let Some(folder) = spill_path.parent() {
            remember_folder(&cache_dir, folder);
        }
        about.write_beside(&spill_path);
    });
    if let Err(e) = started {
        tracing::warn!("Could not note the game of a recording: {e}");
    }
}

/// What became of one left-over recording.
#[derive(Debug)]
pub(super) enum SpillRecovery {
    /// Everything in it that can be read is in the library.
    Saved,
    /// Nothing in it was left to save.
    Discarded,
    /// LumaClip closes. The next start goes on with it.
    Stopped,
    /// Saving it failed. `crashed`: the code saving it panicked, rather than returning an
    /// error.
    Failed { error: anyhow::Error, crashed: bool },
}

impl SpillRecovery {
    fn failed(error: anyhow::Error) -> Self {
        if error.is::<LumaClipCloses>() {
            return Self::Stopped;
        }
        Self::Failed { crashed: error.is::<ClipSaveCrashed>(), error }
    }
}

/// Saves what is not saved yet of a left-over recording. The caller holds the
/// [`SpillSaveClaim`] for it. `was_set_aside`: it held footage when it was put there, and the
/// user was told that it is kept. So it stays when nothing can be read from it; one that
/// never held more is removed then.
pub(super) fn recover_one_spill(
    spill_path: &Path,
    cfg: &AppConfig,
    paths: &LumaClipPaths,
    ui: &UiNotifier,
    was_set_aside: bool,
) -> SpillRecovery {
    // Known before gigabytes are read.
    if let Err(e) = clips_can_take(spill_path, cfg) {
        return SpillRecovery::failed(e);
    }
    let is_over = || ui.closing.has_begun();
    match look_into_spill(spill_path, &is_over) {
        // Not all of it was looked at.
        Ok(_) if is_over() => SpillRecovery::Stopped,
        Ok(found) => recover_contents(spill_path, found, ui, was_set_aside, |pieces, about| {
            let ended_at = about.time_of(pieces.end_us);
            save_recording(spill_path, &pieces.pieces, about, ended_at, cfg, paths, ui, &is_over)
        }),
        // Locked, or trouble with the drive. That says nothing about what is in it.
        Err(e) => SpillRecovery::failed(e.context(SpillReadFailure).context(SpillSaveStage::Read)),
    }
}

/// `save`: saves what is not saved yet of the pieces found ([`save_recording`] outside tests).
pub(super) fn recover_contents(
    spill_path: &Path,
    found: SpillContents,
    ui: &UiNotifier,
    was_set_aside: bool,
    save: impl FnOnce(&SpillContents, &AboutFootage) -> RecordingSave,
) -> SpillRecovery {
    let readable = found.pieces.len();
    let progress = SpillProgress::read_beside(spill_path);
    let unreadable = found.read_failure.is_some();
    if was_set_aside && !unreadable && (readable == 0 || readable < progress.pieces) {
        // Something has happened to the file, or to how it is read.
        let why = if readable == 0 {
            "no readable footage was found in it"
        } else {
            "fewer parts of it can be read now than were saved before"
        };
        return SpillRecovery::failed(anyhow!(why).context(SpillSaveStage::Read));
    }

    let mut clips = Vec::new();
    let mut game_name = String::new();
    if readable > progress.among(&found.pieces) {
        let about = AboutFootage::read_beside(spill_path)
            .unwrap_or_else(|| AboutFootage::guess(spill_path, found.end_us));
        let ticket = ui.begin_save(SaveKind::Recording, &about.game_name);
        let saved = save(&found, &about);
        if let Some(first) = saved.clips.first() {
            tracing::info!("Recovered a recording: {} -> {}", first.id, first.path.display());
            ticket.saved(&first.id);
        } else {
            drop(ticket);
        }
        (clips, game_name) = (saved.clips, about.game_name);
        if let Some(e) = saved.error {
            // The clips that were made stay in the library, and the next try goes on after them.
            announce(ui, &clips, &game_name, 0, None);
            return SpillRecovery::failed(e);
        }
    }

    if let Some(e) = found.read_failure {
        // Footage may follow what the drive cannot read, so the file is kept. What comes
        // before it is saved now rather than never.
        let mut e = e.context(SpillSaveStage::Read);
        if !clips.is_empty() {
            announce(ui, &clips, &game_name, found.lost_ms, None);
            e = e.context("the part before the unreadable stretch was saved as a clip");
        }
        return SpillRecovery::failed(e);
    }
    let mut kept_in = None;
    if found.damaged {
        let recording = which_recording(spill_path);
        match keep_damaged(spill_path) {
            Ok(kept) => {
                if clips.is_empty() {
                    ui.notify(DaemonUiEvent::PipelineError {
                        message: format!(
                            "{recording} is damaged. Everything that could be read from it is in your clips, and the recording itself is kept, not deleted: {}",
                            kept.display()
                        ),
                    });
                }
                kept_in = kept.parent().map(Path::to_path_buf);
            }
            // It stays where it is until a later look; its note says that it is saved.
            Err(e) => {
                tracing::warn!("Could not set {} aside: {e:#}", spill_path.display());
                kept_in = spill_path.parent().map(Path::to_path_buf);
            }
        }
    } else {
        if readable == 0 {
            tracing::warn!("There is no intact footage in {}: removed", spill_path.display());
        }
        remove_spill_and_notes(spill_path);
    }
    if clips.is_empty() {
        return SpillRecovery::Discarded;
    }
    announce(ui, &clips, &game_name, found.lost_ms, kept_in.as_deref());
    SpillRecovery::Saved
}

fn announce(ui: &UiNotifier, clips: &[SavedClip], game_name: &str, lost_ms: u64, kept_in: Option<&Path>) {
    if let Some(first) = clips.first() {
        let notes = notes::on_a_found_recording(clips, lost_ms, kept_in);
        ui.notify(first.announcement(game_name, notes, false));
    }
}

/// Whether the clips drive is there and has room for what is left to save of a recording (a
/// clip is about as large as the recording it is made from). The error is for the user.
fn clips_can_take(spill_path: &Path, cfg: &AppConfig) -> Result<()> {
    let clips_dir = lumaclip_core::resolve_storage_layout(&cfg.buffer.clips_dir).clips_dir;
    ensure_output_folder(&clips_dir, "clips")?;
    check_room(bytes_to_save(spill_path), cfg)
}

/// Runs the recovery of one recording so that a panic in it (the muxer on damaged data,
/// say) comes back as a failure of that recording. Unguarded, it ended the thread: the
/// recordings after it were never looked at, on this start or any later one, because the
/// same file crashed it again each time.
pub(super) fn contain_recovery_panic(recover: impl FnOnce() -> SpillRecovery) -> SpillRecovery {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(recover))
        .unwrap_or_else(|payload| SpillRecovery::failed(crashed(payload)))
}

/// What is remembered of a recording that LumaClip has tried to save since it was started.
pub(super) struct LastTry {
    pub(super) spill: PathBuf,
    pub(super) at: Instant,
    /// Whether the clips drive was there and had room for it.
    pub(super) had_room: bool,
    /// The recording itself was at fault: it would only fail again.
    pub(super) in_vain: bool,
}

static LAST_TRIES: Mutex<Vec<LastTry>> = Mutex::new(Vec::new());

/// Notes that saving this recording has just failed.
pub(super) fn note_failed_try(spill_path: &Path, error: &anyhow::Error, cfg: &AppConfig) {
    let last = LastTry {
        spill: spill_path.to_path_buf(),
        at: Instant::now(),
        had_room: clips_drive_has_room_for(spill_path, cfg),
        in_vain: error.is::<ClipSaveCrashed>()
            || error.is::<SpillReadFailure>()
            || !save_failure_is_environmental(error, spill_path, cfg),
    };
    let mut tries = LAST_TRIES.lock();
    tries.retain(|t| t.spill != spill_path);
    tries.push(last);
}

impl LastTry {
    /// Whether to try again without being asked to: what was in the way is gone, or it may
    /// have gone by now.
    pub(super) fn was_long_ago(&self, has_room: bool, now: Instant) -> bool {
        let waited = now.duration_since(self.at) >= SPILL_FAILURE_SPACING;
        !self.in_vain && has_room && (waited || !self.had_room)
    }
}

fn is_worth_a_try(spill_path: &Path, cfg: &AppConfig) -> bool {
    let has_room = clips_drive_has_room_for(spill_path, cfg);
    let tries = LAST_TRIES.lock();
    let last = tries.iter().find(|t| t.spill == spill_path);
    last.is_none_or(|last| last.was_long_ago(has_room, Instant::now()))
}

/// Gives every recording its turn. One that fails is counted towards being set aside.
/// `recover` is [`recover_one_spill`] outside tests.
pub(super) fn recover_spills(
    spills: &[PathBuf],
    cfg: &AppConfig,
    paths: &LumaClipPaths,
    ui: &UiNotifier,
    mut recover: impl FnMut(&Path) -> SpillRecovery,
) {
    for spill_path in spills {
        // Held until the failure is counted and the file possibly moved away.
        let Some(_claim) = SpillSaveClaim::try_claim(spill_path) else {
            continue; // somebody is at it
        };
        let (e, crashed) = match contain_recovery_panic(|| recover(spill_path)) {
            SpillRecovery::Failed { error, crashed } => (error, crashed),
            SpillRecovery::Stopped => return,
            SpillRecovery::Saved | SpillRecovery::Discarded => {
                if spill_path.exists() {
                    // Another program holds it. It goes at a later look, and not every minute.
                    note_failed_try(spill_path, &anyhow!("still open somewhere else"), cfg);
                }
                continue;
            }
        };
        // Said once for as long as LumaClip runs, however often it tries.
        let is_news = !LAST_TRIES.lock().iter().any(|t| &t.spill == spill_path);
        note_failed_try(spill_path, &e, cfg);
        // A crash is never the disk's doing: it counts against the recording, so a file
        // that crashes the saver each time is set aside instead of retried for ever.
        // Nor is a file that cannot be read left to be reported at every start for ever:
        // after as many occasions it is set aside (kept, with Try Again) like the others.
        let unreadable = e.is::<SpillReadFailure>();
        let environmental =
            !crashed && !unreadable && save_failure_is_environmental(&e, spill_path, cfg);
        let recording = which_recording(spill_path);
        let part_is_saved = SpillProgress::read_beside(spill_path).pieces > 0;
        let why = why_not_saved(&e, cfg);
        match note_failed_recovery(spill_path, environmental) {
            FailedRecovery::WillRetry => {
                tracing::warn!("Could not save the recording {} yet: {e:#}", spill_path.display());
                if is_news {
                    let what = if part_is_saved { "Only part of it is saved" } else { "It is kept" };
                    ui.notify(DaemonUiEvent::PipelineError {
                        message: format!(
                            "{recording} is still waiting to be saved: {why}. {what}, and LumaClip tries again by itself."
                        ),
                    });
                }
            }
            FailedRecovery::SetAside(kept) => {
                if let Some(folder) = spill_path.parent() {
                    remember_folder(&paths.cache_dir, folder);
                }
                if unreadable {
                    // Nothing is wrong with the recording as far as anyone knows. Forget
                    // that this version is done with the set-aside recordings, so the
                    // next starts try it again by themselves (a few times at most).
                    let _ = std::fs::remove_file(paths.cache_dir.join(UNSAVED_TRIED_BY_FILE));
                }
                tracing::error!(
                    "Giving up on the recording {} after {MAX_SPILL_RECOVERY_ATTEMPTS} failed tries; kept at {}: {e:#}",
                    spill_path.display(),
                    kept.display()
                );
                let what = if part_is_saved {
                    "could be saved only in part, and LumaClip has stopped trying. The part is in your clips; the recording itself is kept, not deleted"
                } else {
                    "could not be saved, and LumaClip has stopped trying. It is kept, not deleted"
                };
                // The path comes before the reason: the tray balloon cuts long messages.
                ui.notify(DaemonUiEvent::PipelineError {
                    message: format!("{recording} {what}: {}. The reason: {why}", kept.display()),
                });
            }
        }
    }
}

/// "The recording of Hades II from Dec 24, 21:14", as far as that is known.
fn which_recording(spill_path: &Path) -> String {
    let Some(about) = AboutFootage::read_beside(spill_path) else {
        return "An earlier recording".into();
    };
    let at = about.wall.with_timezone(&chrono::Local).format("%b %d, %H:%M");
    format!("The recording of {} from {at}", about.game_name)
}

/// Result of [`retry_unsaved_recordings`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnsavedRetryOutcome {
    /// Recordings that are clips in the library now.
    pub saved: usize,
    /// Recordings that still could not be saved; they stay where they were.
    pub failed: usize,
    /// Files whose every part had been saved before; only the left-over file was removed.
    pub discarded: usize,
    /// Why the last failed one failed.
    pub last_error: Option<String>,
    /// How many of `failed` say nothing about the recording: it was busy, could not be
    /// read, or the clips drive was missing or too full. Another attempt may go differently.
    pub postponed: usize,
}

/// One more try at every recording that waits or was set aside, because the user says so.
/// Each is saved from where it lies: one that fails again simply stays there, uncounted.
/// Blocks until all are done, which can take minutes for long recordings.
pub(super) fn retry_unsaved_recordings(
    cfg: &AppConfig,
    paths: &LumaClipPaths,
    ui: &UiNotifier,
) -> UnsavedRetryOutcome {
    let waiting = waiting_recordings(cfg, paths);
    let mut outcome = UnsavedRetryOutcome::default();
    retry_each(&waiting, cfg, &mut outcome, |spill| recover_one_spill(spill, cfg, paths, ui, false));
    let set_aside = set_aside_recordings(cfg, paths);
    retry_each(&set_aside, cfg, &mut outcome, |spill| recover_one_spill(spill, cfg, paths, ui, true));
    forget_empty_folders(&paths.cache_dir);
    outcome
}

/// `recover` is [`recover_one_spill`] outside tests.
pub(super) fn retry_each(
    spills: &[PathBuf],
    cfg: &AppConfig,
    outcome: &mut UnsavedRetryOutcome,
    mut recover: impl FnMut(&Path) -> SpillRecovery,
) {
    for spill_path in spills {
        let Some(_claim) = SpillSaveClaim::try_claim(spill_path) else {
            outcome.failed += 1;
            outcome.postponed += 1;
            outcome.last_error = Some("it is in use right now".into());
            continue;
        };
        match contain_recovery_panic(|| recover(spill_path)) {
            SpillRecovery::Saved => outcome.saved += 1,
            SpillRecovery::Discarded => outcome.discarded += 1,
            SpillRecovery::Stopped => return,
            SpillRecovery::Failed { error, crashed } => {
                tracing::warn!(
                    "The recording {} still cannot be saved: {error:#}",
                    spill_path.display()
                );
                note_failed_try(spill_path, &error, cfg);
                outcome.failed += 1;
                if !crashed && save_failure_is_environmental(&error, spill_path, cfg) {
                    outcome.postponed += 1;
                }
                outcome.last_error = Some(why_not_saved(&error, cfg));
            }
        }
        // Nothing left in the folder for the ones that were set aside: take the note and
        // the folder away again.
        if let Some(folder) = spill_path.parent().filter(|dir| dir.ends_with(UNSAVED_RECORDINGS_DIR)) {
            if !holds_recordings(folder) {
                let _ = std::fs::remove_file(folder.join("README.txt"));
                let _ = std::fs::remove_dir(folder); // only succeeds when it is empty
            }
        }
    }
}

/// Whether there is any recording in `folder`, also a damaged one.
fn holds_recordings(folder: &Path) -> bool {
    let names = std::fs::read_dir(folder).into_iter().flatten().flatten();
    names.into_iter().any(|e| e.file_name().to_string_lossy().starts_with("manual_"))
}

pub(super) const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// In the cache folder: the LumaClip version that last gave the set-aside recordings a
/// fair try of its own.
pub(super) const UNSAVED_TRIED_BY_FILE: &str = "unsaved-recordings-tried-by.txt";

/// A version whose tries keep failing for reasons outside the recordings stops after this
/// many (a stretch that never becomes readable would otherwise be read again at every start).
pub(super) const MAX_POSTPONED_UNSAVED_RETRIES: u32 = 3;

pub(super) fn write_unsaved_retry_note(cache_dir: &Path, text: &str) {
    if let Err(e) = std::fs::write(cache_dir.join(UNSAVED_TRIED_BY_FILE), text) {
        tracing::warn!("Could not note which version tried the set-aside recordings: {e}");
    }
}

/// `version` is done with the set-aside recordings.
pub(super) fn note_unsaved_tried_by(cache_dir: &Path, version: &str) {
    write_unsaved_retry_note(cache_dir, version);
}

/// `version` has tried `tries` times and something outside the recordings was in the way.
pub(super) fn note_unsaved_postponed(cache_dir: &Path, version: &str, tries: u32) {
    write_unsaved_retry_note(cache_dir, &format!("{version} postponed {tries}"));
}

pub(super) fn read_unsaved_retry_note(cache_dir: &Path) -> Vec<String> {
    std::fs::read_to_string(cache_dir.join(UNSAVED_TRIED_BY_FILE))
        .map(|text| text.split_whitespace().map(str::to_string).collect())
        .unwrap_or_default()
}

/// The version that is done with the set-aside recordings, if the note names one.
pub(super) fn unsaved_tried_by(cache_dir: &Path) -> Option<String> {
    match read_unsaved_retry_note(cache_dir).as_slice() {
        [version] => Some(version.clone()),
        _ => None,
    }
}

/// How often `version` has tried without a fair result, and how long ago the last time
/// was (`None`: unknown, the clock was set back since).
pub(super) fn unsaved_postponed_tries(cache_dir: &Path, version: &str) -> Option<(u32, Option<Duration>)> {
    let note = read_unsaved_retry_note(cache_dir);
    let [noted, word, tries] = note.as_slice() else {
        return None;
    };
    if noted != version || word != "postponed" {
        return None;
    }
    let age = std::fs::metadata(cache_dir.join(UNSAVED_TRIED_BY_FILE))
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.elapsed().ok());
    Some((tries.parse().ok()?, age))
}

/// A newer LumaClip may be able to save what an older one could not (a fixed muxer, say).
/// So at the start, when there are set-aside recordings that this version has not tried yet,
/// it tries them once. What still fails stays set aside and is left alone until the next
/// version or until the user says so.
///
/// "Tried" means a fair try: while any of them fails for a reason outside the recording
/// (clips drive not there yet or full, file busy or unreadable) the version is not done
/// and a later start tries again: at most [`MAX_POSTPONED_UNSAVED_RETRIES`] times, and not
/// within [`SPILL_FAILURE_SPACING`] of the last one. A recording this version set aside
/// itself gets one such extra try as well; that costs one attempt and keeps the note to a
/// single writer.
///
/// Says whether it has tried.
pub(super) fn retry_unsaved_after_update(
    cfg: &AppConfig,
    paths: &LumaClipPaths,
    ui: &UiNotifier,
    version: &str,
) -> bool {
    if unsaved_tried_by(&paths.cache_dir).as_deref() == Some(version) {
        return false;
    }
    let postponed = unsaved_postponed_tries(&paths.cache_dir, version);
    match postponed {
        // Tried a moment ago; whatever was in the way most likely still is.
        Some((_, Some(age))) if age < SPILL_FAILURE_SPACING => return false,
        // The note is dated in the future (the clock was set back since), so it cannot
        // say how long ago that was. Date it again and wait from now.
        Some((tries, None)) => {
            note_unsaved_postponed(&paths.cache_dir, version, tries);
            return false;
        }
        _ => {}
    }
    let set_aside = set_aside_recordings(cfg, paths);
    if set_aside.is_empty() {
        return false; // nothing to try; the note is written when something is set aside
    }
    let mut outcome = UnsavedRetryOutcome::default();
    retry_each(&set_aside, cfg, &mut outcome, |spill| recover_one_spill(spill, cfg, paths, ui, true));
    if ui.closing.has_begun() {
        // Not all of them had their turn.
        return true;
    }
    tracing::info!(
        "LumaClip {version} tried the set-aside recordings: {} saved, {} still cannot be saved, {} of those for a reason outside the recording{}",
        outcome.saved,
        outcome.failed,
        outcome.postponed,
        outcome
            .last_error
            .as_deref()
            .map(|e| format!(" ({e})"))
            .unwrap_or_default()
    );
    let tries = postponed.map_or(0, |(tries, _)| tries) + 1;
    if outcome.postponed == 0 || tries >= MAX_POSTPONED_UNSAVED_RETRIES {
        note_unsaved_tried_by(&paths.cache_dir, version);
    } else {
        note_unsaved_postponed(&paths.cache_dir, version, tries);
    }
    true
}

/// Looks after the recordings that wait: a thread that sleeps while there are none.
/// Without one (in tests) nobody does.
#[derive(Clone, Default)]
pub(super) struct WaitingRecordings(Option<Arc<Lookout>>);

struct Lookout {
    /// Every message means "look again".
    orders: Sender<()>,
    closing: Closing,
    thread: Mutex<Option<JoinHandle<()>>>,
}

/// How often it is checked whether a drive is back or has room again while something waits.
const LOOK_AGAIN_AFTER: Duration = Duration::from_secs(60);

impl WaitingRecordings {
    /// `playing`: whether a game is on. Its drives are left to it then, and what waits goes
    /// on waiting; only when LumaClip has just been started it does not.
    pub(super) fn start(
        cfg: Arc<RwLock<AppConfig>>,
        paths: LumaClipPaths,
        ui: UiNotifier,
        playing: impl Fn() -> bool + Send + 'static,
    ) -> Self {
        let (orders, heard) = crossbeam_channel::unbounded();
        let closing = ui.closing.clone();
        let thread = thread::Builder::new()
            .name("lumaclip-recovery".into())
            .spawn(move || look_after_waiting(&cfg, &paths, &ui, playing, &heard));
        match thread {
            Ok(thread) => Self(Some(Arc::new(Lookout {
                orders,
                closing,
                thread: Mutex::new(Some(thread)),
            }))),
            Err(e) => {
                tracing::error!("Nobody looks after recordings that wait to be saved: {e}");
                Self(None)
            }
        }
    }

    /// Something has changed: a recording could not be saved, or another save has worked.
    pub(super) fn look(&self) {
        if let Some(lookout) = &self.0 {
            let _ = lookout.orders.send(());
        }
    }

    /// Ends the thread, between two pieces of the recording that is being saved.
    pub(super) fn finish(&self) {
        let Some(lookout) = &self.0 else { return };
        lookout.closing.begin();
        self.look();
        let thread = lookout.thread.lock().take();
        if let Some(thread) = thread {
            let _ = thread.join();
        }
    }
}

fn look_after_waiting(
    cfg: &RwLock<AppConfig>,
    paths: &LumaClipPaths,
    ui: &UiNotifier,
    playing: impl Fn() -> bool,
    heard: &Receiver<()>,
) {
    behind_everything_else(true);
    let first = cfg.read().clone();
    remove_unfinished_clips(&first);
    save_waiting(&first, paths, ui);
    if !ui.closing.has_begun() {
        retry_unsaved_after_update(&first, paths, ui, APP_VERSION);
    }
    while !ui.closing.has_begun() {
        let now = cfg.read().clone();
        let next = if something_waits(&now, paths) {
            heard.recv_timeout(LOOK_AGAIN_AFTER)
        } else {
            heard.recv().map_err(|_| RecvTimeoutError::Disconnected)
        };
        if next == Err(RecvTimeoutError::Disconnected) {
            return;
        }
        // Several saves may have ended at once.
        heard.try_iter().for_each(drop);
        if !playing() {
            save_waiting(&cfg.read().clone(), paths, ui);
        }
    }
}

/// Also when it cannot be saved right now because its drive is away, or because another
/// program has it open.
fn something_waits(cfg: &AppConfig, paths: &LumaClipPaths) -> bool {
    let folders = recording_folders(cfg, paths);
    let is_away = |dir: &PathBuf| ClipCatalog::offline_drive(dir).is_some();
    let in_vain = |spill: &Path| LAST_TRIES.lock().iter().any(|t| t.in_vain && t.spill == spill);
    folders.iter().any(is_away)
        || folders.iter().flat_map(|dir| recordings_in(dir)).any(|spill| !in_vain(&spill))
}

/// Saves the recordings that wait and that are worth a try now, one after the other.
pub(super) fn save_waiting(cfg: &AppConfig, paths: &LumaClipPaths, ui: &UiNotifier) {
    // One that was away with its drive gets a new try.
    LAST_TRIES.lock().retain(|t| t.spill.exists());
    for spill in waiting_recordings(cfg, paths) {
        if ui.closing.has_begun() {
            return;
        }
        if is_worth_a_try(&spill, cfg) {
            recover_spills(&[spill], cfg, paths, ui, |spill| {
                recover_one_spill(spill, cfg, paths, ui, false)
            });
        }
    }
    forget_empty_folders(&paths.cache_dir);
}

/// Puts this thread behind everything else on the computer, on the drives too. Reading and
/// writing a long recording must not be felt in a game.
fn behind_everything_else(on: bool) -> bool {
    let mode = if on { THREAD_MODE_BACKGROUND_BEGIN } else { THREAD_MODE_BACKGROUND_END };
    // SAFETY: changes nothing but the calling thread, through its own pseudo handle.
    unsafe { SetThreadPriority(GetCurrentThread(), mode) }.is_ok()
}

/// Runs `work` like any other thread would, also on one that is [`behind_everything_else`]:
/// for what others have to wait for.
pub(super) fn without_delay<T>(work: impl FnOnce() -> T) -> T {
    let was_behind = behind_everything_else(false);
    let result = work();
    if was_behind {
        behind_everything_else(true);
    }
    result
}

/// Removes what is left of clips that were being written when LumaClip or the PC went down.
/// The recording that such a clip was made from is still there, and needs the room. Windows
/// does not let go of a file that is being written now.
pub(super) fn remove_unfinished_clips(cfg: &AppConfig) {
    let clips_dir = lumaclip_core::resolve_storage_layout(&cfg.buffer.clips_dir).clips_dir;
    for entry in std::fs::read_dir(&clips_dir).into_iter().flatten().flatten() {
        let is_one = lumaclip_buffer::is_unfinished_output(&entry.file_name().to_string_lossy());
        if !is_one || !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        match std::fs::remove_file(entry.path()) {
            Ok(()) => tracing::info!("Removed an unfinished clip: {}", entry.path().display()),
            Err(e) => tracing::info!("Kept the unfinished clip {}: {e}", entry.path().display()),
        }
    }
}

/// A recording whose recovery failed on this many separate occasions is set aside.
pub(super) const MAX_SPILL_RECOVERY_ATTEMPTS: u32 = 3;
/// Failures closer together than this are one occasion: LumaClip can be started several
/// times a minute while the same problem lasts.
pub(super) const SPILL_FAILURE_SPACING: Duration = Duration::from_secs(10 * 60);

pub(super) fn next_failure_count(previous: u32, since_last: Option<Duration>) -> u32 {
    match since_last {
        Some(age) if previous > 0 && age < SPILL_FAILURE_SPACING => previous,
        _ => previous.saturating_add(1),
    }
}

/// Counts one more failed recovery of this spill and returns the total.
pub(super) fn record_spill_failure(spill_path: &Path) -> u32 {
    let note = spill_failures_path(spill_path);
    let previous = std::fs::read_to_string(&note)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
    let since_last = std::fs::metadata(&note)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.elapsed().ok());
    // A note dated in the future (the clock was set back since) cannot say how long ago
    // the last failure was. Count this one as the same occasion and date the note again,
    // instead of letting every quick restart count.
    let clock_went_back = previous > 0 && since_last.is_none();
    let count = if clock_went_back {
        previous
    } else {
        next_failure_count(previous, since_last)
    };
    if count != previous || clock_went_back {
        if let Err(e) = std::fs::write(&note, count.to_string()) {
            tracing::warn!("Could not note a failed recovery of {}: {e}", spill_path.display());
        }
    }
    count
}

/// Whether a failed save says something about the recording itself. Only then is it held
/// against the recording; everything else is the PC's state at that moment and may well
/// work next time.
///
/// The recording is at fault only when the muxer rejected its data: the failure happened
/// while writing the MP4 and no file operation failed (a full disk, a missing drive, a file
/// held by a scanner all surface as I/O errors). An I/O error about the content of the
/// spill (`InvalidData`, `UnexpectedEof`) is the recording's fault too. A failure after the
/// MP4 was written (catalogue locked or on a full drive, thumbnail) never is.
pub(super) fn failure_is_the_recordings_fault(err: &anyhow::Error) -> bool {
    if !matches!(
        err.downcast_ref::<SpillSaveStage>(),
        Some(SpillSaveStage::Read | SpillSaveStage::Mux)
    ) {
        return false;
    }
    err.chain()
        .filter_map(|cause| cause.downcast_ref::<std::io::Error>())
        .all(|io| {
            matches!(
                io.kind(),
                std::io::ErrorKind::InvalidData | std::io::ErrorKind::UnexpectedEof
            )
        })
}

/// The opposite of [`failure_is_the_recordings_fault`], plus the case that does not always
/// surface as an I/O error: the clips drive is missing or has less room than the recording.
pub(super) fn save_failure_is_environmental(err: &anyhow::Error, spill_path: &Path, cfg: &AppConfig) -> bool {
    !failure_is_the_recordings_fault(err) || !clips_drive_has_room_for(spill_path, cfg)
}

/// Whether the clips drive is there and has room for what is left to save of a recording.
pub(super) fn clips_drive_has_room_for(spill_path: &Path, cfg: &AppConfig) -> bool {
    clips_drive(cfg).1.is_some_and(|free| free >= bytes_to_save(spill_path))
}

/// Left in the folder for set-aside recordings, so whoever finds multi-gigabyte files
/// there knows what they are.
pub(super) const UNSAVED_RECORDINGS_README: &str = "These are recordings that LumaClip could not turn into clips, or not all of them.\r\n\r\nmanual_....luma: LumaClip has stopped trying to save it. It tries once more by itself after an update. To have it try at any other time, open LumaClip's Library and click \"Try again\" in the line about recordings that wait to be saved.\r\n\r\nmanual_....luma.damaged: LumaClip has saved everything that it could read from it, and does not touch it again.\r\n\r\nTo free the disk space, delete the files.\r\n";

/// Moves a recording into the folder for the ones that are no longer tried. Nothing is
/// deleted: the footage stays on disk for the user to deal with.
pub(super) fn set_spill_aside(spill_path: &Path) -> Result<PathBuf> {
    let name = spill_path.file_name().context("the recording's file has no name")?;
    let progress = SpillProgress::read_beside(spill_path);
    let about = AboutFootage::read_beside(spill_path);
    let kept = move_aside(spill_path, Path::new(name))?;
    // The notes are written afresh next to the moved file rather than moved: a failed second
    // rename would leave the recording without them and stray notes behind.
    progress.write_beside(&kept);
    if let Some(about) = about {
        about.write_beside(&kept);
    }
    Ok(kept)
}

/// Keeps a damaged recording, from which everything readable is saved, under a name that
/// nobody tries again. Says where it is now.
fn keep_damaged(spill_path: &Path) -> Result<PathBuf> {
    let mut name = spill_path.file_name().unwrap_or_default().to_os_string();
    name.push(".damaged");
    move_aside(spill_path, Path::new(&name))
}

fn move_aside(spill_path: &Path, name: &Path) -> Result<PathBuf> {
    let folder = spill_path.parent().context("the recording's file has no folder")?;
    let dir = if folder.ends_with(UNSAVED_RECORDINGS_DIR) {
        folder.to_path_buf()
    } else {
        folder.join(UNSAVED_RECORDINGS_DIR)
    };
    std::fs::create_dir_all(&dir)?;
    let kept = dir.join(name);
    std::fs::rename(spill_path, &kept)?;
    remove_notes(spill_path);
    let readme = dir.join("README.txt");
    if std::fs::read(&readme).ok().as_deref() != Some(UNSAVED_RECORDINGS_README.as_bytes()) {
        let _ = std::fs::write(&readme, UNSAVED_RECORDINGS_README);
    }
    Ok(kept)
}

/// What became of a recording whose recovery just failed.
#[derive(Debug, PartialEq)]
pub(super) enum FailedRecovery {
    /// Left in place; tried again later.
    WillRetry,
    /// Moved to [`UNSAVED_RECORDINGS_DIR`] after too many failures; not tried again.
    SetAside(PathBuf),
}

/// Decides whether a recording that failed to save is worth another try. Without a limit a
/// recording with damaged data was muxed again (and reported as an error) on every start,
/// for ever.
pub(super) fn note_failed_recovery(spill_path: &Path, environmental: bool) -> FailedRecovery {
    if environmental {
        return FailedRecovery::WillRetry;
    }
    if record_spill_failure(spill_path) < MAX_SPILL_RECOVERY_ATTEMPTS {
        return FailedRecovery::WillRetry;
    }
    match set_spill_aside(spill_path) {
        Ok(kept) => FailedRecovery::SetAside(kept),
        Err(e) => {
            tracing::warn!(
                "Could not set aside unsaveable recording {}: {e:#}",
                spill_path.display()
            );
            FailedRecovery::WillRetry
        }
    }
}
