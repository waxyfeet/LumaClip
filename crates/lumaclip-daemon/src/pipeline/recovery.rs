//! Recordings that could not be saved at once: found again, tried again, or set aside.

use super::*;

/// Spill files a save worker in this process is muxing right now. A save worker can outlive
/// the pipeline thread that started it; without this, recovery on the next pipeline start
/// would mux the same spill a second time and produce a duplicate clip.
pub(super) static SPILLS_BEING_SAVED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

pub(super) struct SpillSaveClaim(PathBuf);

impl SpillSaveClaim {
    /// Returns `None` when another worker already owns this spill.
    pub(super) fn try_claim(path: &Path) -> Option<Self> {
        let mut claimed = SPILLS_BEING_SAVED.lock();
        if claimed.iter().any(|p| p == path) {
            return None;
        }
        claimed.push(path.to_path_buf());
        Some(Self(path.to_path_buf()))
    }
}

impl Drop for SpillSaveClaim {
    fn drop(&mut self) {
        SPILLS_BEING_SAVED.lock().retain(|p| p != &self.0);
    }
}

/// Spill files younger than this may still be written by a live recording and are left alone.
pub(super) const ORPHAN_SPILL_MIN_AGE: Duration = Duration::from_secs(30);

pub(super) fn find_orphaned_manual_spills(cache_dir: &Path, min_age: Duration) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(cache_dir) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.starts_with("manual_") && name.ends_with(".luma")
        })
        .filter(|e| {
            e.metadata()
                .ok()
                .filter(|m| m.is_file())
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age >= min_age)
        })
        .map(|e| e.path())
        .collect();
    found.sort();
    found
}

/// Saves manual recordings whose spill file was left behind by a crash, a power cut or a failed
/// save (for example the clips drive was full or unplugged). Runs on a background worker.
pub(super) fn recover_orphaned_manual_spills(
    cfg: AppConfig,
    paths: LumaClipPaths,
    ui_notifier: UiNotifier,
    min_age: Duration,
) -> Option<JoinHandle<()>> {
    let mut orphans = find_orphaned_manual_spills(&paths.cache_dir, min_age);
    if let Some(ring_dir) = cfg.buffer.ring_dir.as_ref().filter(|d| **d != paths.cache_dir) {
        orphans.extend(find_orphaned_manual_spills(ring_dir, min_age));
    }
    if orphans.is_empty() {
        return None;
    }
    spawn_spill_recovery(orphans, cfg, paths, ui_notifier)
}

pub(super) fn spawn_spill_recovery(
    spills: Vec<PathBuf>,
    cfg: AppConfig,
    paths: LumaClipPaths,
    ui_notifier: UiNotifier,
) -> Option<JoinHandle<()>> {
    thread::Builder::new()
        .name("lumaclip-spill-recovery".into())
        .spawn(move || {
            recover_spills_at_startup(&spills, &cfg, &paths, &ui_notifier, |spill| {
                recover_one_spill(spill, &cfg, &paths, &ui_notifier, true)
            });
        })
        .ok()
}

/// What became of one left-over recording.
#[derive(Debug)]
pub(super) enum SpillRecovery {
    /// It is a clip in the library now and the spill file is gone.
    Saved,
    /// Nothing in it was left to save; the file was removed.
    Discarded,
    /// Saving it failed. `crashed`: the code saving it panicked, rather than returning an
    /// error.
    Failed { error: anyhow::Error, crashed: bool },
}

/// The caller holds the [`SpillSaveClaim`] for `spill_path`. `discard_unreadable`: remove
/// a file with nothing (more) in it to save (right for a fresh left-over, which never held
/// more; wrong for a recording that was set aside, which did when it was put there).
/// A file that could not be read is never removed: that says nothing about what is in it.
pub(super) fn recover_one_spill(
    spill_path: &Path,
    cfg: &AppConfig,
    paths: &LumaClipPaths,
    ui_notifier: &UiNotifier,
    discard_unreadable: bool,
) -> SpillRecovery {
    recover_scanned_spill(
        spill_path,
        scan_spill_gops(spill_path),
        ui_notifier,
        discard_unreadable,
        |gop_count| {
            execute_spill_save_job(
                spill_path,
                gop_count,
                "Recovered Recording",
                "unknown.exe",
                cfg,
                paths,
                ui_notifier,
            )
        },
    )
}

