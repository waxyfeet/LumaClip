//! Recordings that were not saved at once: found again, saved, or set aside.

use super::tests::{save_events, temp_paths, tiny_gop, RemoveFolder};
use super::*;
use lumaclip_buffer::SpillPart;
use lumaclip_core::{ClipOrigin, ClipQuery};
use std::cell::RefCell;
use std::io::{Cursor, Read, Seek, SeekFrom};

/// Makes the file of a recording, the way the recorder does. Says where its parts are.
pub(super) fn record(path: &Path, pieces: impl IntoIterator<Item = GopChunk>) -> Vec<SpillPart> {
    let recording = SpillWriter::create(path).unwrap();
    for piece in pieces {
        assert!(recording.push(Arc::new(piece)));
    }
    let finished = recording.finish().unwrap();
    assert_eq!(finished.failure, None);
    finished.file.parts().to_vec()
}

pub(super) fn look(spill: &Path) -> SpillContents {
    look_into_spill(spill, &|| false).unwrap()
}

/// Spoils one byte in the middle of a piece.
fn damage(path: &Path, piece: usize) {
    let at = look(path).pieces[piece].offset as usize + 100;
    let mut bytes = std::fs::read(path).unwrap();
    bytes[at] ^= 0xFF;
    std::fs::write(path, bytes).unwrap();
}

/// Pretends that a note was written on an earlier occasion.
fn backdate(note: &Path) {
    let note = std::fs::File::options().write(true).open(note).unwrap();
    note.set_modified(std::time::SystemTime::now() - Duration::from_secs(3600)).unwrap();
}

pub(super) fn listener() -> (UiNotifier, std::sync::mpsc::Receiver<DaemonUiEvent>) {
    let (tx, rx) = std::sync::mpsc::channel();
    (UiNotifier::new(Some(tx)), rx)
}

fn problem(event: &DaemonUiEvent) -> &str {
    match event {
        DaemonUiEvent::PipelineError { message } => message,
        other => panic!("unexpected event: {other:?}"),
    }
}

pub(super) fn all_clips(paths: &LumaClipPaths) -> Vec<ClipRecord> {
    ClipCatalog::open(&paths.db_file).unwrap().list_clips(&ClipQuery::default()).unwrap()
}

