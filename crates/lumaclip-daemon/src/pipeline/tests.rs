use super::*;
use lumaclip_core::LumaClipPaths;

#[test]
fn a_replay_spanning_a_format_change_keeps_the_newest_part() {
    // Eight GOPs; the stream changes format after GOP 3 and again after GOP 5. The
    // (fake) muxer takes GOPs up to the next change, like the real one.
    let run_end = |start: usize| if start < 3 { 3 } else if start < 5 { 5 } else { 8 };
    let mut calls = Vec::new();
    let res = mux_newest_run(
        8,
        |start| {
            calls.push(start);
            Ok((start, run_end(start) - start))
        },
        |r| r.1,
    )
    .unwrap();
    assert_eq!(calls, vec![0, 3, 5]);
    assert_eq!(res, (5, 3), "the file holds GOPs 5..8, the newest footage");

    // The usual case is one pass.
    let mut passes = 0;
    mux_newest_run(4, |_| { passes += 1; Ok(4usize) }, |n| *n).unwrap();
    assert_eq!(passes, 1);
    // A muxer that takes nothing cannot loop forever.
    mux_newest_run(4, |_| Ok(0usize), |n| *n).unwrap();
    // An error is passed on.
    assert!(mux_newest_run(4, |_| Err::<usize, _>(anyhow!("disk")), |n| *n).is_err());
}

#[test]
fn a_capture_outage_ends_the_open_gop_where_the_picture_stopped() {
    // Normal 60 fps pacing, and a short hiccup: keep going.
    assert_eq!(capture_gap_seal_end(1_000_000, 16_667, 1_016_667), None);
    assert_eq!(capture_gap_seal_end(1_000_000, 16_667, 2_500_000), None);
    // Frames resume 30 s later: the GOP ends right after its last frame.
    assert_eq!(capture_gap_seal_end(1_000_000, 16_667, 31_000_000), Some(1_016_667));
}