/// `scan`: what [`scan_spill_gops`] found in the file. `save(n)`: saves what is not saved
/// yet of its first `n` records ([`execute_spill_save_job`] outside tests).
pub(super) fn recover_scanned_spill(
    spill_path: &Path,
    scan: Result<SpillScan>,
    ui_notifier: &UiNotifier,
    discard_unreadable: bool,
    mut save: impl FnMut(usize) -> Result<(String, PathBuf, u64)>,
) -> SpillRecovery {
    let saved_notice = |(id, path, dur_ms): (String, PathBuf, u64)| {
        ui_notifier.notify(DaemonUiEvent::ReplaySaved {
            clip_id: id,
            file_path: path.to_string_lossy().into_owned(),
            game_name: "Recovered Recording".into(),
            duration_ms: dur_ms,
            notes: Vec::new(),
        });
    };
    let scan = match scan {
        Ok(scan) => scan,
        Err(e) => {
            // Could not be opened (locked, drive trouble): kept, and reported, so a file
            // that stays unreadable does not sit there unnoticed for ever.
            return SpillRecovery::Failed {
                error: e.context(SpillReadFailure).context(SpillSaveStage::Read),
                crashed: false,
            };
        }
    };
    let readable = scan.readable;
    if let Some(read_error) = scan.read_failure {
        // A stretch of the file could not be read. Footage may follow it, so the file is
        // kept whatever else happens. What comes before it is saved now rather than
        // never: a stretch that stays unreadable (a failing disk) would otherwise hold
        // back the whole recording. The progress note makes a later attempt, should the
        // rest become readable, continue after this part instead of saving it twice.
        let mut error = read_error.context(SpillSaveStage::Read);
        if readable > read_spill_progress(spill_path) {
            match save(readable) {
                Ok(saved) => {
                    write_spill_progress(spill_path, readable);
                    tracing::warn!(
                        "Saved the {readable} GOPs before an unreadable stretch of {} -> {}",
                        spill_path.display(),
                        saved.1.display()
                    );
                    saved_notice(saved);
                    error = error.context("the part before the unreadable stretch was saved as a clip");
                }
                Err(save_error) => tracing::warn!(
                    "Could not save the readable part of {}: {save_error:#}",
                    spill_path.display()
                ),
            }
        }
        return SpillRecovery::Failed {
            error,
            crashed: false,
        };
    }
    if readable == 0 {
        if !discard_unreadable {
            return SpillRecovery::Failed {
                error: anyhow!("no readable footage was found in it")
                    .context(SpillSaveStage::Read),
                crashed: false,
            };
        }
        tracing::warn!(
            "Discarding manual recording spill with no intact footage: {}",
            spill_path.display()
        );
        remove_spill_and_progress(spill_path);
        return SpillRecovery::Discarded;
    }
    let saved_before = read_spill_progress(spill_path);
    if saved_before > readable && !discard_unreadable {
        // Fewer parts can be read from it now than were saved from it once: something
        // happened to the file or to how it is read. Same answer as above: kept.
        return SpillRecovery::Failed {
            error: anyhow!("fewer parts of it can be read now than were saved before")
                .context(SpillSaveStage::Read),
            crashed: false,
        };
    }
    if saved_before >= readable {
        // Every part that is in it was saved; only the clean-up was interrupted (the save
        // job notes its progress after the last part too).
        remove_spill_and_progress(spill_path);
        return SpillRecovery::Discarded;
    }
    match save(readable) {
        Ok(saved) => {
            remove_spill_and_progress(spill_path);
            tracing::info!(
                "Recovered manual recording {} ({readable} GOPs) -> {}",
                saved.0,
                saved.1.display()
            );
            saved_notice(saved);
            SpillRecovery::Saved
        }
        Err(error) => SpillRecovery::Failed {
            // A crash while adding the clip to the library arrives as an error; it is
            // still a crash (see `contain_recovery_panic`).
            crashed: error.downcast_ref::<ClipSaveCrashed>().is_some(),
            error,
        },
    }
}