#[test]
fn an_unsaveable_recording_is_set_aside_after_three_separate_failures() {
    let (dir, paths, cfg) = temp_paths("spill_cap");
    let spill = dir.join("manual_bad.luma");
    std::fs::write(&spill, b"footage").unwrap();
    SpillProgress { pieces: 2, bytes: 3 }.write_beside(&spill);
    let failures = spill_failures_path(&spill);

    // A full disk or an unplugged drive is not the recording's fault: never counted.
    for _ in 0..10 {
        assert_eq!(note_failed_recovery(&spill, true), FailedRecovery::WillRetry);
    }
    assert!(!failures.exists());

    // First failure, then two more restarts within the same minute: one occasion.
    for _ in 0..3 {
        assert_eq!(note_failed_recovery(&spill, false), FailedRecovery::WillRetry);
    }
    assert_eq!(std::fs::read_to_string(&failures).unwrap(), "1");

    backdate(&failures);
    assert_eq!(note_failed_recovery(&spill, false), FailedRecovery::WillRetry);
    assert_eq!(std::fs::read_to_string(&failures).unwrap(), "2");

    backdate(&failures);
    let kept = dir.join(UNSAVED_RECORDINGS_DIR).join("manual_bad.luma");
    assert_eq!(note_failed_recovery(&spill, false), FailedRecovery::SetAside(kept.clone()));
    // Nothing is deleted: the footage and its progress note moved together.
    assert_eq!(std::fs::read(&kept).unwrap(), b"footage");
    assert_eq!(SpillProgress::read_beside(&kept), SpillProgress { pieces: 2, bytes: 3 });
    assert!(!spill.exists() && !failures.exists() && !spill_progress_path(&spill).exists());
    // And it no longer waits to be saved.
    assert!(waiting_recordings(&cfg, &paths).is_empty());

    assert!(dir.join(UNSAVED_RECORDINGS_DIR).join("README.txt").exists());

    // A note dated in the future (clock set back) does not let quick restarts count.
    let skewed = dir.join("manual_skew.luma");
    std::fs::write(&skewed, b"x").unwrap();
    assert_eq!(note_failed_recovery(&skewed, false), FailedRecovery::WillRetry);
    std::fs::File::options()
        .write(true)
        .open(spill_failures_path(&skewed))
        .unwrap()
        .set_modified(std::time::SystemTime::now() + Duration::from_secs(86_400))
        .unwrap();
    for _ in 0..5 {
        assert_eq!(note_failed_recovery(&skewed, false), FailedRecovery::WillRetry);
    }
    assert_eq!(std::fs::read_to_string(spill_failures_path(&skewed)).unwrap(), "1");

    // A saved recording leaves no failure note behind.
    let ok = dir.join("manual_ok.luma");
    std::fs::write(&ok, b"x").unwrap();
    assert_eq!(note_failed_recovery(&ok, false), FailedRecovery::WillRetry);
    assert!(spill_failures_path(&ok).exists(), "the failure was noted");
    assert!(remove_spill_and_notes(&ok));
    assert!(!spill_failures_path(&ok).exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn recordings_that_wait_or_were_set_aside_are_found_wherever_they_lie() {
    let (root, mut paths, mut cfg) = temp_paths("unsaved_list");
    let ring = root.join("custom-ring");
    std::fs::create_dir_all(&ring).unwrap();
    paths.cache_dir = root.join("cache");
    std::fs::create_dir_all(&paths.cache_dir).unwrap();
    cfg.buffer.ring_dir = Some(ring.clone());

    // There is none (the folders for them do not even exist): an empty answer, no error.
    assert_eq!(list_unsaved_recordings(&cfg, &paths), UnsavedRecordings::default());

    // One that waits, and one set aside by the real code path in each place.
    std::fs::write(ring.join("manual_waits.luma"), vec![0u8; 30]).unwrap();
    for (dir, name, bytes) in [(&paths.cache_dir, "manual_a.luma", 5usize), (&ring, "manual_b.luma", 7)] {
        let spill = dir.join(name);
        std::fs::write(&spill, vec![0u8; bytes]).unwrap();
        SpillProgress { pieces: 1, bytes: 2 }.write_beside(&spill);
        set_spill_aside(&spill).unwrap();
    }
    let found = list_unsaved_recordings(&cfg, &paths);
    // The notes and the README are not recordings.
    assert_eq!((found.count, found.total_bytes), (3, 42));
    let aside = |dir: &Path| dir.join(UNSAVED_RECORDINGS_DIR);
    assert_eq!(found.folders, vec![ring.clone(), aside(&paths.cache_dir), aside(&ring)]);

    // The ring folder being the cache folder is not counted twice.
    cfg.buffer.ring_dir = Some(paths.cache_dir.clone());
    assert_eq!(list_unsaved_recordings(&cfg, &paths).count, 1);

    // Another folder was chosen in Settings since: the old one is still looked into,
    // because it was remembered (once, however often).
    for _ in 0..2 {
        remember_folder(&paths.cache_dir, &ring);
        remember_folder(&paths.cache_dir, &paths.cache_dir);
    }
    assert_eq!(remembered_folders(&paths.cache_dir), vec![ring.clone()]);
    cfg.buffer.ring_dir = Some(root.join("new-ring"));
    assert_eq!(list_unsaved_recordings(&cfg, &paths).count, 3);
    // Still listed once when the old folder is configured again.
    cfg.buffer.ring_dir = Some(ring.clone());
    assert_eq!(list_unsaved_recordings(&cfg, &paths).count, 3);

    // An earlier version noted the folder for the ones that were set aside.
    let note = paths.cache_dir.join(RECORDING_FOLDERS_FILE);
    std::fs::write(&note, format!("{}\r\n", aside(&ring).display())).unwrap();
    assert_eq!(remembered_folders(&paths.cache_dir), vec![ring.clone()]);

    // A folder is forgotten once there is nothing in it, and not while its drive is away.
    let away = PathBuf::from("Q:\\not there");
    let is_away = ClipCatalog::offline_drive(&away).is_some();
    remember_folder(&paths.cache_dir, &away);
    forget_empty_folders(&paths.cache_dir);
    assert!(remembered_folders(&paths.cache_dir).contains(&ring));
    std::fs::remove_dir_all(&ring).unwrap();
    forget_empty_folders(&paths.cache_dir);
    let left = if is_away { vec![away] } else { Vec::new() };
    assert_eq!(remembered_folders(&paths.cache_dir), left);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_recording_that_is_still_being_made_does_not_wait_to_be_saved() {
    let (root, paths, cfg) = temp_paths("spill_live");
    std::fs::write(root.join("ring.luma"), b"ring").unwrap();
    std::fs::write(root.join("manual_notes.txt"), b"x").unwrap();
    let spill = root.join("manual_aaaa.luma");
    let recording = SpillWriter::create(&spill).unwrap();
    assert!(recording.push(Arc::new(tiny_gop(0))));
    let deadline = Instant::now() + Duration::from_secs(10);
    while !spill.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(waiting_recordings(&cfg, &paths).is_empty());
    assert!(SpillSaveClaim::try_claim(&spill).is_none());

    // The one whose save has just begun has claimed it before the file is let go.
    let finished = recording.finish().unwrap();
    let claim = SpillSaveClaim::claim_own(&spill);
    drop(finished);
    assert!(waiting_recordings(&cfg, &paths).is_empty());
    drop(claim);
    assert_eq!(waiting_recordings(&cfg, &paths), vec![spill]);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_file_without_any_footage_is_cleaned_up_and_others_are_left_alone() {
    let (root, paths, cfg) = temp_paths("spill_orphans");
    let garbage = root.join("manual_aaaa.luma");
    std::fs::write(&garbage, b"garbage").unwrap();
    std::fs::write(root.join("ring.luma"), b"ring").unwrap();
    std::fs::write(root.join("manual_notes.txt"), b"x").unwrap();
    let (ui, heard) = listener();
    save_waiting(&cfg, &paths, &ui);
    assert!(!garbage.exists());
    assert!(root.join("ring.luma").exists());
    assert!(root.join("manual_notes.txt").exists());
    assert!(heard.try_recv().is_err(), "nothing to say about it");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_crash_while_recovering_one_recording_does_not_stop_the_others() {
    let (root, paths, cfg) = temp_paths("spill_crash");
    let first = root.join("manual_aaaa.luma");
    let second = root.join("manual_bbbb.luma");
    std::fs::write(&first, b"damaged").unwrap();
    std::fs::write(&second, b"fine").unwrap();
    let (ui, heard) = listener();

    let mut seen = Vec::new();
    recover_spills(&[first.clone(), second.clone()], &cfg, &paths, &ui, |spill| {
        seen.push(spill.to_path_buf());
        if spill == first {
            panic!("muxer hit damaged data");
        }
        SpillRecovery::Saved
    });
    assert_eq!(seen, vec![first.clone(), second.clone()], "the second one got its turn");
    // The crash is reported, and counted against the recording (a disk problem is not).
    let event = heard.try_recv().unwrap();
    let message = problem(&event);
    assert!(message.contains("stopped unexpectedly"), "{message}");
    assert!(message.contains("muxer hit damaged data"), "{message}");
    assert!(spill_failures_path(&first).exists(), "the crash counts as a failed attempt");
    assert!(!spill_failures_path(&second).exists());
    assert!(first.exists(), "nothing is deleted");

    // A panic with a formatted message is described too.
    let text = match contain_recovery_panic(|| panic!("part {} of {}", 3, 9)) {
        SpillRecovery::Failed { error, crashed } => {
            assert!(crashed);
            format!("{error:#}")
        }
        other => panic!("unexpected outcome: {other:?}"),
    };
    assert!(text.contains("part 3 of 9"), "{text}");
    let _ = std::fs::remove_dir_all(&root);
}

// Windows byte-range locks are mandatory: a second handle's reads really fail.
/// It was no failure, and the user is not told anything while LumaClip goes away.
#[test]
fn what_quitting_cuts_off_is_left_for_the_next_start_without_a_word() {
    let (root, paths, cfg) = temp_paths("cut_off");
    let _cleanup = RemoveFolder(root.clone());
    let spills = ["manual_aaaa.luma", "manual_bbbb.luma"].map(|name| root.join(name));
    for spill in &spills {
        record(spill, (0..2).map(tiny_gop));
    }
    let (mut ui, heard) = listener();
    ui.closing = Closing::since(Instant::now());
    let mut asked = 0;
    recover_spills(&spills, &cfg, &paths, &ui, |spill| {
        asked += 1;
        recover_one_spill(spill, &cfg, &paths, &ui, false)
    });
    save_waiting(&cfg, &paths, &ui);
    assert_eq!(asked, 1, "the second one does not get a turn any more");
    assert!(heard.try_recv().is_err());
    assert!(spills.iter().all(|spill| spill.exists() && !spill_failures_path(spill).exists()));

    // Also not a try of this version at the ones that were set aside.
    let aside = set_spill_aside(&spills[1]).unwrap();
    retry_unsaved_after_update(&cfg, &paths, &ui, APP_VERSION);
    assert_eq!(unsaved_tried_by(&paths.cache_dir), None);

    let (ui, _heard) = listener();
    save_waiting(&cfg, &paths, &ui);
    retry_unsaved_after_update(&cfg, &paths, &ui, APP_VERSION);
    assert!(!spills[0].exists() && !aside.exists());
    assert_eq!(all_clips(&paths).len(), 2);
}

#[test]
fn a_left_over_recording_that_cannot_be_read_is_kept_and_reported() {
    let (root, paths, cfg) = temp_paths("spill_locked");
    let spill = root.join("manual_aaaa.luma");
    // Not a recording at all: once it can be read, recovery finds nothing in it and
    // removes it. While it cannot be read, that must not be concluded.
    std::fs::write(&spill, b"no footage in here").unwrap();
    let holder = std::fs::OpenOptions::new().read(true).write(true).open(&spill).unwrap();
    holder.lock().unwrap();

    let (ui, heard) = listener();
    let outcome = recover_one_spill(&spill, &cfg, &paths, &ui, false);
    let SpillRecovery::Failed { error, crashed: false } = outcome else {
        panic!("unexpected outcome: {outcome:?}");
    };
    assert!(!failure_is_the_recordings_fault(&error), "{error:#}");
    assert!(save_failure_is_environmental(&error, &spill, &cfg));
    assert!(spill.exists(), "kept: nothing is known about what is in it");
    holder.unlock().unwrap();
    drop(holder);

    // The user hears of it, and the occasion is counted. After three the recording is set
    // aside (kept) rather than reported at every start for ever.
    let mut failure = Some(SpillRecovery::Failed { error, crashed: false });
    recover_spills(&[spill.clone()], &cfg, &paths, &ui, |_| failure.take().unwrap());
    let event = heard.try_recv().unwrap();
    let message = problem(&event);
    assert!(message.contains("still waiting to be saved: its file could not be read"), "{message}");
    assert!(spill.exists());
    assert_eq!(std::fs::read_to_string(spill_failures_path(&spill)).unwrap(), "1");

    let outcome = recover_one_spill(&spill, &cfg, &paths, &ui, false);
    assert!(matches!(outcome, SpillRecovery::Discarded));
    assert!(!spill.exists(), "readable now, and there really is nothing in it");
    let _ = std::fs::remove_dir_all(&root);
}

/// What was found in a file with so many intact pieces of ten bytes.
fn found(pieces: usize) -> SpillContents {
    SpillContents {
        pieces: (0..pieces)
            .map(|n| SpillPart { first_gop: n, gops: 1, offset: 10 * n as u64 })
            .collect(),
        ..Default::default()
    }
}

/// The same, where the drive cannot read what follows.
fn found_until_unreadable(pieces: usize) -> SpillContents {
    let error = anyhow::Error::new(std::io::Error::other("bad sector"));
    SpillContents {
        read_failure: Some(error.context(SpillReadFailure)),
        ..found(pieces)
    }
}

fn a_clip() -> SavedClip {
    SavedClip {
        id: "clip".into(),
        path: "clip.mp4".into(),
        title: "Hades II".into(),
        duration_ms: 1_000,
        ended_at: Utc::now(),
        gaps: Vec::new(),
        unreadable_ms: 0,
    }
}

#[test]
fn what_comes_before_an_unreadable_stretch_is_saved_and_the_recording_kept() {
    let (root, _paths, _cfg) = temp_paths("spill_badpart");
    let spill = root.join("manual_aaaa.luma");
    std::fs::write(&spill, b"stands in for a recording").unwrap();
    let (ui, heard) = listener();
    let saves = RefCell::new(Vec::new());
    // Notes how far it came, like the real one.
    let save_to = |spill: &Path, found: &SpillContents| {
        let pieces = found.pieces.len();
        saves.borrow_mut().push(pieces);
        SpillProgress { pieces, bytes: 10 * pieces as u64 }.write_beside(spill);
        RecordingSave { clips: vec![a_clip()], error: None }
    };
    let recover = |spill: &Path, found, set_aside| {
        recover_contents(spill, found, &ui, set_aside, |found, _| save_to(spill, found))
    };
    let expect_read_failure = |outcome: SpillRecovery| match outcome {
        SpillRecovery::Failed { error, crashed: false } => {
            assert!(error.is::<SpillReadFailure>(), "{error:#}");
            format!("{error:#}")
        }
        other => panic!("unexpected outcome: {other:?}"),
    };

    // Two pieces can be read, then the drive gives up: those two are saved, the file
    // stays, and the note says how far the saved part goes.
    let text = expect_read_failure(recover(&spill, found_until_unreadable(2), false));
    assert!(text.contains("the part before the unreadable stretch was saved as a clip"), "{text}");
    assert_eq!(*saves.borrow(), vec![2]);
    assert!(spill.exists());
    match save_events(&heard).as_slice() {
        [DaemonUiEvent::SaveStarted { .. }, DaemonUiEvent::SaveEnded { clip_id: Some(_), .. }, DaemonUiEvent::ReplaySaved { .. }] => {}
        other => panic!("unexpected events: {other:?}"),
    }

    // The next start finds the same: nothing is saved twice, nothing is deleted.
    let text = expect_read_failure(recover(&spill, found_until_unreadable(2), false));
    assert!(!text.contains("was saved as a clip"), "{text}");
    assert_eq!(*saves.borrow(), vec![2]);
    assert!(spill.exists() && heard.try_recv().is_err());

    // Even when nothing at all precedes the unreadable stretch, the file is not
    // discarded as empty.
    let fresh = root.join("manual_bbbb.luma");
    std::fs::write(&fresh, b"x").unwrap();
    expect_read_failure(recover(&fresh, found_until_unreadable(0), false));
    assert!(fresh.exists());
    assert_eq!(*saves.borrow(), vec![2]);

    // The part that can be read fails to save. That is what is in the way now, and not
    // something to hold against the recording.
    let outcome = recover_contents(&fresh, found_until_unreadable(3), &ui, false, |_, _| {
        RecordingSave { clips: Vec::new(), error: Some(anyhow!("clips drive is full")) }
    });
    let SpillRecovery::Failed { error, .. } = outcome else {
        panic!("unexpected outcome: {outcome:?}");
    };
    assert!(!error.is::<SpillReadFailure>(), "{error:#}");
    assert!(fresh.exists());
    assert_eq!(SpillProgress::read_beside(&fresh), SpillProgress::default());

    // Later the whole file can be read: the rest is saved (the save goes on after the
    // progress note) and the recording is done with.
    assert!(matches!(recover(&spill, found(5), false), SpillRecovery::Saved));
    assert_eq!(*saves.borrow(), vec![2, 5]);
    assert!(!spill.exists() && !spill_progress_path(&spill).exists());

    // A set-aside recording whose every readable piece is saved is done with too; one with
    // fewer readable pieces than were saved from it is kept.
    let aside = root.join("manual_cccc.luma");
    std::fs::write(&aside, b"x").unwrap();
    SpillProgress { pieces: 4, bytes: 40 }.write_beside(&aside);
    match recover(&aside, found(3), true) {
        SpillRecovery::Failed { error, .. } => {
            assert!(format!("{error:#}").contains("fewer parts"), "{error:#}");
            assert!(failure_is_the_recordings_fault(&error));
        }
        other => panic!("unexpected outcome: {other:?}"),
    }
    assert!(aside.exists());
    assert!(matches!(recover(&aside, found(4), true), SpillRecovery::Discarded));
    assert!(!aside.exists() && !spill_progress_path(&aside).exists());
    assert_eq!(*saves.borrow(), vec![2, 5], "neither was saved again");
    let _ = std::fs::remove_dir_all(&root);
}

/// Another program holds the file without allowing it to be deleted.
#[test]
fn a_saved_recording_that_cannot_be_removed_keeps_its_notes_and_is_not_saved_again() {
    use std::os::windows::fs::OpenOptionsExt;
    let (root, paths, cfg) = temp_paths("spill_undeletable");
    let _cleanup = RemoveFolder(root.clone());
    let spill = root.join("manual_aaaa.luma");
    record(&spill, (0..3).map(tiny_gop));
    let (ui, _heard) = listener();

    const FILE_SHARE_READ: u32 = 1; // no FILE_SHARE_DELETE
    let holder =
        std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(&spill).unwrap();
    let outcome = recover_one_spill(&spill, &cfg, &paths, &ui, false);
    assert!(matches!(outcome, SpillRecovery::Saved), "{outcome:?}");
    assert!(spill.exists(), "could not be removed while it is held");
    let progress = SpillProgress::read_beside(&spill);
    assert_eq!(progress, SpillProgress { pieces: 3, bytes: spill_size(&spill) });
    assert_eq!(bytes_to_save(&spill), 0);

    // The next look: nothing left to save, and now it can be removed.
    drop(holder);
    let outcome = recover_one_spill(&spill, &cfg, &paths, &ui, false);
    assert!(matches!(outcome, SpillRecovery::Discarded), "{outcome:?}");
    assert!(!spill.exists() && !spill_progress_path(&spill).exists());
    assert_eq!(all_clips(&paths).len(), 1, "saved once");
}

#[test]
fn a_recording_that_stays_unreadable_is_set_aside_with_its_saved_part_named() {
    let (root, paths, cfg) = temp_paths("spill_unreadable_cap");
    let spill = root.join("manual_aaaa.luma");
    std::fs::write(&spill, b"stands in for a recording").unwrap();
    // Its readable part was saved on an earlier start.
    SpillProgress { pieces: 2, bytes: 20 }.write_beside(&spill);
    let (ui, heard) = listener();
    let unreadable = |_: &Path| SpillRecovery::Failed {
        error: anyhow::Error::new(std::io::Error::other("bad sector"))
            .context(SpillReadFailure)
            .context(SpillSaveStage::Read),
        crashed: false,
    };

    note_unsaved_tried_by(&paths.cache_dir, APP_VERSION);
    for occasion in 1..MAX_SPILL_RECOVERY_ATTEMPTS {
        recover_spills(&[spill.clone()], &cfg, &paths, &ui, unreadable);
        if occasion == 1 {
            let event = heard.try_recv().unwrap();
            let message = problem(&event);
            assert!(message.contains("still waiting to be saved"), "{message}");
            assert!(message.contains("Only part of it is saved"), "{message}");
        }
        assert!(heard.try_recv().is_err(), "told once, however often it is tried");
        let failures = spill_failures_path(&spill);
        assert_eq!(std::fs::read_to_string(&failures).unwrap(), occasion.to_string());
        backdate(&failures);
    }
    recover_spills(&[spill.clone()], &cfg, &paths, &ui, unreadable);
    let kept = root.join(UNSAVED_RECORDINGS_DIR).join("manual_aaaa.luma");
    assert!(kept.exists() && !spill.exists(), "set aside, not deleted");
    let progress = SpillProgress::read_beside(&kept);
    assert_eq!(progress.pieces, 2, "a later try goes on after the saved part");
    assert_eq!(
        unsaved_tried_by(&paths.cache_dir),
        None,
        "this version is no longer done: later starts try the unreadable one again"
    );
    let event = heard.try_recv().unwrap();
    let message = problem(&event);
    assert!(message.contains("could be saved only in part"), "{message}");
    assert!(message.contains("kept, not deleted"), "{message}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_new_version_tries_the_set_aside_recordings_once() {
    let (root, paths, cfg) = temp_paths("retry_version");
    let ui = UiNotifier::new(None);
    let try_as = |version: &str| retry_unsaved_after_update(&cfg, &paths, &ui, version);
    // Nothing set aside: nothing happens and nothing is noted.
    assert!(!try_as("1.0.0"));
    assert_eq!(unsaved_tried_by(&paths.cache_dir), None);

    let spill = root.join("manual_aaaa.luma");
    std::fs::write(&spill, b"cannot be read as a recording").unwrap();
    let kept = set_spill_aside(&spill).unwrap();
    assert_eq!(unsaved_tried_by(&paths.cache_dir), None);

    // Not tried by any version yet: tried once. It has no footage, which is about the
    // recording, so that was a fair try.
    assert!(try_as("1.0.0"));
    assert_eq!(unsaved_tried_by(&paths.cache_dir).as_deref(), Some("1.0.0"));
    assert!(kept.exists(), "still not saveable: kept where it was");
    // The same version does not try again on the next start...
    assert!(!try_as("1.0.0"));
    // ...the next version does, once.
    assert!(try_as("1.1.0"));
    assert_eq!(unsaved_tried_by(&paths.cache_dir).as_deref(), Some("1.1.0"));
    assert!(!try_as("1.1.0"));
    assert!(kept.exists());

    // A try that fails for a reason outside the recording does not use up the version's
    // turn: here another program has the file.
    let note = paths.cache_dir.join(UNSAVED_TRIED_BY_FILE);
    let holder = std::fs::File::open(&kept).unwrap();
    assert!(try_as("1.2.0"));
    assert_eq!(unsaved_tried_by(&paths.cache_dir), None, "1.2.0 is not done");
    assert!(matches!(
        unsaved_postponed_tries(&paths.cache_dir, "1.2.0"),
        Some((1, Some(_)))
    ));
    // Not again within minutes (LumaClip can be started several times a minute)...
    assert!(!try_as("1.2.0"));
    // ...but on a later occasion, and then it can be read: a fair try, done.
    backdate(&note);
    drop(holder);
    assert!(try_as("1.2.0"));
    assert_eq!(unsaved_tried_by(&paths.cache_dir).as_deref(), Some("1.2.0"));
    assert!(!try_as("1.2.0"));

    // A file that never becomes readable does not make every start try for ever.
    let holder = std::fs::File::open(&kept).unwrap();
    for tries in 1..MAX_POSTPONED_UNSAVED_RETRIES {
        assert!(try_as("1.3.0"));
        assert!(matches!(
            unsaved_postponed_tries(&paths.cache_dir, "1.3.0"),
            Some((n, _)) if n == tries
        ));
        backdate(&note);
    }
    assert!(try_as("1.3.0"));
    assert_eq!(unsaved_tried_by(&paths.cache_dir).as_deref(), Some("1.3.0"));
    backdate(&note);
    assert!(!try_as("1.3.0"));
    drop(holder);
    assert!(kept.exists(), "never deleted along the way");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn set_aside_recordings_can_be_tried_again_where_they_lie() {
    let (root, paths, mut cfg) = temp_paths("spill_retry");
    let ring = root.join("ring-folder");
    std::fs::create_dir_all(&ring).unwrap();
    cfg.buffer.ring_dir = Some(ring.clone());
    let in_cache = root.join("manual_aaaa.luma");
    let in_ring = ring.join("manual_bbbb.luma");
    let crashing = ring.join("manual_cccc.luma");
    for spill in [&in_cache, &in_ring, &crashing] {
        std::fs::write(spill, b"recording").unwrap();
    }
    let kept_cache = set_spill_aside(&in_cache).unwrap();
    let kept_ring = set_spill_aside(&in_ring).unwrap();
    let kept_crashing = set_spill_aside(&crashing).unwrap();
    let kept = [kept_cache.clone(), kept_ring.clone(), kept_crashing.clone()];
    assert_eq!(list_unsaved_recordings(&cfg, &paths).count, 3);

    // One saves, one fails again, one crashes the saver: all three are attempted, the
    // failures stay where they are and are not counted towards anything.
    let mut outcome = UnsavedRetryOutcome::default();
    retry_each(&kept, &cfg, &mut outcome, |spill| {
        if spill == kept_cache {
            remove_spill_and_notes(spill);
            SpillRecovery::Saved
        } else if spill == kept_ring {
            SpillRecovery::Failed {
                error: anyhow!("clips drive is full"),
                crashed: false,
            }
        } else {
            panic!("damaged")
        }
    });
    assert_eq!((outcome.saved, outcome.failed, outcome.discarded), (1, 2, 0));
    assert!(outcome.last_error.is_some());
    assert!(!kept_cache.exists());
    assert!(kept_ring.exists() && kept_crashing.exists(), "failed ones are kept in place");
    assert!(!spill_failures_path(&kept_ring).exists(), "a retry on request is not counted");
    // The emptied folder is tidied away, the one still in use keeps its note.
    assert!(!kept_cache.parent().unwrap().exists());
    assert!(kept_ring.parent().unwrap().join("README.txt").exists());
    assert_eq!(list_unsaved_recordings(&cfg, &paths).count, 2);

    // The real thing. From the two set-aside files nothing can be read: they are never
    // deleted for that. The same file as one that waits, which never held more, is. And
    // the user's click also saves a recording that waits.
    record(&root.join("manual_dddd.luma"), (0..2).map(tiny_gop));
    std::fs::write(root.join("manual_eeee.luma"), b"recording").unwrap();
    let (ui, _heard) = listener();
    let outcome = retry_unsaved_recordings(&cfg, &paths, &ui);
    assert_eq!((outcome.saved, outcome.failed, outcome.discarded), (1, 2, 1));
    assert!(outcome.last_error.as_deref().unwrap().contains("no readable footage"));
    assert!(kept_ring.exists() && kept_crashing.exists(), "kept, as the user was told");
    assert_eq!(list_unsaved_recordings(&cfg, &paths).count, 2);
    assert_eq!(all_clips(&paths).len(), 1);

    // One that is being saved already is left to whoever is at it.
    let claim = SpillSaveClaim::try_claim(&kept_ring).unwrap();
    let mut outcome = UnsavedRetryOutcome::default();
    retry_each(&kept[1..], &cfg, &mut outcome, |_| SpillRecovery::Saved);
    assert_eq!((outcome.saved, outcome.failed), (1, 1));
    drop(claim);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_folder_was_changed_and_the_recording_still_gets_its_game_and_its_time() {
    let (root, paths, mut cfg) = temp_paths("old_folder");
    let _cleanup = RemoveFolder(root.clone());
    let old = root.join("old folder");
    std::fs::create_dir_all(&old).unwrap();
    let spill = old.join("manual_aaaa.luma");
    record(&spill, (0..3).map(tiny_gop));
    // Written when the recording began; its last picture ends at a quarter past eight.
    let evening: DateTime<Utc> = "2026-12-24T20:15:00Z".parse().unwrap();
    let last = tiny_gop(2).video_packets.pop().unwrap();
    let ends_us = last.pts_us + last.duration_us;
    let about = AboutFootage {
        game_name: "Hades II".into(),
        game_exe: "Hades2.exe".into(),
        wall: evening - chrono::Duration::microseconds(ends_us),
        clock_us: 0,
    };
    about.write_beside(&spill);
    assert_eq!(AboutFootage::read_beside(&spill), Some(about));
    remember_folder(&paths.cache_dir, &old);
    cfg.buffer.ring_dir = Some(root.join("new folder"));

    let (ui, heard) = listener();
    save_waiting(&cfg, &paths, &ui);
    let clips = all_clips(&paths);
    let [clip] = clips.as_slice() else {
        panic!("unexpected clips: {clips:?}");
    };
    assert_eq!((clip.game_name.as_str(), clip.game_exe.as_str()), ("Hades II", "Hades2.exe"));
    assert_eq!(clip.recorded_at, Some(evening));
    assert_eq!(clip.origin, ClipOrigin::Recording);
    let here = evening.with_timezone(&chrono::Local);
    let name = clip.file_path.file_name().unwrap().to_string_lossy().into_owned();
    assert!(name.starts_with(&format!("Hades_II_{}", here.format("%Y-%m-%d_%H-%M-%S"))), "{name}");
    match save_events(&heard).as_slice() {
        [DaemonUiEvent::SaveStarted { kind: SaveKind::Recording, .. }, DaemonUiEvent::SaveEnded { clip_id: Some(_), .. }, DaemonUiEvent::ReplaySaved { notes, .. }] => {
            assert_eq!(notes, &[format!("recorded on {}", here.format("%b %d at %H:%M"))]);
        }
        other => panic!("unexpected events: {other:?}"),
    }
    assert!(!spill.exists() && AboutFootage::read_beside(&spill).is_none());
    assert!(remembered_folders(&paths.cache_dir).is_empty(), "nothing is left there");
}

#[test]
fn a_recording_without_a_note_is_dated_by_its_file() {
    let (root, _paths, _cfg) = temp_paths("no_note");
    let spill = root.join("manual_aaaa.luma");
    std::fs::write(&spill, b"x").unwrap();
    backdate(&spill);
    let about = AboutFootage::guess(&spill, 7_000_000);
    let hour_ago = Utc::now() - chrono::Duration::hours(1);
    assert!((about.time_of(7_000_000) - hour_ago).num_seconds().abs() < 60);
    assert_eq!(about.time_of(7_000_000) - about.time_of(5_000_000), chrono::Duration::seconds(2));
    assert!(about.time_of(i64::MAX) <= Utc::now(), "nothing is recorded in the future");
    let _ = std::fs::remove_dir_all(&root);
}

/// Damage in the middle used to end the clip there, and the rest was deleted with the file.
#[test]
fn everything_but_the_damaged_piece_is_saved_and_the_damaged_recording_kept() {
    // For a second that is missing in the middle the picture stands still.
    for (damaged, tag, clip_ms) in [(2, "damage_middle", 5_000), (0, "damage_first", 4_000)] {
        let (root, paths, cfg) = temp_paths(tag);
        let _cleanup = RemoveFolder(root.clone());
        let spill = root.join("manual_aaaa.luma");
        record(&spill, (0..5).map(tiny_gop));
        damage(&spill, damaged);
        let bytes = std::fs::read(&spill).unwrap();

        let contents = look(&spill);
        assert_eq!(contents.pieces.len(), 4);
        assert!(contents.damaged);
        assert!((950..1_050).contains(&contents.lost_ms), "{}", contents.lost_ms);

        let (ui, heard) = listener();
        save_waiting(&cfg, &paths, &ui);
        let clips = all_clips(&paths);
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].duration_ms, clip_ms);
        let aside = root.join(UNSAVED_RECORDINGS_DIR);
        match save_events(&heard).as_slice() {
            [DaemonUiEvent::SaveStarted { .. }, DaemonUiEvent::SaveEnded { .. }, DaemonUiEvent::ReplaySaved { notes, .. }] => {
                assert_eq!(notes[0], "1 second of it could not be read");
                let kept = format!("the damaged recording is kept in {}", aside.display());
                assert_eq!(notes[1], kept);
            }
            other => panic!("unexpected events: {other:?}"),
        }
        // Kept as it was, and nobody tries it again or asks the user to.
        assert_eq!(std::fs::read(aside.join("manual_aaaa.luma.damaged")).unwrap(), bytes);
        assert!(!spill.exists());
        assert_eq!(list_unsaved_recordings(&cfg, &paths).count, 0);
        save_waiting(&cfg, &paths, &ui);
        assert_eq!(all_clips(&paths).len(), 1);
    }
}

/// The piece that was being written when the PC went down is always cut short.
#[test]
fn a_recording_that_ends_in_the_middle_of_a_piece_is_not_called_damaged() {
    let (root, _paths, _cfg) = temp_paths("cut_short");
    let spill = root.join("manual_aaaa.luma");
    record(&spill, (0..3).map(tiny_gop));
    let bytes = std::fs::read(&spill).unwrap();
    std::fs::write(&spill, &bytes[..bytes.len() - 50]).unwrap();
    let contents = look(&spill);
    assert_eq!((contents.pieces.len(), contents.damaged, contents.lost_ms), (2, false, 0));
    assert_eq!(contents.end_us, 1_000_000 + 60 * 16_667, "the end of its last picture");
    let _ = std::fs::remove_dir_all(&root);
}

/// Progress that is counted in pieces is wrong once a saved piece is damaged.
#[test]
fn what_is_saved_is_told_by_its_place_in_the_file() {
    let (root, paths, cfg) = temp_paths("progress_place");
    let _cleanup = RemoveFolder(root.clone());
    let spill = root.join("manual_aaaa.luma");
    record(&spill, (0..5).map(tiny_gop));
    let third = look(&spill).pieces[2].offset;
    SpillProgress { pieces: 2, bytes: third }.write_beside(&spill);
    damage(&spill, 0);
    let contents = look(&spill);
    assert_eq!(SpillProgress::read_beside(&spill).among(&contents.pieces), 1);
    let (ui, _heard) = listener();
    recover_one_spill(&spill, &cfg, &paths, &ui, false);
    let clips = all_clips(&paths);
    assert_eq!(clips.len(), 1);
    assert!((2_900..3_100).contains(&clips[0].duration_ms), "{}", clips[0].duration_ms);

    // A note of an earlier version has only the number.
    std::fs::write(spill_progress_path(&spill), "3").unwrap();
    assert_eq!(SpillProgress::read_beside(&spill), SpillProgress { pieces: 3, bytes: 0 });
}

/// A drive with a stretch that it cannot read.
struct BadDrive {
    file: Cursor<Vec<u8>>,
    bad: std::ops::Range<u64>,
}

impl Read for BadDrive {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let from = self.file.position();
        if from < self.bad.end && from + buf.len() as u64 > self.bad.start {
            return Err(std::io::Error::other("bad sector"));
        }
        self.file.read(buf)
    }
}

impl Seek for BadDrive {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        self.file.seek(to)
    }
}

#[test]
fn a_spot_that_the_drive_cannot_read_costs_the_pieces_there_and_no_more() {
    let (root, _paths, _cfg) = temp_paths("bad_spot");
    let spill = root.join("manual_aaaa.luma");
    // Larger than what is skipped at once.
    let large = |id| {
        let mut piece = tiny_gop(id);
        piece.video_packets[0].data.resize(3 << 20, 0x55);
        piece
    };
    record(&spill, (0..4).map(large));
    let places: Vec<u64> =
        look(&spill).pieces.iter().map(|piece| piece.offset).collect();
    let bytes = std::fs::read(&spill).unwrap();
    let len = bytes.len() as u64;

    let middle = places[1] + 100..places[1] + 4_196;
    let mut drive = BadDrive { file: Cursor::new(bytes.clone()), bad: middle };
    let contents = look_through(&mut drive, len, &|| false);
    let found: Vec<u64> = contents.pieces.iter().map(|piece| piece.offset).collect();
    assert_eq!(found, [places[0], places[2], places[3]]);
    assert!(contents.damaged && contents.read_failure.is_none());
    assert_eq!(contents.lost_ms, 999);

    // The same spot in the last piece: nobody knows what is there. Nothing is given up yet.
    let last = places[3] + 100..places[3] + 4_196;
    let mut drive = BadDrive { file: Cursor::new(bytes.clone()), bad: last };
    let contents = look_through(&mut drive, len, &|| false);
    assert_eq!(contents.pieces.len(), 3);
    assert!(contents.read_failure.is_some());

    // Nothing more can be read from here on: that is the drive, not the recording.
    let mut drive = BadDrive { file: Cursor::new(bytes), bad: places[1] + 100..len };
    let contents = look_through(&mut drive, len, &|| false);
    assert_eq!(contents.pieces.len(), 1);
    assert!(contents.read_failure.is_some_and(|e| e.is::<SpillReadFailure>()));
    assert!(!contents.damaged);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_failed_recording_is_tried_again_when_there_is_room_or_after_a_while() {
    let now = Instant::now();
    let at = |ago: Duration, had_room, in_vain| LastTry {
        spill: PathBuf::new(),
        at: now.checked_sub(ago).unwrap_or(now),
        had_room,
        in_vain,
    };
    let (just_now, before) = (Duration::from_secs(1), SPILL_FAILURE_SPACING);
    // The drive was full or away: as soon as it has room.
    assert!(!at(before, false, false).was_long_ago(false, now));
    assert!(at(just_now, false, false).was_long_ago(true, now));
    // Something else was in the way: not every minute.
    assert!(!at(just_now, true, false).was_long_ago(true, now));
    assert!(at(before, true, false).was_long_ago(true, now));
    // It would only fail again.
    assert!(!at(before, true, true).was_long_ago(true, now));
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn what_waits_is_saved_at_the_start_and_later_when_no_game_is_on() {
    let (root, paths, cfg) = temp_paths("lookout");
    let _cleanup = RemoveFolder(root.clone());
    let clips_dir = lumaclip_core::resolve_storage_layout(&cfg.buffer.clips_dir).clips_dir;
    std::fs::create_dir_all(&clips_dir).unwrap();
    let unfinished = clips_dir.join("Game_2026-12-24_20-15-00_123_1a2b3c4d.mp4.lumaclip-tmp");
    let not_ours = clips_dir.join("holiday.mp4.tmp");
    for file in [&unfinished, &not_ours] {
        std::fs::write(file, b"half a film").unwrap();
    }
    let spill = root.join("manual_aaaa.luma");
    record(&spill, (0..2).map(tiny_gop));

    let playing = Arc::new(AtomicBool::new(true));
    let is_playing = Arc::clone(&playing);
    let (ui, _heard) = listener();
    let waiting = WaitingRecordings::start(Arc::new(RwLock::new(cfg)), paths.clone(), ui, move || {
        is_playing.load(Ordering::SeqCst)
    });
    // LumaClip has just been started, so also with a game on.
    wait_until("the recording is saved", || !spill.exists());
    assert_eq!(all_clips(&paths).len(), 1);
    assert!(!unfinished.exists(), "left over from a crash");
    assert!(not_ours.exists(), "not LumaClip's");

    // Later the drives belong to the game.
    record(&spill, (0..2).map(tiny_gop));
    waiting.look();
    thread::sleep(Duration::from_millis(300));
    assert!(spill.exists());
    playing.store(false, Ordering::SeqCst);
    waiting.look();
    wait_until("the second recording is saved", || !spill.exists());
    waiting.finish();
    assert_eq!(all_clips(&paths).len(), 2);
}