#[test]
fn an_unsaveable_recording_is_set_aside_after_three_separate_failures() {
    let dir = std::env::temp_dir().join(format!("lumaclip_spill_cap_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let spill = dir.join("manual_bad.luma");
    std::fs::write(&spill, b"footage").unwrap();
    write_spill_progress(&spill, 2);
    let failures = spill_failures_path(&spill);
    // Pretend the last counted failure was on an earlier occasion.
    let backdate = |path: &Path| {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(3600))
            .unwrap();
    };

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
    assert_eq!(read_spill_progress(&kept), 2);
    assert!(!spill.exists() && !failures.exists() && !spill_progress_path(&spill).exists());
    // And it is no longer picked up as a recording waiting to be saved.
    assert!(find_orphaned_manual_spills(&dir, Duration::ZERO).is_empty());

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
    remove_spill_and_progress(&ok);
    assert!(!spill_failures_path(&ok).exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn failures_caused_by_the_pc_are_told_apart_from_a_damaged_recording() {
    assert_eq!(next_failure_count(0, None), 1);
    assert_eq!(next_failure_count(1, Some(Duration::from_secs(30))), 1);
    assert_eq!(next_failure_count(1, Some(SPILL_FAILURE_SPACING)), 2);
    assert_eq!(next_failure_count(2, None), 3);

    let mux = |e: anyhow::Error| e.context(SpillSaveStage::Mux);
    let os = |code: i32| anyhow::Error::from(std::io::Error::from_raw_os_error(code));

    // The muxer rejected the data: the recording's fault.
    assert!(failure_is_the_recordings_fault(&mux(anyhow!("GOP 7 has no sequence header"))));
    let eof = std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "short record");
    assert!(failure_is_the_recordings_fault(&mux(anyhow::Error::from(eof))));

    // A file operation failed while writing the MP4: disk full, drive gone, access
    // denied, file held by a scanner, a failing device. Not the recording's fault.
    for code in [112, 3, 5, 32, 1117] {
        assert!(
            !failure_is_the_recordings_fault(&mux(os(code).context("Failed to flush MP4 to disk"))),
            "os error {code}"
        );
    }
    // After the MP4 was written (catalogue, thumbnail), whatever the message says.
    let finalize = anyhow!("database is locked").context(SpillSaveStage::Finalize);
    assert!(!failure_is_the_recordings_fault(&finalize));
    // Before muxing even started (the clips folder could not be created).
    assert!(!failure_is_the_recordings_fault(&os(3)));
    assert!(!failure_is_the_recordings_fault(&anyhow!("anything else")));

    // The stage reads naturally in the message shown to the user.
    assert_eq!(
        format!("{:#}", mux(anyhow!("bad data"))),
        "writing the clip file: bad data"
    );
}

#[test]
fn set_aside_recordings_are_found_next_to_the_cache_and_a_custom_ring_folder() {
    let (root, mut paths, mut cfg) = temp_paths("unsaved_list");
    let ring = root.join("custom-ring");
    std::fs::create_dir_all(&ring).unwrap();
    paths.cache_dir = root.join("cache");
    std::fs::create_dir_all(&paths.cache_dir).unwrap();
    cfg.buffer.ring_dir = Some(ring.clone());

    // Nothing set aside (the folders do not even exist): an empty answer, no error.
    assert_eq!(list_unsaved_recordings(&cfg, &paths), UnsavedRecordings::default());

    // One recording set aside by the real code path in each place.
    for (dir, name, bytes) in [(&paths.cache_dir, "manual_a.luma", 5usize), (&ring, "manual_b.luma", 7)] {
        let spill = dir.join(name);
        std::fs::write(&spill, vec![0u8; bytes]).unwrap();
        write_spill_progress(&spill, 1);
        set_spill_aside(&spill).unwrap();
    }
    let found = list_unsaved_recordings(&cfg, &paths);
    // The progress notes and the README are not recordings.
    assert_eq!(found.count, 2);
    assert_eq!(found.total_bytes, 12);
    assert_eq!(
        found.folders,
        vec![
            paths.cache_dir.join(UNSAVED_RECORDINGS_DIR),
            ring.join(UNSAVED_RECORDINGS_DIR)
        ]
    );

    // The ring folder being the cache folder is not counted twice.
    cfg.buffer.ring_dir = Some(paths.cache_dir.clone());
    assert_eq!(list_unsaved_recordings(&cfg, &paths).count, 1);

    // The buffer folder was changed after a recording was set aside in the old one:
    // it is still found, because that folder was remembered (once, however often).
    let old_folder = ring.join(UNSAVED_RECORDINGS_DIR);
    remember_unsaved_folder(&paths.cache_dir, &old_folder);
    remember_unsaved_folder(&paths.cache_dir, &old_folder);
    remember_unsaved_folder(&paths.cache_dir, &paths.cache_dir.join(UNSAVED_RECORDINGS_DIR));
    assert_eq!(remembered_unsaved_folders(&paths.cache_dir), vec![old_folder.clone()]);
    cfg.buffer.ring_dir = Some(root.join("new-ring"));
    let found = list_unsaved_recordings(&cfg, &paths);
    assert_eq!((found.count, found.total_bytes), (2, 12));
    assert!(found.folders.contains(&old_folder));
    // Still listed once when the old folder is configured again.
    cfg.buffer.ring_dir = Some(ring.clone());
    assert_eq!(list_unsaved_recordings(&cfg, &paths).count, 2);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_crash_while_recovering_one_recording_does_not_stop_the_others() {
    let (root, paths, cfg) = temp_paths("spill_crash");
    let first = root.join("manual_aaaa.luma");
    let second = root.join("manual_bbbb.luma");
    std::fs::write(&first, b"damaged").unwrap();
    std::fs::write(&second, b"fine").unwrap();
    let (ui_tx, ui_rx) = std::sync::mpsc::channel();
    let ui = UiNotifier::new(Some(ui_tx));

    let mut seen = Vec::new();
    recover_spills_at_startup(
        &[first.clone(), second.clone()],
        &cfg,
        &paths,
        &ui,
        |spill| {
            seen.push(spill.to_path_buf());
            if spill == first {
                panic!("muxer hit damaged data");
            }
            SpillRecovery::Saved
        },
    );
    assert_eq!(seen, vec![first.clone(), second.clone()], "the second one got its turn");
    // The crash is reported, and counted against the recording (a disk problem is not).
    match ui_rx.try_recv().unwrap() {
        DaemonUiEvent::PipelineError { message } => {
            assert!(message.contains("stopped unexpectedly"), "{message}");
            assert!(message.contains("muxer hit damaged data"), "{message}");
        }
        other => panic!("unexpected event: {other:?}"),
    }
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

#[test]
fn a_crash_while_adding_a_clip_to_the_library_is_an_error_that_leaves_no_entry() {
    let (root, paths, _cfg) = temp_paths("library_crash");
    let clip = |id: &str| ClipRecord {
        id: id.into(),
        title: "t".into(),
        game_name: "g".into(),
        game_exe: "g.exe".into(),
        file_path: root.join(format!("{id}.mp4")),
        thumbnail_path: None,
        created_at: Utc::now(),
        duration_ms: 1000,
        width: 1920,
        height: 1080,
        fps: 60,
        codec: lumaclip_core::ClipCodec::Hevc10Bit,
        is_hdr: false,
        hdr_stats: HdrLightStats::default(),
        mastering_display: None,
        file_size_bytes: 3,
        starred: false,
        tracks: Vec::new(),
        markers: Vec::new(),
        nit_timeline: Vec::new(),
        uploads: Vec::new(),
                ..Default::default()
    };
    let listed = |id: &str| {
        ClipCatalog::open(&paths.db_file).unwrap().get_clip(id).unwrap().is_some()
    };

    // The crash comes after the row was written: the row is taken out again.
    let err = add_clip_to_library(&paths.db_file, "crashed", |catalog| {
        catalog.insert_clip(&clip("crashed"))?;
        panic!("right after the insert");
    })
    .err()
    .expect("a crash is reported as an error");
    assert!(err.downcast_ref::<ClipSaveCrashed>().is_some(), "{err:#}");
    assert!(format!("{err:#}").contains("right after the insert"), "{err:#}");
    assert!(!listed("crashed"), "no entry for a clip that will be saved again");
    // As the save job hands it on, it is still a crash and is not blamed on the disk.
    let err = err.context(SpillSaveStage::Finalize);
    assert!(err.downcast_ref::<ClipSaveCrashed>().is_some());

    // A crash before anything was written, and an ordinary error: reported, no entry,
    // and only the first is a crash.
    let err = add_clip_to_library(&paths.db_file, "early", |_| panic!("before the insert"))
        .err()
        .unwrap();
    assert!(err.downcast_ref::<ClipSaveCrashed>().is_some());
    let err = add_clip_to_library(&paths.db_file, "refused", |_| Err(anyhow!("database is locked")))
        .err()
        .unwrap();
    assert!(err.downcast_ref::<ClipSaveCrashed>().is_none(), "{err:#}");
    assert!(!listed("early") && !listed("refused"));

    // Nothing goes wrong: the clip is in the library.
    add_clip_to_library(&paths.db_file, "saved", |catalog| catalog.insert_clip(&clip("saved")))
        .unwrap();
    assert!(listed("saved"));
    let _ = std::fs::remove_dir_all(&root);
}

// Windows byte-range locks are mandatory: a second handle's reads really fail.
#[cfg(windows)]
#[test]
fn a_left_over_recording_that_cannot_be_read_is_kept_and_reported() {
    let (root, paths, cfg) = temp_paths("spill_locked");
    let spill = root.join("manual_aaaa.luma");
    // Not a recording at all: once it can be read, recovery finds nothing in it and
    // removes it. While it cannot be read, that must not be concluded.
    std::fs::write(&spill, b"no footage in here").unwrap();
    let holder = std::fs::OpenOptions::new().read(true).write(true).open(&spill).unwrap();
    holder.lock().unwrap();

    let (ui_tx, ui_rx) = std::sync::mpsc::channel();
    let ui = UiNotifier::new(Some(ui_tx));
    match recover_one_spill(&spill, &cfg, &paths, &ui, true) {
        SpillRecovery::Failed { error, crashed } => {
            assert!(!crashed);
            assert!(!failure_is_the_recordings_fault(&error), "{error:#}");
            assert!(save_failure_is_environmental(&error, &spill, &cfg));
        }
        other => panic!("unexpected outcome: {other:?}"),
    }
    assert!(spill.exists(), "kept: nothing is known about what is in it");

    // The recovery pass at start says so, and counts the occasion.
    recover_spills_at_startup(&[spill.clone()], &cfg, &paths, &ui, |path| {
        recover_one_spill(path, &cfg, &paths, &ui, true)
    });
    match ui_rx.try_recv().unwrap() {
        DaemonUiEvent::PipelineError { message } => {
            assert!(message.contains("could not be recovered yet"), "{message}");
            assert!(message.contains("reading the recording"), "{message}");
        }
        other => panic!("unexpected event: {other:?}"),
    }
    assert!(spill.exists());
    // One occasion on which it could not be read. After three it is set aside (kept)
    // rather than reported at every start for ever.
    assert_eq!(std::fs::read_to_string(spill_failures_path(&spill)).unwrap(), "1");

    holder.unlock().unwrap();
    drop(holder);
    assert!(matches!(
        recover_one_spill(&spill, &cfg, &paths, &ui, true),
        SpillRecovery::Discarded
    ));
    assert!(!spill.exists(), "readable now, and there really is nothing in it");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn what_comes_before_an_unreadable_stretch_is_saved_and_the_recording_kept() {
    let (root, _paths, _cfg) = temp_paths("spill_badpart");
    let spill = root.join("manual_aaaa.luma");
    std::fs::write(&spill, b"stands in for a recording").unwrap();
    let (ui_tx, ui_rx) = std::sync::mpsc::channel();
    let ui = UiNotifier::new(Some(ui_tx));
    let unreadable_after = |readable: usize| {
        Ok(SpillScan {
            readable,
            read_failure: Some(
                anyhow::Error::new(std::io::Error::other("bad sector")).context(SpillReadFailure),
            ),
        })
    };
    let readable_to = |readable: usize| {
        Ok(SpillScan {
            readable,
            read_failure: None,
        })
    };
    let saved_clip = || Ok(("clip".to_string(), root.join("clip.mp4"), 1_000u64));
    let saves = std::cell::RefCell::new(Vec::new());
    let save = |gop_count: usize| {
        saves.borrow_mut().push(gop_count);
        saved_clip()
    };
    let expect_read_failure = |outcome: SpillRecovery| match outcome {
        SpillRecovery::Failed { error, crashed } => {
            assert!(!crashed);
            assert!(error.downcast_ref::<SpillReadFailure>().is_some(), "{error:#}");
            format!("{error:#}")
        }
        other => panic!("unexpected outcome: {other:?}"),
    };

    // Two parts can be read, then the disk gives up: those two are saved, the file
    // stays, and the note says how far the saved part goes.
    let text = expect_read_failure(recover_scanned_spill(&spill, unreadable_after(2), &ui, true, save));
    assert!(text.contains("the part before the unreadable stretch was saved as a clip"), "{text}");
    assert_eq!(*saves.borrow(), vec![2]);
    assert_eq!(read_spill_progress(&spill), 2);
    assert!(spill.exists());
    assert!(matches!(ui_rx.try_recv().unwrap(), DaemonUiEvent::ReplaySaved { .. }));

    // The next start finds the same: nothing is saved twice, nothing is deleted.
    let text = expect_read_failure(recover_scanned_spill(&spill, unreadable_after(2), &ui, true, save));
    assert!(!text.contains("was saved as a clip"), "{text}");
    assert_eq!(*saves.borrow(), vec![2]);
    assert!(spill.exists() && ui_rx.try_recv().is_err());

    // Even when nothing at all precedes the unreadable stretch, the file is not
    // discarded as empty.
    let fresh = root.join("manual_bbbb.luma");
    std::fs::write(&fresh, b"x").unwrap();
    expect_read_failure(recover_scanned_spill(&fresh, unreadable_after(0), &ui, true, save));
    assert!(fresh.exists());
    assert_eq!(*saves.borrow(), vec![2]);

    // The readable part fails to save: the read failure is still what is reported.
    expect_read_failure(recover_scanned_spill(&fresh, unreadable_after(3), &ui, true, |_| {
        Err(anyhow!("clips drive is full"))
    }));
    assert!(fresh.exists());
    assert_eq!(read_spill_progress(&fresh), 0);

    // Later the whole file can be read: the rest is saved (the save job continues
    // after the progress note) and the recording is done with.
    assert!(matches!(
        recover_scanned_spill(&spill, readable_to(5), &ui, true, save),
        SpillRecovery::Saved
    ));
    assert_eq!(*saves.borrow(), vec![2, 5]);
    assert!(!spill.exists() && !spill_progress_path(&spill).exists());

    // A set-aside recording (`false`) whose every readable part is saved is done with
    // too; one with fewer readable parts than were saved from it is kept.
    let aside = root.join("manual_cccc.luma");
    std::fs::write(&aside, b"x").unwrap();
    write_spill_progress(&aside, 4);
    match recover_scanned_spill(&aside, readable_to(3), &ui, false, save) {
        SpillRecovery::Failed { error, .. } => {
            assert!(format!("{error:#}").contains("fewer parts"), "{error:#}");
            assert!(failure_is_the_recordings_fault(&error));
        }
        other => panic!("unexpected outcome: {other:?}"),
    }
    assert!(aside.exists());
    assert!(matches!(
        recover_scanned_spill(&aside, readable_to(4), &ui, false, save),
        SpillRecovery::Discarded
    ));
    assert!(!aside.exists() && !spill_progress_path(&aside).exists());
    assert_eq!(*saves.borrow(), vec![2, 5], "neither was saved again");

    // The file cannot even be opened: kept, and it is a read failure too.
    expect_read_failure(recover_scanned_spill(
        &fresh,
        Err(anyhow::Error::new(std::io::Error::other("sharing violation"))),
        &ui,
        true,
        save,
    ));
    assert!(fresh.exists());
    let _ = std::fs::remove_dir_all(&root);
}

/// Another program holds the file without allowing it to be deleted.
#[cfg(windows)]
#[test]
fn a_saved_recording_that_cannot_be_removed_keeps_its_notes_and_is_not_saved_again() {
    use std::os::windows::fs::OpenOptionsExt;
    let (root, _paths, _cfg) = temp_paths("spill_undeletable");
    let spill = root.join("manual_aaaa.luma");
    std::fs::write(&spill, b"stands in for a recording").unwrap();
    let (ui_tx, _ui_rx) = std::sync::mpsc::channel();
    let ui = UiNotifier::new(Some(ui_tx));
    let saves = std::cell::Cell::new(0);
    // What the real save job does: save, and note that all three parts are saved.
    let save = |gop_count: usize| {
        saves.set(saves.get() + 1);
        write_spill_progress(&spill, gop_count);
        Ok(("clip".to_string(), root.join("clip.mp4"), 1_000u64))
    };
    let whole = || {
        Ok(SpillScan {
            readable: 3,
            read_failure: None,
        })
    };

    const FILE_SHARE_READ: u32 = 1; // no FILE_SHARE_DELETE
    let holder = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&spill)
        .unwrap();
    assert!(matches!(
        recover_scanned_spill(&spill, whole(), &ui, true, save),
        SpillRecovery::Saved
    ));
    assert!(spill.exists(), "could not be removed while it is held");
    assert_eq!(read_spill_progress(&spill), 3, "so the note that it is saved stays");

    // The next start: nothing left to save, and now it can be removed.
    drop(holder);
    assert!(matches!(
        recover_scanned_spill(&spill, whole(), &ui, true, save),
        SpillRecovery::Discarded
    ));
    assert_eq!(saves.get(), 1, "saved once");
    assert!(!spill.exists() && !spill_progress_path(&spill).exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_recording_that_stays_unreadable_is_set_aside_with_its_saved_part_named() {
    let (root, paths, cfg) = temp_paths("spill_unreadable_cap");
    let spill = root.join("manual_aaaa.luma");
    std::fs::write(&spill, b"stands in for a recording").unwrap();
    write_spill_progress(&spill, 2); // its readable part was saved on an earlier start
    let (ui_tx, ui_rx) = std::sync::mpsc::channel();
    let ui = UiNotifier::new(Some(ui_tx));
    let unreadable = || SpillRecovery::Failed {
        error: anyhow::Error::new(std::io::Error::other("bad sector"))
            .context(SpillReadFailure)
            .context(SpillSaveStage::Read),
        crashed: false,
    };
    let backdate = |path: &Path| {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(3600))
            .unwrap();
    };
    let message = || match ui_rx.try_recv().unwrap() {
        DaemonUiEvent::PipelineError { message } => message,
        other => panic!("unexpected event: {other:?}"),
    };

    note_unsaved_tried_by(&paths.cache_dir, APP_VERSION);
    for occasion in 1..MAX_SPILL_RECOVERY_ATTEMPTS {
        recover_spills_at_startup(&[spill.clone()], &cfg, &paths, &ui, |_| unreadable());
        assert!(message().contains("could not be recovered yet"));
        assert_eq!(
            std::fs::read_to_string(spill_failures_path(&spill)).unwrap(),
            occasion.to_string()
        );
        backdate(&spill_failures_path(&spill));
    }
    recover_spills_at_startup(&[spill.clone()], &cfg, &paths, &ui, |_| unreadable());
    let kept = root.join(UNSAVED_RECORDINGS_DIR).join("manual_aaaa.luma");
    assert!(kept.exists() && !spill.exists(), "set aside, not deleted");
    assert_eq!(read_spill_progress(&kept), 2, "a later try continues after the saved part");
    assert_eq!(
        unsaved_tried_by(&paths.cache_dir),
        None,
        "this version is no longer done: later starts try the unreadable one again"
    );
    let text = message();
    assert!(text.contains("Only part of an earlier recording could be saved"), "{text}");
    assert!(text.contains("kept, not deleted"), "{text}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_new_version_tries_the_set_aside_recordings_once() {
    let (root, paths, cfg) = temp_paths("retry_version");
    let ui = || UiNotifier::new(None);
    let try_as = |version: &'static str| {
        retry_unsaved_after_update(cfg.clone(), paths.clone(), ui(), version)
            .map(|worker| worker.join().unwrap())
            .is_some()
    };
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

    // A try that fails for a reason outside the recording does not use up the
    // version's turn: here the file cannot be read (Windows: locked by another handle).
    #[cfg(windows)]
    {
        let note = paths.cache_dir.join(UNSAVED_TRIED_BY_FILE);
        // Pretend the last try was on an earlier occasion.
        let backdate = || {
            std::fs::File::options()
                .write(true)
                .open(&note)
                .unwrap()
                .set_modified(std::time::SystemTime::now() - Duration::from_secs(3600))
                .unwrap();
        };
        let holder = std::fs::OpenOptions::new().read(true).write(true).open(&kept).unwrap();
        holder.lock().unwrap();
        assert!(try_as("1.2.0"));
        assert_eq!(unsaved_tried_by(&paths.cache_dir), None, "1.2.0 is not done");
        assert!(matches!(
            unsaved_postponed_tries(&paths.cache_dir, "1.2.0"),
            Some((1, Some(_)))
        ));
        // Not again within minutes (the recorder can restart several times a minute)...
        assert!(!try_as("1.2.0"));
        // ...but on a later occasion, and then it can be read: a fair try, done.
        backdate();
        holder.unlock().unwrap();
        assert!(try_as("1.2.0"));
        assert_eq!(unsaved_tried_by(&paths.cache_dir).as_deref(), Some("1.2.0"));
        assert!(!try_as("1.2.0"));

        // A file that never becomes readable does not make every start try for ever.
        holder.lock().unwrap();
        for tries in 1..MAX_POSTPONED_UNSAVED_RETRIES {
            assert!(try_as("1.3.0"));
            assert!(matches!(
                unsaved_postponed_tries(&paths.cache_dir, "1.3.0"),
                Some((n, _)) if n == tries
            ));
            backdate();
        }
        assert!(try_as("1.3.0"));
        assert_eq!(unsaved_tried_by(&paths.cache_dir).as_deref(), Some("1.3.0"));
        backdate();
        assert!(!try_as("1.3.0"));
        holder.unlock().unwrap();
        drop(holder);
        assert!(kept.exists(), "never deleted along the way");
    }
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
    assert_eq!(list_unsaved_recordings(&cfg, &paths).count, 3);

    // One saves, one fails again, one crashes the saver: all three are attempted, the
    // failures stay where they are and are not counted towards anything.
    let outcome = retry_unsaved_recordings_with(&cfg, &paths, |spill| {
        if spill == kept_cache {
            remove_spill_and_progress(spill);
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

    // The real saver on files it cannot read anything from (damaged, or a read error):
    // a set-aside recording is never deleted for that. The same file as a fresh
    // left-over, which never held more, is.
    let (ui_tx, _ui_rx) = std::sync::mpsc::channel();
    let ui = UiNotifier::new(Some(ui_tx));
    let outcome = retry_unsaved_recordings(&cfg, &paths, &ui);
    assert_eq!((outcome.saved, outcome.failed, outcome.discarded), (0, 2, 0));
    assert!(outcome.last_error.as_deref().unwrap().contains("no readable footage"));
    assert!(kept_ring.exists() && kept_crashing.exists(), "kept, as the user was told");
    assert_eq!(list_unsaved_recordings(&cfg, &paths).count, 2);

    // One that is being saved by another worker is left to it.
    let claim = SpillSaveClaim::try_claim(&kept_ring).unwrap();
    let outcome = retry_unsaved_recordings_with(&cfg, &paths, |_| SpillRecovery::Saved);
    assert_eq!((outcome.saved, outcome.failed), (1, 1));
    drop(claim);

    let fresh = root.join("manual_dddd.luma");
    std::fs::write(&fresh, b"recording").unwrap();
    assert!(matches!(
        recover_one_spill(&fresh, &cfg, &paths, &ui, true),
        SpillRecovery::Discarded
    ));
    assert!(!fresh.exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn spill_save_progress_survives_a_failed_later_part() {
    let dir = std::env::temp_dir().join(format!("lumaclip_spill_prog_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let spill = dir.join("manual_abc.luma");
    std::fs::write(&spill, b"x").unwrap();

    assert_eq!(read_spill_progress(&spill), 0, "no note: nothing saved yet");
    write_spill_progress(&spill, 7);
    assert_eq!(read_spill_progress(&spill), 7);
    // The note must not look like a recording to the orphan scan.
    assert!(find_orphaned_manual_spills(&dir, Duration::ZERO)
        .iter()
        .all(|p| p == &spill));

    remove_spill_and_progress(&spill);
    assert!(!spill.exists() && !spill_progress_path(&spill).exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn recorder_handle_respects_replay_enabled_false_with_zero_threads() {
    let root = std::env::temp_dir().join(format!("lumaclip_w4_2_test_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let clips = root.join("Clips");
    std::fs::create_dir_all(&clips).unwrap();
    let paths = LumaClipPaths {
        config_dir: root.clone(),
        data_dir: root.clone(),
        cache_dir: root.clone(),
        default_clips_dir: clips.clone(),
        config_file: root.join("config.toml"),
        db_file: root.join("clips.db"),
        ring_file: root.join("ring.luma"),
        thumbnails_dir: root.join("thumbs"),
        previews_dir: root.join("previews"),
    };

    let mut cfg = AppConfig::default_with_clips_dir(clips);
    cfg.replay_enabled = false;

    let (tx, _rx) = std::sync::mpsc::channel();
    let rec = RecorderHandle::start(paths, cfg, Some(tx)).expect("start with replay_enabled=false");
    let tel = rec.telemetry_snapshot();
    assert_eq!(tel.state, RecorderState::Off);
    assert!(!tel.replay_enabled);
    assert_eq!(tel.width, 0);
    assert_eq!(tel.height, 0);
    assert_eq!(tel.buffered_secs, 0);

    let err = rec.save_replay_blocking(Some(5)).unwrap_err();
    assert!(err.to_string().contains("OFF"));
    assert!(rec.drop_marker(None).is_err());
    assert!(rec.toggle_manual_record().is_err());
    assert!(rec.set_paused(true).is_err());

    rec.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn game_only_standby_default_and_capture_test_clip_roundtrip() {
    let root = std::env::temp_dir().join(format!("lumaclip_w5_3_test_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let clips = root.join("Clips");
    std::fs::create_dir_all(&clips).unwrap();
    let paths = LumaClipPaths {
        config_dir: root.clone(),
        data_dir: root.clone(),
        cache_dir: root.clone(),
        default_clips_dir: clips.clone(),
        config_file: root.join("config.toml"),
        db_file: root.join("clips.db"),
        ring_file: root.join("ring.luma"),
        thumbnails_dir: root.join("thumbs"),
        previews_dir: root.join("previews"),
    };

    let mut cfg = AppConfig::default_with_clips_dir(clips);
    assert!(!cfg.video.allow_desktop_recording);
    assert_eq!(DaemonTelemetry::default().audio_peak_db, -96.0);

    cfg.buffer.storage_mode = RingStorageMode::RamOnly;
    cfg.buffer.replay_duration_secs = 5;

    // Verify PipelineCommand::CaptureTestClip & RecorderHandle::capture_test_clip_blocking
    // compile cleanly and behave as expected.
    let _capture_fn: fn(&RecorderHandle, u32) -> Result<(String, String)> =
        RecorderHandle::capture_test_clip_blocking;
    let (cmd_tx, cmd_rx) = bounded::<PipelineCommand>(2);
    let (reply_tx, _reply_rx) = bounded::<Result<(String, PathBuf)>>(1);
    cmd_tx
        .send(PipelineCommand::CaptureTestClip {
            secs: 3,
            reply: reply_tx,
        })
        .unwrap();
    assert!(matches!(
        cmd_rx.try_recv().unwrap(),
        PipelineCommand::CaptureTestClip { secs: 3, .. }
    ));

    // Without an NVIDIA GPU the pipeline thread cannot start; it now reports that honestly
    // (recorder OFF) instead of pretending to be armed, so the live part is skipped there.
    if GpuDeviceContext::create_nvidia().is_err() {
        eprintln!("skipping live standby roundtrip: no NVIDIA GPU in this session");
        let _ = std::fs::remove_dir_all(&root);
        return;
    }

    let rec = RecorderHandle::start(paths, cfg.clone(), None).expect("start in standby");
    std::thread::sleep(Duration::from_millis(350));
    let tel = rec.telemetry_snapshot();
    assert!(tel.replay_enabled);
    if tel.active_game.is_none() {
        assert_eq!(tel.state, RecorderState::Idle);
        assert_eq!(tel.width, 0);
        assert_eq!(tel.height, 0);
        assert!(tel.active_audio_tracks.is_empty());
        assert_eq!(tel.audio_peak_db, -96.0);
    }

    // Probe whether DXGI desktop duplication is accessible in this session (sandboxed or
    // locked sessions return E_ACCESSDENIED 0x80070005). When accessible, run the full
    // live CaptureTestClip -> Standby roundtrip.
    let can_capture_desktop = GpuDeviceContext::create_nvidia()
        .and_then(|g| DxgiOutputCapturer::new(g, cfg.video.monitor_index, cfg.video.capture_cursor))
        .is_ok();
    if can_capture_desktop {
        let (clip_id, path_str) = rec
            .capture_test_clip_blocking(1)
            .expect("capture_test_clip_blocking(1)");
        assert!(!clip_id.is_empty());
        assert!(
            Path::new(&path_str).is_file(),
            "expected test clip at {path_str}"
        );

        std::thread::sleep(Duration::from_millis(350));
        let after_tel = rec.telemetry_snapshot();
        if after_tel.active_game.is_none() {
            assert_eq!(after_tel.state, RecorderState::Idle);
            assert_eq!(after_tel.width, 0);
            assert_eq!(after_tel.height, 0);
            assert!(after_tel.active_audio_tracks.is_empty());
            assert_eq!(after_tel.audio_peak_db, -96.0);
        }
    }

    rec.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn manual_record_blocked_in_game_only_standby_and_finalize_cleans_up() {
    assert!(!can_start_manual_recording(false, false));
    assert!(can_start_manual_recording(true, false));
    assert!(can_start_manual_recording(false, true));
    assert!(can_start_manual_recording(true, true));

    let root = std::env::temp_dir().join(format!("lumaclip_w5_manual_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let clips = root.join("Clips");
    std::fs::create_dir_all(&clips).unwrap();
    let paths = LumaClipPaths {
        config_dir: root.clone(),
        data_dir: root.clone(),
        cache_dir: root.clone(),
        default_clips_dir: clips.clone(),
        config_file: root.join("config.toml"),
        db_file: root.join("clips.db"),
        ring_file: root.join("ring.luma"),
        thumbnails_dir: root.join("thumbs"),
        previews_dir: root.join("previews"),
    };

    let mut cfg = AppConfig::default_with_clips_dir(clips);
    cfg.buffer.storage_mode = RingStorageMode::RamOnly;

    // Verify finalize_manual_recording resets flag, emits ManualRecordToggled(false),
    // and removes an empty spill file cleanly.
    let spill_path = root.join("manual_test.luma");
    let spill = GopSpillFile::create(&spill_path).unwrap();
    let (ui_tx, ui_rx) = std::sync::mpsc::channel();
    let ui_notifier = UiNotifier::new(Some(ui_tx));
    let mut gop_counter = 0u64;
    let (gop_tx, _gop_rx) = bounded::<GopChunk>(8);
    let dropped_gops = Arc::new(AtomicU64::new(0));
    let mut manual_recording = true;
    let mut manual_spill = Some(spill);
    let mut save_workers = Vec::new();
    finalize_manual_recording(
        None,
        &mut gop_counter,
        &gop_tx,
        &dropped_gops,
        &cfg,
        &paths,
        &mut manual_recording,
        &mut manual_spill,
        "Elden Ring".into(),
        "eldenring.exe".into(),
        &ui_notifier,
        &mut save_workers,
        true,
    );
    assert!(!manual_recording);
    assert!(manual_spill.is_none());
    assert!(!spill_path.exists());
    assert!(matches!(
        ui_rx.try_recv().unwrap(),
        DaemonUiEvent::ManualRecordToggled { recording: false }
    ));

    // Verify ToggleManualRecord while in Game-Only Standby emits PipelineError and stays Idle
    // (needs a running pipeline thread, i.e. an NVIDIA GPU).
    if GpuDeviceContext::create_nvidia().is_err() {
        eprintln!("skipping live standby check: no NVIDIA GPU in this session");
        let _ = std::fs::remove_dir_all(&root);
        return;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let rec = RecorderHandle::start(paths, cfg, Some(tx)).expect("start in standby");
    std::thread::sleep(Duration::from_millis(350));
    if rec.telemetry_snapshot().active_game.is_none() {
        rec.toggle_manual_record().unwrap();
        let ev = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("expected PipelineError when toggling manual record in standby");
        match ev {
            DaemonUiEvent::PipelineError { message } => {
                assert!(message.contains("No active game detected"));
            }
            other => panic!("unexpected event: {other:?}"),
        }
        std::thread::sleep(Duration::from_millis(200));
        let tel = rec.telemetry_snapshot();
        assert_eq!(tel.state, RecorderState::Idle);
        assert_eq!(tel.width, 0);
        assert_eq!(tel.height, 0);
        let has_manual_spill = std::fs::read_dir(&root)
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| e.file_name().to_string_lossy().starts_with("manual_"));
        assert!(!has_manual_spill, "no spill file should be created in standby");
    }

    rec.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

fn temp_paths(tag: &str) -> (PathBuf, LumaClipPaths, AppConfig) {
    let root = std::env::temp_dir().join(format!("lumaclip_{tag}_{}", Uuid::new_v4()));
    let clips = root.join("Clips");
    std::fs::create_dir_all(&clips).unwrap();
    let paths = LumaClipPaths {
        config_dir: root.clone(),
        data_dir: root.clone(),
        cache_dir: root.clone(),
        default_clips_dir: clips.clone(),
        config_file: root.join("config.toml"),
        db_file: root.join("clips.db"),
        ring_file: root.join("ring.luma"),
        thumbnails_dir: root.join("thumbs"),
        previews_dir: root.join("previews"),
    };
    let cfg = AppConfig::default_with_clips_dir(clips);
    (root, paths, cfg)
}

/// Regression (live GPU test, skipped where desktop capture is unavailable): Save Replay
/// only saw GOPs that had already been flushed, so the 0-3 s right before the hotkey - the
/// moment the user is trying to keep - was missing. Saving 1.5 s after capture starts, before
/// the first 3 s GOP boundary, used to fail with "buffer is still filling".
#[test]
fn save_replay_includes_the_in_progress_gop() {
    let (root, paths, mut cfg) = temp_paths("save_flush");
    cfg.buffer.storage_mode = RingStorageMode::RamOnly;
    cfg.buffer.replay_duration_secs = 30;
    cfg.video.allow_desktop_recording = true;

    let can_capture_desktop = GpuDeviceContext::create_nvidia()
        .and_then(|g| DxgiOutputCapturer::new(g, cfg.video.monitor_index, cfg.video.capture_cursor))
        .is_ok();
    if !can_capture_desktop {
        eprintln!("skipping: NVIDIA desktop capture is not available in this session");
        let _ = std::fs::remove_dir_all(&root);
        return;
    }

    let db_file = paths.db_file.clone();
    let rec = RecorderHandle::start(paths, cfg, None).expect("start recorder");
    let deadline = Instant::now() + Duration::from_secs(15);
    while rec.telemetry_snapshot().state != RecorderState::Buffering {
        assert!(Instant::now() < deadline, "capture never started");
        thread::sleep(Duration::from_millis(25));
    }
    thread::sleep(Duration::from_millis(1500));

    let (clip_id, path_str) = rec
        .save_replay_blocking(Some(30))
        .expect("save must include the partial GOP instead of reporting an empty buffer");
    assert!(Path::new(&path_str).is_file());
    let clip = ClipCatalog::open(&db_file)
        .unwrap()
        .get_clip(&clip_id)
        .unwrap()
        .expect("clip in catalog");
    assert!(
        (700..3_000).contains(&clip.duration_ms),
        "expected ~1.5 s of footage from the in-progress GOP, got {} ms",
        clip.duration_ms
    );

    // Capture keeps running after the flush and a second save still works.
    thread::sleep(Duration::from_millis(700));
    assert!(rec.save_replay_blocking(Some(30)).is_ok());

    rec.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

/// Live GPU test (skipped where desktop capture is unavailable): a screenshot of what is
/// being captured lands in the Screenshots folder and the library, is refused while
/// capture is paused, and leaves the recording running.
#[test]
fn a_screenshot_is_taken_from_the_live_capture() {
    let (root, paths, mut cfg) = temp_paths("live_shot");
    cfg.buffer.storage_mode = RingStorageMode::RamOnly;
    cfg.video.allow_desktop_recording = true;

    let can_capture_desktop = GpuDeviceContext::create_nvidia()
        .and_then(|g| DxgiOutputCapturer::new(g, cfg.video.monitor_index, cfg.video.capture_cursor))
        .is_ok();
    if !can_capture_desktop {
        eprintln!("skipping: NVIDIA desktop capture is not available in this session");
        let _ = std::fs::remove_dir_all(&root);
        return;
    }

    // The pictures are of this machine's real screen (and so are their thumbnails and
    // the clip saved below): whatever happens in this test, they must not outlive it.
    // Declared before the recorder, so it runs after the recorder is gone.
    struct RemoveFolder(PathBuf);
    impl Drop for RemoveFolder {
        fn drop(&mut self) {
            // A thumbnail still in the making keeps the folder for a moment.
            let deadline = Instant::now() + Duration::from_secs(15);
            while self.0.exists() && Instant::now() < deadline {
                if std::fs::remove_dir_all(&self.0).is_err() {
                    thread::sleep(Duration::from_millis(100));
                }
            }
            if self.0.exists() && !thread::panicking() {
                panic!("could not remove the test's captures in {}", self.0.display());
            }
        }
    }
    let _cleanup = RemoveFolder(root.clone());

    let db_file = paths.db_file.clone();
    let shots_dir = lumaclip_core::resolve_storage_layout(&cfg.buffer.clips_dir).screenshots_dir;
    let rec = RecorderHandle::start(paths, cfg, None).expect("start recorder");
    let deadline = Instant::now() + Duration::from_secs(15);
    while rec.telemetry_snapshot().state != RecorderState::Buffering {
        assert!(Instant::now() < deadline, "capture never started");
        thread::sleep(Duration::from_millis(25));
    }
    thread::sleep(Duration::from_millis(300));

    let (id, path_str) = rec.take_screenshot_blocking().expect("screenshot");
    let png = Path::new(&path_str);
    assert_eq!(png.parent().unwrap(), shots_dir);
    let bytes = std::fs::read(png).expect("PNG on disk");
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
    let shot = ClipCatalog::open(&db_file)
        .unwrap()
        .get_screenshot(&id)
        .unwrap()
        .expect("screenshot in the library");
    // The frame as captured: at least as large as the video made from it.
    let tel = rec.telemetry_snapshot();
    assert!(shot.width >= tel.width && shot.height >= tel.height, "{shot:?} vs {}x{}", tel.width, tel.height);
    assert!(shot.width >= 128 && shot.height >= 128);
    assert_eq!(shot.is_hdr, shot.hdr_original_path.is_some());
    if let Some(original) = &shot.hdr_original_path {
        assert!(original.is_file());
    }

    // Paused: nothing may be captured, so nothing is.
    rec.set_paused(true).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while rec.telemetry_snapshot().state != RecorderState::Paused {
        assert!(Instant::now() < deadline, "never paused");
        thread::sleep(Duration::from_millis(25));
    }
    let err = rec.take_screenshot_blocking().unwrap_err();
    assert!(format!("{err:#}").contains("paused"), "{err:#}");
    rec.set_paused(false).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while rec.telemetry_snapshot().state != RecorderState::Buffering {
        assert!(Instant::now() < deadline, "never resumed");
        thread::sleep(Duration::from_millis(25));
    }

    // A second one works, and the recording went on through both.
    let (id2, _) = rec.take_screenshot_blocking().expect("second screenshot");
    assert_ne!(id, id2);
    assert_eq!(ClipCatalog::open(&db_file).unwrap().list_screenshots().unwrap().len(), 2);
    thread::sleep(Duration::from_millis(1200));
    assert!(rec.save_replay_blocking(Some(30)).is_ok(), "recording still runs");

    rec.shutdown();
    drop(rec);
    drop(_cleanup);
    assert!(!root.exists() && !png.exists());
}

/// Regression: a pipeline thread that died on its own stayed registered, so re-enabling
/// Instant Replay was a no-op and commands went into a closed channel.
#[test]
fn dead_pipeline_thread_is_reaped_and_live_one_is_left_alone() {
    let mut none: Option<PipelineRuntime> = None;
    assert!(!reap_dead_pipeline(&mut none));

    let (cmd_tx, _cmd_rx) = bounded(1);
    let worker = thread::spawn(|| {});
    while !worker.is_finished() {
        thread::sleep(Duration::from_millis(1));
    }
    let mut dead = Some(PipelineRuntime {
        cmd_tx,
        stop_flag: Arc::new(AtomicBool::new(false)),
        worker,
    });
    assert!(reap_dead_pipeline(&mut dead));
    assert!(dead.is_none());

    let (cmd_tx, _cmd_rx) = bounded(1);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_c = Arc::clone(&stop);
    let worker = thread::spawn(move || {
        while !stop_c.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(2));
        }
    });
    let mut live = Some(PipelineRuntime {
        cmd_tx,
        stop_flag: Arc::clone(&stop),
        worker,
    });
    assert!(!reap_dead_pipeline(&mut live));
    assert!(live.is_some());
    stop.store(true, Ordering::Relaxed);
    let _ = live.take().unwrap().worker.join();
}

#[test]
fn mark_pipeline_dead_reports_an_unarmed_recorder() {
    let tel = RwLock::new(DaemonTelemetry {
        state: RecorderState::Buffering,
        replay_enabled: true,
        active_game: Some("Elden Ring".into()),
        width: 3840,
        height: 2160,
        buffered_secs: 42,
        ..Default::default()
    });
    mark_pipeline_dead(&tel);
    let t = tel.read();
    assert_eq!(t.state, RecorderState::Off);
    assert!(!t.replay_enabled);
    assert_eq!(t.active_game, None);
    assert_eq!((t.width, t.height, t.buffered_secs), (0, 0, 0));
}

/// Regression: the spill file is the only copy of a manual recording and used to be deleted
/// before the mux result was even looked at.
#[test]
fn failed_manual_save_keeps_the_spill_file() {
    let (root, paths, cfg) = temp_paths("spill_keep");
    let spill_path = root.join("manual_failed.luma");
    std::fs::write(&spill_path, b"LGOP but definitely not a valid record").unwrap();

    let (ui_tx, ui_rx) = std::sync::mpsc::channel();
    let handle = spawn_manual_save_job(
        spill_path.clone(),
        2,
        "Elden Ring".into(),
        "eldenring.exe".into(),
        cfg,
        paths,
        UiNotifier::new(Some(ui_tx)),
    )
    .expect("spawn save job");
    handle.join().unwrap();

    assert!(spill_path.exists(), "failed save must not delete the recording");
    // The save was announced, then called off, then explained.
    let save_id = match ui_rx.try_recv().unwrap() {
        DaemonUiEvent::SaveStarted { save_id, kind, game_name } => {
            assert_eq!(kind, SaveKind::Recording);
            assert_eq!(game_name, "Elden Ring");
            save_id
        }
        other => panic!("unexpected event: {other:?}"),
    };
    match ui_rx.try_recv().unwrap() {
        DaemonUiEvent::SaveEnded { save_id: ended, clip_id } => {
            assert_eq!(ended, save_id);
            assert_eq!(clip_id, None);
        }
        other => panic!("unexpected event: {other:?}"),
    }
    match ui_rx.try_recv().unwrap() {
        DaemonUiEvent::PipelineError { message } => {
            assert!(message.contains("footage was kept"), "{message}");
        }
        other => panic!("unexpected event: {other:?}"),
    }
    assert!(ui_rx.try_recv().is_err());
    let _ = std::fs::remove_dir_all(&root);
}

/// One second of footage the muxer accepts (HEVC, one audio track).
fn tiny_gop(id: u64) -> GopChunk {
    let start = id as i64 * 1_000_000;
    GopChunk {
        gop_id: id,
        start_pts_us: start,
        end_pts_us: start + 1_000_000,
        width: 1920,
        height: 1080,
        fps: 60,
        codec: lumaclip_core::VideoCodec::Hevc10Bit,
        color_epoch: ColorSpaceEpoch::SdrRec709,
        hdr_stats: HdrLightStats::default(),
        // VPS, SPS, PPS.
        sequence_header: vec![
            0, 0, 0, 1, 0x40, 0x01, 0x0C, 0, 0, 0, 1, 0x42, 0x01, 0x01, 0, 0, 0, 1, 0x44, 0x01, 0xC1,
        ],
        video_packets: (0..60i64)
            .map(|f| StoredVideoPacket {
                data: vec![0, 0, 0, 1, 0x02, 0x01, 0x55, f as u8 | 1],
                pts_us: start + f * 16_667,
                duration_us: 16_667,
                is_keyframe: f == 0,
            })
            .collect(),
        audio_packets: (0..46i64)
            .map(|a| StoredAudioPacket {
                track_index: 0,
                track_name: "Game".into(),
                data: vec![0x21, 0x10, a as u8],
                pts_us: start + a * 21_333,
                duration_us: 21_333,
            })
            .collect(),
        markers: Vec::new(),
    }
}

/// The events a save sent, without the thumbnail's (it comes whenever FFmpeg is done,
/// or not at all where there is no FFmpeg).
fn save_events(rx: &std::sync::mpsc::Receiver<DaemonUiEvent>) -> Vec<DaemonUiEvent> {
    rx.try_iter()
        .filter(|ev| !matches!(ev, DaemonUiEvent::ThumbnailReady { .. }))
        .collect()
}

#[test]
fn a_save_ticket_says_started_and_ended_once_each_whatever_happens() {
    let (ui_tx, ui_rx) = std::sync::mpsc::channel();
    let ui = UiNotifier::new(Some(ui_tx));
    // Any copy of the notifier knows about the save: the recorder thread makes the
    // ticket, and the telemetry is read through another copy.
    let other_copy = ui.clone();

    // A save that works.
    let ticket = ui.begin_save(SaveKind::Replay, "Elden Ring");
    let id = match ui_rx.try_recv().unwrap() {
        DaemonUiEvent::SaveStarted { save_id, kind, game_name } => {
            assert_eq!((kind, game_name.as_str()), (SaveKind::Replay, "Elden Ring"));
            save_id
        }
        other => panic!("unexpected event: {other:?}"),
    };
    assert!(ui_rx.try_recv().is_err(), "nothing more until the save is over");
    assert_eq!(
        other_copy.saves_in_progress(),
        vec![SaveInProgress {
            save_id: id.clone(),
            kind: SaveKind::Replay,
            game_name: "Elden Ring".into(),
        }]
    );
    ticket.saved("clip-1");
    match ui_rx.try_recv().unwrap() {
        DaemonUiEvent::SaveEnded { save_id, clip_id } => {
            assert_eq!(save_id, id);
            assert_eq!(clip_id.as_deref(), Some("clip-1"));
        }
        other => panic!("unexpected event: {other:?}"),
    }
    assert!(other_copy.saves_in_progress().is_empty());
    assert!(ui_rx.try_recv().is_err(), "ended once");

    // Two at once, the first one failing (its ticket is simply let go).
    let first = ui.begin_save(SaveKind::Recording, "A");
    let second = ui.begin_save(SaveKind::Replay, "B");
    let ids: Vec<String> = ui.saves_in_progress().into_iter().map(|s| s.save_id).collect();
    assert_eq!(ids.len(), 2);
    drop(first);
    assert_eq!(
        ui.saves_in_progress().into_iter().map(|s| s.game_name).collect::<Vec<_>>(),
        vec!["B".to_string()]
    );
    let ended: Vec<_> = ui_rx
        .try_iter()
        .filter_map(|ev| match ev {
            DaemonUiEvent::SaveEnded { save_id, clip_id } => Some((save_id, clip_id)),
            _ => None,
        })
        .collect();
    assert_eq!(ended, vec![(ids[0].clone(), None)]);

    // A crash while a save is under way still takes the sign down.
    let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _held = second;
        panic!("the save crashed");
    }));
    assert!(crashed.is_err());
    match ui_rx.try_recv().unwrap() {
        DaemonUiEvent::SaveEnded { save_id, clip_id } => {
            assert_eq!(save_id, ids[1]);
            assert_eq!(clip_id, None);
        }
        other => panic!("unexpected event: {other:?}"),
    }
    assert!(ui.saves_in_progress().is_empty());

    // A notifier nobody listens to (the recorder run without a window) works the same.
    let silent = UiNotifier::default();
    let ticket = silent.begin_save(SaveKind::Replay, "C");
    assert_eq!(silent.saves_in_progress().len(), 1);
    drop(ticket);
    assert!(silent.saves_in_progress().is_empty());
}

/// The order of what a save job says, for a replay kept in memory and for one read
/// back from the buffer file. "Before the library is tidied" is shown for a save by
/// hotkey, where the clip and the tidy are announced on one channel. For a save by
/// button the answer travels on a channel of its own, so the test sees that it came
/// and what was said, not which came first. (That the save is announced the moment
/// it is accepted is the Save Replay handler's doing, which makes the ticket before
/// anything else; no test reaches into the recorder loop for that.)
#[test]
fn a_replay_save_reports_the_clip_before_the_library_is_tidied() {
    for (tag, mode) in [
        ("save_order_ram", RingStorageMode::RamOnly),
        ("save_order_disk", RingStorageMode::DiskCircular),
    ] {
        a_replay_save_in_order(tag, mode);
    }
}

/// Removes a test's folder when the test is over, also when an assertion in it failed
/// (a buffer file on disk is 64 MB). Made first in a test, so that it goes last.
struct RemoveFolder(PathBuf);

impl Drop for RemoveFolder {
    fn drop(&mut self) {
        // A thumbnail still in the making keeps the folder for a moment, and can put
        // its own folder back after a removal that came too early: look again.
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            let _ = std::fs::remove_dir_all(&self.0);
            thread::sleep(Duration::from_millis(250));
            if !self.0.exists() {
                break;
            }
        }
    }
}

fn a_replay_save_in_order(tag: &str, mode: RingStorageMode) {
    let (root, paths, mut cfg) = temp_paths(tag);
    let _cleanup = RemoveFolder(root);
    cfg.buffer.storage_mode = mode;
    // Small figures: a buffer file is never smaller than its minimum of 64 MB.
    let (mut ring, snapshotter) = open_split(mode, &paths.ring_file, 10, 2_000).unwrap();
    for id in 0..3 {
        ring.push_gop(tiny_gop(id)).unwrap();
    }
    let (ui_tx, ui_rx) = std::sync::mpsc::channel();
    let ui = UiNotifier::new(Some(ui_tx));
    // By hotkey (`reply` is None: the clip is announced), or by button (the clip goes
    // to whoever waits for the answer).
    let save_with = |ui: &UiNotifier, reply: Option<Sender<Result<(String, PathBuf)>>>| {
        let ticket = ui.begin_save(SaveKind::Replay, "Elden Ring");
        spawn_replay_save_job(
            snapshotter.clone(),
            None,
            30,
            "Elden Ring".into(),
            "eldenring.exe".into(),
            cfg.clone(),
            paths.clone(),
            reply.is_none(),
            ui.clone(),
            reply,
            ticket,
        )
        .expect("spawn save job")
        .join()
        .unwrap();
    };
    let save = |ui: &UiNotifier| save_with(ui, None);

    // A save with nothing to tidy: started, ended with the clip's id, then the clip.
    save(&ui);
    let events = save_events(&ui_rx);
    let (save_id, first_clip) = match events.as_slice() {
        [DaemonUiEvent::SaveStarted { save_id, kind: SaveKind::Replay, .. }, DaemonUiEvent::SaveEnded { save_id: ended, clip_id: Some(made) }, DaemonUiEvent::ReplaySaved { clip_id, .. }] =>
        {
            assert_eq!(ended, save_id);
            assert_eq!(made, clip_id);
            (save_id.clone(), clip_id.clone())
        }
        other => panic!("unexpected events: {other:?}"),
    };
    assert_ne!(save_id, first_clip, "a save and its clip have ids of their own");
    assert!(ui.saves_in_progress().is_empty());
    let catalog = ClipCatalog::open(&paths.db_file).unwrap();
    let saved = catalog.get_clip(&first_clip).unwrap().expect("clip in the library");
    assert!(saved.file_path.is_file());

    // An entry whose file is gone. The next save drops it, and says so only after the
    // new clip has been reported: nobody waits for that check to see their clip.
    let mut gone = saved.clone();
    gone.id = "gone".into();
    gone.file_path = saved.file_path.with_file_name("deleted-by-hand.mp4");
    catalog.insert_clip(&gone).unwrap();
    save(&ui);
    let events = save_events(&ui_rx);
    let second_clip = match events.as_slice() {
        [DaemonUiEvent::SaveStarted { .. }, DaemonUiEvent::SaveEnded { clip_id: Some(_), .. }, DaemonUiEvent::ReplaySaved { clip_id, .. }, DaemonUiEvent::LibraryChanged { removed: 1 }] => {
            clip_id.clone()
        }
        other => panic!("unexpected events: {other:?}"),
    };
    assert!(catalog.get_clip("gone").unwrap().is_none());
    assert!(catalog.get_clip(&first_clip).unwrap().is_some());
    assert!(catalog.get_clip(&second_clip).unwrap().is_some());

    // By button, again with an entry to drop: the clip comes as the answer and is not
    // announced a second time, and the Library is still told that entries went.
    catalog.insert_clip(&gone).unwrap();
    let (reply_tx, reply_rx) = bounded(1);
    save_with(&ui, Some(reply_tx));
    let (third_clip, third_path) = reply_rx.try_recv().unwrap().expect("the save worked");
    assert!(third_path.is_file());
    match save_events(&ui_rx).as_slice() {
        [DaemonUiEvent::SaveStarted { .. }, DaemonUiEvent::SaveEnded { clip_id: Some(made), .. }, DaemonUiEvent::LibraryChanged { removed: 1 }] => {
            assert_eq!(made, &third_clip);
        }
        other => panic!("unexpected events: {other:?}"),
    }
    assert!(catalog.get_clip("gone").unwrap().is_none());
    assert!(ui.saves_in_progress().is_empty());
}

/// A manual recording that saves: the recording's own file is let go once the clip is
/// in the library, the sign comes down naming the clip, and the clip is announced.
#[test]
fn a_manual_recording_that_saves_names_its_clip_and_lets_the_spill_go() {
    let (root, paths, cfg) = temp_paths("manual_saved");
    let _cleanup = RemoveFolder(root.clone());
    let spill_path = root.join("manual_ok.luma");
    let mut spill = GopSpillFile::create(&spill_path).unwrap();
    for id in 0..3 {
        spill.push_gop(&tiny_gop(id)).unwrap();
    }
    spill.flush().unwrap();
    drop(spill);

    let (ui_tx, ui_rx) = std::sync::mpsc::channel();
    let ui = UiNotifier::new(Some(ui_tx));
    spawn_manual_save_job(
        spill_path.clone(),
        3,
        "Elden Ring".into(),
        "eldenring.exe".into(),
        cfg,
        paths.clone(),
        ui.clone(),
    )
    .expect("spawn save job")
    .join()
    .unwrap();

    let clip = match save_events(&ui_rx).as_slice() {
        [DaemonUiEvent::SaveStarted { save_id, kind: SaveKind::Recording, .. }, DaemonUiEvent::SaveEnded { save_id: ended, clip_id: Some(made) }, DaemonUiEvent::ReplaySaved { clip_id, duration_ms, .. }] =>
        {
            assert_eq!(ended, save_id);
            assert_eq!(made, clip_id);
            assert!(*duration_ms >= 2_900, "three seconds were recorded: {duration_ms}");
            clip_id.clone()
        }
        other => panic!("unexpected events: {other:?}"),
    };
    assert!(ui.saves_in_progress().is_empty());
    assert!(!spill_path.exists(), "the footage is in the clip now");
    let catalog = ClipCatalog::open(&paths.db_file).unwrap();
    assert!(catalog.get_clip(&clip).unwrap().expect("clip in the library").file_path.is_file());
}

#[test]
fn a_replay_save_that_fails_takes_its_sign_down_and_says_why() {
    let (root, paths, mut cfg) = temp_paths("save_ticket_fail");
    cfg.buffer.storage_mode = RingStorageMode::RamOnly;
    // Nothing buffered yet.
    let (_ring, snapshotter) =
        open_split(RingStorageMode::RamOnly, &paths.ring_file, 30, 20_000).unwrap();
    let (ui_tx, ui_rx) = std::sync::mpsc::channel();
    let ui = UiNotifier::new(Some(ui_tx));

    // By hotkey: the reason comes as a notice.
    let ticket = ui.begin_save(SaveKind::Replay, "Elden Ring");
    spawn_replay_save_job(
        snapshotter.clone(),
        None,
        30,
        "Elden Ring".into(),
        "eldenring.exe".into(),
        cfg.clone(),
        paths.clone(),
        true,
        ui.clone(),
        None,
        ticket,
    )
    .expect("spawn save job")
    .join()
    .unwrap();
    match save_events(&ui_rx).as_slice() {
        [DaemonUiEvent::SaveStarted { save_id, .. }, DaemonUiEvent::SaveEnded { save_id: ended, clip_id: None }, DaemonUiEvent::PipelineError { message }] =>
        {
            assert_eq!(ended, save_id);
            assert!(message.starts_with("Save replay failed:"), "{message}");
        }
        other => panic!("unexpected events: {other:?}"),
    }
    assert!(ui.saves_in_progress().is_empty());

    // By button: the reason goes to whoever is waiting for the answer, not out as a
    // notice, and the sign still comes down.
    let (reply_tx, reply_rx) = bounded(1);
    let ticket = ui.begin_save(SaveKind::Replay, "Elden Ring");
    spawn_replay_save_job(
        snapshotter,
        None,
        30,
        "Elden Ring".into(),
        "eldenring.exe".into(),
        cfg,
        paths,
        false,
        ui.clone(),
        Some(reply_tx),
        ticket,
    )
    .expect("spawn save job")
    .join()
    .unwrap();
    assert!(reply_rx.try_recv().unwrap().is_err());
    assert!(matches!(
        save_events(&ui_rx).as_slice(),
        [DaemonUiEvent::SaveStarted { .. }, DaemonUiEvent::SaveEnded { clip_id: None, .. }]
    ));
    assert!(ui.saves_in_progress().is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn stale_ring_removal_never_deletes_the_active_ring_under_another_spelling() {
    let dir = std::env::temp_dir().join(format!("lumaclip_ringrm_{}", Uuid::new_v4()));
    let other = dir.join("Other");
    std::fs::create_dir_all(&other).unwrap();
    let ring = dir.join("ring.luma");
    std::fs::write(&ring, b"live").unwrap();

    // Same file, different spelling: must survive.
    let respelled = dir.join("Other").join("..").join("RING.LUMA");
    assert!(remove_stale_ring_file(&respelled, Some(&ring)));
    assert!(ring.exists(), "the active ring was deleted");

    // A genuinely different file is removed; a missing one is a no-op.
    let old = other.join("ring.luma");
    std::fs::write(&old, b"old").unwrap();
    assert!(remove_stale_ring_file(&old, Some(&ring)));
    assert!(!old.exists() && ring.exists());
    assert!(remove_stale_ring_file(&old, Some(&ring)));
    // RAM mode (no active disk ring): the old file goes.
    assert!(remove_stale_ring_file(&ring, None));
    assert!(!ring.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn encoder_retries_back_off_after_repeated_failures() {
    let ms = |n| encoder_retry_delay(n).as_millis();
    assert_eq!((ms(1), ms(2)), (0, 0), "the first failures retry immediately");
    assert_eq!((ms(3), ms(4), ms(5), ms(8), ms(500)), (250, 500, 1000, 5000, 5000));

    // The user is told exactly once, not on every failed frame.
    let (tx, rx) = std::sync::mpsc::channel();
    let ui = UiNotifier::new(Some(tx));
    let mut failures = 0u32;
    let mut retry_at = Instant::now();
    for _ in 0..20 {
        note_encoder_failure(&mut failures, &mut retry_at, &ui, "boom");
    }
    let notices = rx
        .try_iter()
        .filter(|e| matches!(e, DaemonUiEvent::PipelineError { .. }))
        .count();
    assert_eq!(notices, 1);
    assert!(retry_at > Instant::now());
}

#[test]
fn manual_spill_goes_to_the_temporary_buffer_folder_when_one_is_set() {
    let (root, paths, mut cfg) = temp_paths("spill_dir");
    assert_eq!(manual_spill_dir(&cfg, &paths), paths.cache_dir);

    let buffer_dir = root.join("buffer-drive");
    std::fs::create_dir_all(&buffer_dir).unwrap();
    cfg.buffer.ring_dir = Some(buffer_dir.clone());
    assert_eq!(manual_spill_dir(&cfg, &paths), buffer_dir);

    // A configured folder that does not exist (drive unplugged) falls back to the cache.
    cfg.buffer.ring_dir = Some(root.join("missing-drive"));
    assert_eq!(manual_spill_dir(&cfg, &paths), paths.cache_dir);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_spill_can_only_be_claimed_by_one_save_worker_at_a_time() {
    let path = std::env::temp_dir().join(format!("manual_claim_{}.luma", Uuid::new_v4()));
    let first = SpillSaveClaim::try_claim(&path).expect("first claim");
    assert!(SpillSaveClaim::try_claim(&path).is_none(), "already being saved");
    drop(first);
    assert!(SpillSaveClaim::try_claim(&path).is_some(), "released when the worker ends");
}

#[test]
fn orphaned_spill_scan_and_recovery_only_touch_stale_manual_spills() {
    let (root, paths, cfg) = temp_paths("spill_orphans");
    let unreadable = root.join("manual_aaaa.luma");
    std::fs::write(&unreadable, b"garbage").unwrap();
    std::fs::write(root.join("ring.luma"), b"ring").unwrap();
    std::fs::write(root.join("manual_notes.txt"), b"x").unwrap();

    // A file that may still be written by a live recording is never considered orphaned.
    assert!(find_orphaned_manual_spills(&root, Duration::from_secs(3600)).is_empty());
    assert_eq!(
        find_orphaned_manual_spills(&root, Duration::ZERO),
        vec![unreadable.clone()]
    );
    assert!(find_orphaned_manual_spills(&root.join("missing"), Duration::ZERO).is_empty());

    // Nothing salvageable -> the dead file is cleaned up, unrelated files are untouched.
    let (ui_tx, ui_rx) = std::sync::mpsc::channel();
    recover_orphaned_manual_spills(cfg, paths, UiNotifier::new(Some(ui_tx)), Duration::ZERO)
        .expect("recovery worker")
        .join()
        .unwrap();
    assert!(!unreadable.exists());
    assert!(root.join("ring.luma").exists());
    assert!(root.join("manual_notes.txt").exists());
    assert!(ui_rx.try_recv().is_err(), "no clip event for an unreadable spill");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn select_effective_codec_falls_back_to_hevc_on_rtx_20_30_and_errors_without_nvenc() {
    use lumaclip_core::VideoCodec;

    assert_eq!(
        select_effective_codec(VideoCodec::Av110Bit, true, true).unwrap(),
        VideoCodec::Av110Bit
    );
    // RTX 20/30: no AV1 10-bit -> seamless HEVC 10-bit fallback
    assert_eq!(
        select_effective_codec(VideoCodec::Av110Bit, false, true).unwrap(),
        VideoCodec::Hevc10Bit
    );
    assert_eq!(
        select_effective_codec(VideoCodec::Hevc10Bit, false, true).unwrap(),
        VideoCodec::Hevc10Bit
    );
    assert!(select_effective_codec(VideoCodec::Av110Bit, false, false).is_err());
}

#[test]
fn build_unique_clip_dest_saves_flat_under_lumaclip_clips_with_clean_stem() {
    let root = std::env::temp_dir().join(format!("lumaclip_flat_dest_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let cfg = AppConfig::default_with_clips_dir(root.clone());

    let (_, path) = build_unique_clip_dest(
        "12345678-aaaa-bbbb-cccc-000000000000",
        "Americas | larp 29 fps 34.8 ms/frame 6591 draws/frame",
        &cfg,
    )
    .unwrap();

    let expected_clips_dir = root.join("LumaClip").join("Clips");
    assert_eq!(path.parent().unwrap(), expected_clips_dir.as_path());
    let fname = path.file_name().unwrap().to_string_lossy();
    assert!(fname.starts_with("Americas_larp_29_fps_34_8_ms_frame_6591_"));
    assert!(fname.ends_with("_12345678.mp4"));

    // Stem collapses repeated punctuation, trims edges, and stays bounded
    assert_eq!(sanitize_clip_stem("   "), "Desktop");
    assert_eq!(sanitize_clip_stem("Path of Exile 2!!"), "Path_of_Exile_2");

    let _ = std::fs::remove_dir_all(&root);
}

/// Every recording quality step, at every picture size, frame rate and codec this GPU
/// can encode, has to be a bitrate NVENC accepts: a step it refused would stop the
/// recording the moment it was chosen. Opens encoder sessions on the real GPU (skipped
/// without an NVIDIA one); no frame is encoded and nothing is written, so this says
/// that a session opens, not which level and tier NVENC writes into the stream.
///
/// Balanced, whose bitrates are the ones LumaClip has always used, is tried first for
/// each size, frame rate and codec. When that does not open, the reason is not the
/// bitrate (a size this GPU cannot encode, every encoder session in use by another
/// program) and the combination is left out.
#[test]
fn every_quality_step_opens_an_encoder_session_on_this_gpu() {
    use lumaclip_core::{EncoderMode, QualityTier, VideoCodec, VideoConfig};

    let Ok(gpu) = GpuDeviceContext::create_nvidia() else {
        eprintln!("skipping: no NVIDIA GPU in this session");
        return;
    };
    let Ok(caps) = NvencEncoder::probe_capabilities(&gpu.device) else {
        eprintln!("skipping: NVENC is not available in this session");
        return;
    };
    let codecs: Vec<VideoCodec> = [
        (VideoCodec::Av110Bit, caps.supports_av1_10bit),
        (VideoCodec::Hevc10Bit, caps.supports_hevc_10bit),
    ]
    .into_iter()
    .filter_map(|(codec, supported)| supported.then_some(codec))
    .collect();
    if codecs.is_empty() {
        eprintln!("skipping: this GPU encodes neither 10-bit AV1 nor 10-bit HEVC");
        return;
    }

    let mut sessions = 0;
    for (w, h) in [(1920u32, 1080u32), (2560, 1440), (3840, 2160)] {
        let pool = match ColorConvertPipeline::new(gpu.clone(), w, h, true) {
            Ok(pool) => pool,
            Err(e) => {
                eprintln!("skipping {w}x{h}: no frame pool ({e:#})");
                continue;
            }
        };
        for &codec in &codecs {
            for fps in [60u32, 120] {
                let open = |quality_tier: QualityTier, encoder_mode: EncoderMode| {
                    let video = VideoConfig {
                        fps,
                        codec,
                        quality_tier,
                        encoder_mode,
                        // The most a custom setting can ask for.
                        custom_cq: 12,
                        custom_max_bitrate_mbps: 200,
                        ..VideoConfig::default()
                    };
                    let mut rate_control = video.resolve_encode_params(w, h);
                    rate_control.split_frame_encoding &= caps.supports_split_frame;
                    let mbps = rate_control.max_bitrate_kbps / 1000;
                    NvencEncoder::new(
                        &gpu.device,
                        &pool.pool_textures(),
                        NvencSessionConfig {
                            width: w,
                            height: h,
                            fps,
                            codec,
                            input_format: pool.output_format(),
                            color_epoch: ColorSpaceEpoch::SdrRec709,
                            rate_control,
                        },
                    )
                    // The session is closed again here, before the next one opens.
                    .map(drop)
                    .map_err(|e| (mbps, e))
                };

                // Balanced in Quality mode is what every version up to 1.1.0 asked for.
                if let Err((_, e)) = open(QualityTier::Balanced, EncoderMode::Quality) {
                    eprintln!("skipping {codec:?} {w}x{h}@{fps}: no session even at Balanced ({e:#})");
                    continue;
                }
                sessions += 1;
                for encoder_mode in [EncoderMode::Quality, EncoderMode::Performance] {
                    for quality_tier in [
                        QualityTier::Compact,
                        QualityTier::Balanced,
                        QualityTier::Archival,
                        QualityTier::Maximum,
                        QualityTier::Custom,
                    ] {
                        if let Err((mbps, e)) = open(quality_tier, encoder_mode) {
                            // Balanced opened a moment ago with everything else the same.
                            panic!(
                                "NVENC refused {codec:?} {w}x{h}@{fps} {quality_tier:?} in {encoder_mode:?} mode (up to {mbps} Mbps): {e:#}"
                            );
                        }
                        sessions += 1;
                    }
                }
            }
        }
    }
    if sessions == 0 {
        eprintln!("skipping: no encoder session could be opened at all in this session");
    }
}

#[test]
fn a_frame_is_encoded_again_only_when_it_is_the_one_converted_last() {
    // The game showed nothing new since the last conversion: slot 1 goes in again.
    assert_eq!(slot_to_encode_again(false, Some(41), 41, Some(1)), Some(1));
    // A new picture.
    assert_eq!(slot_to_encode_again(false, Some(41), 42, Some(1)), None);
    // The first frame of a GOP is always converted, whatever was converted before:
    // every rebuild of the encoder starts a GOP, and every GOP gets a histogram sample.
    assert_eq!(slot_to_encode_again(true, Some(41), 41, Some(1)), None);
    // Nothing converted yet, or the pool was rebuilt since.
    assert_eq!(slot_to_encode_again(false, None, 41, Some(1)), None);
    assert_eq!(slot_to_encode_again(false, Some(41), 41, None), None);
    // A capturer that has handed out nothing reports 0; that is no picture either.
    assert_eq!(slot_to_encode_again(false, None, 0, None), None);
}

/// A full-size picture of smooth shading and hard edges; `seed` moves the edges, so
/// two seeds are two frames with motion between them.
fn test_picture(
    gpu: &GpuDeviceContext,
    width: u32,
    height: u32,
    seed: u32,
) -> windows::Win32::Graphics::Direct3D11::ID3D11Texture2D {
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_SHADER_RESOURCE, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC,
        D3D11_USAGE_DEFAULT,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
    };

    let mut pixels = vec![0u8; (width * height * 4) as usize];
    for (i, px) in pixels.chunks_exact_mut(4).enumerate() {
        let (x, y) = (i as u32 % width, i as u32 / width);
        let tile = ((x + seed * 24) / 96 + y / 96) % 2;
        px[0] = (40 + tile * 120) as u8;
        px[1] = (y * 200 / height.max(1) + 20) as u8;
        px[2] = (x * 200 / width.max(1) + 20) as u8;
        px[3] = 255;
    }
    unsafe {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: pixels.as_ptr() as *const _,
            SysMemPitch: width * 4,
            SysMemSlicePitch: 0,
        };
        let mut tex = None;
        gpu.device
            .CreateTexture2D(&desc, Some(&init), Some(&mut tex))
            .expect("CreateTexture2D");
        tex.expect("texture null")
    }
}

/// Both encoder modes, on the real GPU, fed the way the recorder feeds them since it
/// stopped converting a picture twice: a new picture, then the same pool slot again.
/// Every frame, new or repeated, has to come back as a packet with its own time.
/// Prints, for each size, codec and frame rate, what a frame took to encode and the
/// video memory the open session added, per mode: the numbers the Performance mode is
/// there to bring down. (The sizes are printed and not checked: this picture moves so
/// much that the encoder sits at its bitrate limit, and then spends the limit on a
/// repeated frame too, improving it. That is the encoder's doing and was the same
/// when the repeated picture was converted a second time.) Skipped without an NVIDIA
/// GPU; a combination that does not open in Quality mode (what every version up to
/// 1.1.0 asked for) is left out, one that then does not open in Performance mode fails.
#[test]
fn both_encoder_modes_encode_new_and_repeated_frames_on_this_gpu() {
    use lumaclip_core::{EncoderMode, VideoCodec, VideoConfig};

    let Ok(gpu) = GpuDeviceContext::create_nvidia() else {
        eprintln!("skipping: no NVIDIA GPU in this session");
        return;
    };
    let Ok(caps) = NvencEncoder::probe_capabilities(&gpu.device) else {
        eprintln!("skipping: NVENC is not available in this session");
        return;
    };
    let codecs: Vec<VideoCodec> = [
        (VideoCodec::Av110Bit, caps.supports_av1_10bit),
        (VideoCodec::Hevc10Bit, caps.supports_hevc_10bit),
    ]
    .into_iter()
    .filter_map(|(codec, supported)| supported.then_some(codec))
    .collect();

    const FRAMES: usize = 40;
    let mean = |values: &[f32]| values.iter().sum::<f32>() / values.len().max(1) as f32;

    for (w, h) in [(1920u32, 1080u32), (2560, 1440), (3840, 2160)] {
        let mut pool = match ColorConvertPipeline::new(gpu.clone(), w, h, true) {
            Ok(pool) => pool,
            Err(e) => {
                eprintln!("skipping {w}x{h}: no frame pool ({e:#})");
                continue;
            }
        };
        let pictures = [test_picture(&gpu, w, h, 1), test_picture(&gpu, w, h, 2)];
        // What this process holds with no encoder session open, once the pictures
        // and both pool slots have been used: what a session's memory is counted from.
        for picture in &pictures {
            pool.convert(picture, ColorSpaceEpoch::SdrRec709, false).expect("convert");
        }
        unsafe { gpu.context.Flush() };
        std::thread::sleep(Duration::from_millis(100));
        let without_session_mb = gpu.process_video_memory_mb();
        for &codec in &codecs {
            for fps in [60u32, 120] {
                for encoder_mode in [EncoderMode::Quality, EncoderMode::Performance] {
                    let video = VideoConfig {
                        fps,
                        codec,
                        encoder_mode,
                        ..VideoConfig::default()
                    };
                    let mut rate_control = video.resolve_encode_params(w, h);
                    rate_control.split_frame_encoding &= caps.supports_split_frame;
                    let split = rate_control.split_frame_encoding;

                    let mut enc = match NvencEncoder::new(
                        &gpu.device,
                        &pool.pool_textures(),
                        NvencSessionConfig {
                            width: w,
                            height: h,
                            fps,
                            codec,
                            input_format: pool.output_format(),
                            color_epoch: ColorSpaceEpoch::SdrRec709,
                            rate_control,
                        },
                    ) {
                        Ok(enc) => enc,
                        Err(e) if encoder_mode == EncoderMode::Quality => {
                            eprintln!("skipping {codec:?} {w}x{h}@{fps}: no session ({e:#})");
                            break;
                        }
                        Err(e) => panic!(
                            "NVENC opened {codec:?} {w}x{h}@{fps} in Quality mode and refused it in Performance mode: {e:#}"
                        ),
                    };

                    let (mut new_ms, mut new_bytes) = (Vec::new(), Vec::new());
                    let (mut again_ms, mut again_bytes) = (Vec::new(), Vec::new());
                    for i in 0..FRAMES {
                        // Even ticks bring a new picture, odd ticks none: a game at
                        // half the recording's frame rate.
                        let repeated = i % 2 == 1;
                        let slot = if repeated {
                            pool.last_converted_slot().expect("converted on the tick before")
                        } else {
                            pool.convert(&pictures[(i / 2) % 2], ColorSpaceEpoch::SdrRec709, false)
                                .expect("convert")
                                .slot_index
                        };
                        let pts_us = i as i64 * 1_000_000 / i64::from(fps);
                        let started = Instant::now();
                        let pkt = enc
                            .encode_pool_slot(slot, pts_us, i == 0)
                            .unwrap_or_else(|e| {
                                panic!("{codec:?} {w}x{h}@{fps} {encoder_mode:?}: frame {i} was not encoded: {e:#}")
                            });
                        let call_ms = started.elapsed().as_secs_f32() * 1000.0;
                        assert!(
                            !pkt.data.is_empty(),
                            "{codec:?} {w}x{h}@{fps} {encoder_mode:?}: frame {i} came back empty"
                        );
                        assert_eq!(pkt.pts_us, pts_us);
                        assert_eq!(pkt.is_keyframe, i == 0, "frame {i}");
                        // The first frames warm the session up.
                        if i >= 4 {
                            let (ms, bytes) = if repeated {
                                (&mut again_ms, &mut again_bytes)
                            } else {
                                (&mut new_ms, &mut new_bytes)
                            };
                            ms.push(call_ms);
                            bytes.push(pkt.data.len() as f32);
                        }
                    }
                    let session_mb = match (without_session_mb, gpu.process_video_memory_mb()) {
                        (Some(without), Some(now)) => format!("{:.0} MB", now - without),
                        _ => "unknown".to_string(),
                    };
                    eprintln!(
                        "{codec:?} {w}x{h}@{fps} {encoder_mode:?}{}: session video memory {session_mb}; new frame (convert + encode) {:.2} ms / {:.0} KB, repeated frame (encode only) {:.2} ms / {:.1} KB",
                        if split { " (split across encoders)" } else { "" },
                        mean(&new_ms),
                        mean(&new_bytes) / 1024.0,
                        mean(&again_ms),
                        mean(&again_bytes) / 1024.0,
                    );
                    // Let the closed session's memory go before the next one is measured.
                    drop(enc);
                    unsafe { gpu.context.Flush() };
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
    }
}

#[test]
fn saving_to_a_drive_that_is_not_connected_says_so_in_plain_words() {
    // A drive letter nothing is mounted on stands in for a memory card that was taken out.
    let Some(letter) = ('D'..='Z')
        .rev()
        .find(|l| !matches!(Path::new(&format!("{l}:\\")).try_exists(), Ok(true)))
    else {
        eprintln!("skipping: every drive letter is in use");
        return;
    };
    let cfg = AppConfig::default_with_clips_dir(PathBuf::from(format!("{letter}:\\Games")));
    let err = build_unique_clip_dest("12345678-aaaa-bbbb-cccc-000000000000", "Game", &cfg)
        .unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        msg.starts_with(&format!("{letter}:\\ is not connected")) && msg.ends_with("in Settings"),
        "{msg}"
    );
    let err = ensure_output_folder(
        &PathBuf::from(format!("{letter}:\\Games\\LumaClip\\Screenshots")),
        "screenshots",
    )
    .unwrap_err();
    assert!(format!("{err:#}").contains("where your screenshots are saved"), "{err:#}");

    // A drive that is there: the folder is made, nested or not, and making it twice is fine.
    let root = std::env::temp_dir().join(format!("lumaclip_out_dir_{}", Uuid::new_v4()));
    let nested = root.join("a").join("b");
    ensure_output_folder(&nested, "clips").unwrap();
    ensure_output_folder(&nested, "clips").unwrap();
    assert!(nested.is_dir());
    // Something in the way that is not a missing drive keeps the real reason.
    let blocker = root.join("file.txt");
    std::fs::write(&blocker, b"x").unwrap();
    let err = ensure_output_folder(&blocker.join("sub"), "clips").unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("could not create the clips folder") && !msg.contains("not connected"), "{msg}");
    let _ = std::fs::remove_dir_all(&root);
}