/// Runs the recovery of one recording so that a panic in it (the muxer on damaged data,
/// say) comes back as a failure of that recording. Unguarded, it ended the worker: the
/// recordings after it were never looked at, on this start or any later one, because the
/// same file crashed the worker again each time.
pub(super) fn contain_recovery_panic(recover: impl FnOnce() -> SpillRecovery) -> SpillRecovery {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(recover)) {
        Ok(outcome) => outcome,
        Err(payload) => {
            let what = panic_text(payload.as_ref());
            SpillRecovery::Failed {
                error: anyhow!("saving it stopped unexpectedly ({what})"),
                crashed: true,
            }
        }
    }
}

/// The recovery pass at recorder start: every recording gets its turn, and one that fails
/// is counted towards being set aside. `recover` is [`recover_one_spill`] outside tests.
pub(super) fn recover_spills_at_startup(
    spills: &[PathBuf],
    cfg: &AppConfig,
    paths: &LumaClipPaths,
    ui_notifier: &UiNotifier,
    mut recover: impl FnMut(&Path) -> SpillRecovery,
) {
    for spill_path in spills {
        // Held until the failure is counted and the file possibly moved away.
        let Some(_claim) = SpillSaveClaim::try_claim(spill_path) else {
            continue; // a save worker from an earlier pipeline run is still on it
        };
        let SpillRecovery::Failed { error: e, crashed } =
            contain_recovery_panic(|| recover(spill_path))
        else {
            continue;
        };
        // A crash is never the disk's doing: it counts against the recording, so a file
        // that crashes the saver each time is set aside instead of retried for ever.
        // Nor is a file that cannot be read left to be reported at every start for ever:
        // after as many occasions it is set aside (kept, with Try Again) like the others.
        let unreadable = e.downcast_ref::<SpillReadFailure>().is_some();
        let environmental =
            !crashed && !unreadable && save_failure_is_environmental(&e, spill_path, cfg);
        match note_failed_recovery(spill_path, environmental) {
            FailedRecovery::WillRetry => {
                tracing::warn!(
                    "Could not recover manual recording {} yet (will retry next start): {e:#}",
                    spill_path.display()
                );
                ui_notifier.notify(DaemonUiEvent::PipelineError {
                    message: format!(
                        "An earlier recording is still waiting to be saved and could not be recovered yet: {e:#}. LumaClip will try again the next time recording starts."
                    ),
                });
            }
            FailedRecovery::SetAside(kept) => {
                if let Some(folder) = kept.parent() {
                    remember_unsaved_folder(&paths.cache_dir, folder);
                }
                if unreadable {
                    // Nothing is wrong with the recording as far as anyone knows. Forget
                    // that this version is done with the set-aside recordings, so the
                    // next starts try it again by themselves (a few times at most).
                    let _ = std::fs::remove_file(paths.cache_dir.join(UNSAVED_TRIED_BY_FILE));
                }
                tracing::error!(
                    "Giving up on manual recording {} after {MAX_SPILL_RECOVERY_ATTEMPTS} failed recoveries; kept at {}: {e:#}",
                    spill_path.display(),
                    kept.display()
                );
                ui_notifier.notify(DaemonUiEvent::PipelineError {
                    // The path comes first: the tray balloon cuts long
                    // messages, and this is the only place it is shown.
                    message: if read_spill_progress(&kept) > 0 {
                        format!(
                            "Only part of an earlier recording could be saved and LumaClip has stopped retrying. The part is in your clips; the recording itself was kept, not deleted: {} (see README.txt there). Reason: {e:#}",
                            kept.display()
                        )
                    } else {
                        format!(
                            "An earlier recording could not be saved and LumaClip has stopped retrying. It was kept, not deleted: {} (see README.txt there). Reason: {e:#}",
                            kept.display()
                        )
                    },
                });
            }
        }
    }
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

/// One more attempt at the recordings that were set aside, on request (Settings > Storage).
/// Each is saved from where it lies: one that fails again simply stays there, uncounted.
/// Blocks until all are done, which can take minutes for long recordings.
pub(super) fn retry_unsaved_recordings(
    cfg: &AppConfig,
    paths: &LumaClipPaths,
    ui_notifier: &UiNotifier,
) -> UnsavedRetryOutcome {
    // `false`: a set-aside recording is never deleted for being unreadable. It held
    // footage when it was set aside, so "nothing readable" now means a read error, damage
    // or a reader that changed, and the user was told the data is kept.
    retry_unsaved_recordings_with(cfg, paths, |spill| {
        if !clips_drive_has_room_for(spill, cfg) {
            // Known before writing gigabytes only to run out of room.
            return SpillRecovery::Failed {
                error: anyhow!(
                    "the clips drive is missing or has less free space than the recording needs"
                ),
                crashed: false,
            };
        }
        recover_one_spill(spill, cfg, paths, ui_notifier, false)
    })
}

/// `recover` is [`recover_one_spill`] outside tests.
pub(super) fn retry_unsaved_recordings_with(
    cfg: &AppConfig,
    paths: &LumaClipPaths,
    mut recover: impl FnMut(&Path) -> SpillRecovery,
) -> UnsavedRetryOutcome {
    let mut outcome = UnsavedRetryOutcome::default();
    for folder in list_unsaved_recordings(cfg, paths).folders {
        for spill_path in set_aside_spills_in(&folder) {
            let Some(_claim) = SpillSaveClaim::try_claim(&spill_path) else {
                outcome.failed += 1;
                outcome.postponed += 1;
                outcome.last_error = Some("it is being saved right now".into());
                continue;
            };
            match contain_recovery_panic(|| recover(&spill_path)) {
                SpillRecovery::Saved => outcome.saved += 1,
                SpillRecovery::Discarded => outcome.discarded += 1,
                SpillRecovery::Failed { error, crashed } => {
                    tracing::warn!(
                        "Set-aside recording {} still cannot be saved: {error:#}",
                        spill_path.display()
                    );
                    outcome.failed += 1;
                    if !crashed && save_failure_is_environmental(&error, &spill_path, cfg) {
                        outcome.postponed += 1;
                    }
                    outcome.last_error = Some(format!("{error:#}"));
                }
            }
        }
        // Nothing left in it: take the note and the folder away again.
        if set_aside_spills_in(&folder).is_empty() {
            let _ = std::fs::remove_file(folder.join("README.txt"));
            let _ = std::fs::remove_dir(&folder); // only succeeds when it is empty
        }
    }
    outcome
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
/// So when recording starts and there are set-aside recordings that this version has not
/// tried yet, it tries them once, in the background. What still fails stays set aside and
/// is left alone until the next version or a click on Try Again.
///
/// "Tried" means a fair try: while any of them fails for a reason outside the recording
/// (clips drive not there yet or full, file busy or unreadable) the version is not done
/// and a later start tries again: at most [`MAX_POSTPONED_UNSAVED_RETRIES`] times, and not
/// within [`SPILL_FAILURE_SPACING`] of the last one. A recording this version set aside
/// itself gets one such extra try as well; that costs one attempt and keeps the note to a
/// single writer.
pub(super) fn retry_unsaved_after_update(
    cfg: AppConfig,
    paths: LumaClipPaths,
    ui_notifier: UiNotifier,
    version: &'static str,
) -> Option<JoinHandle<()>> {
    if unsaved_tried_by(&paths.cache_dir).as_deref() == Some(version) {
        return None;
    }
    let postponed = unsaved_postponed_tries(&paths.cache_dir, version);
    match postponed {
        // Tried a moment ago; whatever was in the way most likely still is.
        Some((_, Some(age))) if age < SPILL_FAILURE_SPACING => return None,
        // The note is dated in the future (the clock was set back since), so it cannot
        // say how long ago that was. Date it again and wait from now.
        Some((tries, None)) => {
            note_unsaved_postponed(&paths.cache_dir, version, tries);
            return None;
        }
        _ => {}
    }
    if list_unsaved_recordings(&cfg, &paths).count == 0 {
        return None; // nothing to try; the note is written when something is set aside
    }
    thread::Builder::new()
        .name("lumaclip-unsaved-retry".into())
        .spawn(move || {
            let outcome = retry_unsaved_recordings(&cfg, &paths, &ui_notifier);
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
        })
        .ok()
}

/// The recordings in one set-aside folder, by the same rule [`list_unsaved_recordings`]
/// counts them (no age filter: a file dated in the future is one too).
pub(super) fn set_aside_spills_in(folder: &Path) -> Vec<PathBuf> {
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

/// Next to a spill file: how many of its GOPs are already saved as clips. A recording that
/// changes format is saved as several clips; if a later one fails, the retry must not save
/// the earlier ones again (on every start, for a part that can never be muxed).
pub(super) fn spill_progress_path(spill_path: &Path) -> PathBuf {
    let mut name = spill_path.as_os_str().to_owned();
    name.push(".saved");
    PathBuf::from(name)
}

pub(super) fn read_spill_progress(spill_path: &Path) -> usize {
    std::fs::read_to_string(spill_progress_path(spill_path))
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

pub(super) fn write_spill_progress(spill_path: &Path, saved_gops: usize) {
    if let Err(e) = std::fs::write(spill_progress_path(spill_path), saved_gops.to_string()) {
        tracing::warn!(
            "Could not note save progress for {}: {e}",
            spill_path.display()
        );
    }
}

/// Removes a spill file whose footage is safely saved (or has none), with its notes.
pub(super) fn remove_spill_and_progress(spill_path: &Path) {
    match std::fs::remove_file(spill_path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            // Still there (held open by another program): its notes stay with it, so the
            // next start sees what was saved and removes it instead of saving it again.
            tracing::warn!(
                "Could not remove the recording file {} yet: {e}",
                spill_path.display()
            );
            return;
        }
    }
    let _ = std::fs::remove_file(spill_progress_path(spill_path));
    let _ = std::fs::remove_file(spill_failures_path(spill_path));
}

/// A recording whose recovery failed on this many separate occasions is set aside.
pub(super) const MAX_SPILL_RECOVERY_ATTEMPTS: u32 = 3;
/// Failures closer together than this are one occasion: the recorder can restart several
/// times a minute while the same problem lasts.
pub(super) const SPILL_FAILURE_SPACING: Duration = Duration::from_secs(10 * 60);
/// Folder (next to the spill files) for recordings LumaClip has given up on.
pub(super) const UNSAVED_RECORDINGS_DIR: &str = "unsaved-recordings";

/// Next to a spill file: on how many occasions saving it has failed.
pub(super) fn spill_failures_path(spill_path: &Path) -> PathBuf {
    let mut name = spill_path.as_os_str().to_owned();
    name.push(".failures");
    PathBuf::from(name)
}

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

/// Whether the clips drive is there and has at least the recording's size free (a clip is
/// about as large as the recording it is made from).
pub(super) fn clips_drive_has_room_for(spill_path: &Path, cfg: &AppConfig) -> bool {
    let clips_dir = lumaclip_core::resolve_storage_layout(&cfg.buffer.clips_dir).clips_dir;
    // The clips folder is created on the first save; until then its drive is what counts.
    let mut on_drive = clips_dir.as_path();
    while !on_drive.exists() {
        match on_drive.parent() {
            Some(parent) => on_drive = parent,
            None => break,
        }
    }
    let needed = std::fs::metadata(spill_path).map(|m| m.len()).unwrap_or(0);
    free_space_bytes(on_drive).is_some_and(|free| free >= needed)
}

/// Left in the folder for set-aside recordings, so whoever finds multi-gigabyte files
/// there knows what they are.
pub(super) const UNSAVED_RECORDINGS_README: &str = "LumaClip could not turn the recordings in this folder into clips and has stopped trying.\r\n\r\nLumaClip tries them once more by itself after an update. To have it try at any other time: open LumaClip's Settings, go to the Buffer & Privacy tab and click Try Again.\r\nTo free the disk space: delete the files.\r\n";

/// Moves a spill (and its progress note) into the folder for recordings that are no longer
/// retried. Nothing is deleted: the footage stays on disk for the user to deal with.
pub(super) fn set_spill_aside(spill_path: &Path) -> Result<PathBuf> {
    let dir = spill_path
        .parent()
        .ok_or_else(|| anyhow!("spill file has no folder"))?
        .join(UNSAVED_RECORDINGS_DIR);
    std::fs::create_dir_all(&dir)?;
    let name = spill_path
        .file_name()
        .ok_or_else(|| anyhow!("spill file has no name"))?;
    let dest = dir.join(name);
    let saved_gops = read_spill_progress(spill_path);
    std::fs::rename(spill_path, &dest)?;
    // The progress note is written afresh next to the moved file rather than moved: a
    // failed second rename would leave the recording without it and a stray note behind.
    if saved_gops > 0 {
        write_spill_progress(&dest, saved_gops);
    }
    let _ = std::fs::remove_file(spill_progress_path(spill_path));
    let _ = std::fs::remove_file(spill_failures_path(spill_path));
    let readme = dir.join("README.txt");
    if !readme.exists() {
        let _ = std::fs::write(&readme, UNSAVED_RECORDINGS_README);
    }
    Ok(dest)
}

/// Recordings LumaClip gave up saving and set aside, for display in Settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnsavedRecordings {
    pub count: usize,
    pub total_bytes: u64,
    /// The folders that hold at least one of them.
    pub folders: Vec<PathBuf>,
}

/// In the cache folder: every other folder a recording was set aside in. The buffer folder
/// can be changed in Settings afterwards, and the files must stay findable.
pub(super) const UNSAVED_FOLDERS_INDEX: &str = "unsaved-recordings-folders.txt";

pub(super) fn same_folder(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

pub(super) fn remembered_unsaved_folders(cache_dir: &Path) -> Vec<PathBuf> {
    std::fs::read_to_string(cache_dir.join(UNSAVED_FOLDERS_INDEX))
        .map(|text| {
            text.lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(PathBuf::from)
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn remember_unsaved_folder(cache_dir: &Path, folder: &Path) {
    if same_folder(folder, &cache_dir.join(UNSAVED_RECORDINGS_DIR))
        || remembered_unsaved_folders(cache_dir)
            .iter()
            .any(|known| same_folder(known, folder))
    {
        return;
    }
    use std::io::Write;
    let written = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(cache_dir.join(UNSAVED_FOLDERS_INDEX))
        .and_then(|mut f| writeln!(f, "{}", folder.display()));
    if let Err(e) = written {
        tracing::warn!("Could not note where a recording was set aside: {e}");
    }
}

/// Finds the set-aside recordings: next to the cache, next to the current buffer folder,
/// and in every folder one was set aside in earlier (a recording is set aside inside the
/// folder its spill file was in).
pub fn list_unsaved_recordings(cfg: &AppConfig, paths: &LumaClipPaths) -> UnsavedRecordings {
    let mut candidates = vec![paths.cache_dir.join(UNSAVED_RECORDINGS_DIR)];
    if let Some(ring_dir) = cfg.buffer.ring_dir.as_ref() {
        candidates.push(ring_dir.join(UNSAVED_RECORDINGS_DIR));
    }
    candidates.extend(remembered_unsaved_folders(&paths.cache_dir));
    let mut dirs: Vec<PathBuf> = Vec::new();
    for dir in candidates {
        if !dirs.iter().any(|known| same_folder(known, &dir)) {
            dirs.push(dir);
        }
    }

    let mut found = UnsavedRecordings::default();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut any = false;
        for entry in entries.filter_map(|e| e.ok()) {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_file() && name.starts_with("manual_") && name.ends_with(".luma") {
                found.count += 1;
                found.total_bytes += meta.len();
                any = true;
            }
        }
        if any {
            found.folders.push(dir);
        }
    }
    found
}

/// What became of a recording whose recovery just failed.
#[derive(Debug, PartialEq)]
pub(super) enum FailedRecovery {
    /// Left in place; tried again the next time the recorder starts.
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
