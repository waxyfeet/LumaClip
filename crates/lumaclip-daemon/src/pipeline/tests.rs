use super::handle::*;
use super::*;
use crate::health::problem;
use lumaclip_core::LumaClipPaths;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

#[test]
fn a_capture_outage_ends_the_open_gop_where_the_picture_stopped() {
    // Normal 60 fps pacing, and a short hiccup: keep going.
    assert_eq!(capture_gap_seal_end(1_000_000, 16_667, 1_016_667), None);
    assert_eq!(capture_gap_seal_end(1_000_000, 16_667, 2_500_000), None);
    // Frames resume 30 s later: the GOP ends right after its last frame.
    assert_eq!(capture_gap_seal_end(1_000_000, 16_667, 31_000_000), Some(1_016_667));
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

    // Left behind when the power failed.
    std::fs::write(&paths.ring_file, b"an old replay").unwrap();
    let old_replay = paths.ring_file.clone();

    let (tx, rx) = std::sync::mpsc::channel();
    let rec = RecorderHandle::start(paths, cfg, Some(tx)).expect("start with replay_enabled=false");
    let tel = rec.telemetry_snapshot();
    assert_eq!(tel.state, RecorderState::Off);
    assert!(!tel.replay_enabled);
    assert_eq!(tel.width, 0);
    assert_eq!(tel.height, 0);
    assert_eq!(tel.buffered_secs, 0);

    let says_it_is_off = |answer: Result<()>| {
        assert_eq!(answer.unwrap_err().to_string(), "Instant Replay is off.");
    };
    says_it_is_off(rec.save_replay_blocking(Some(5)).map(drop));
    says_it_is_off(rec.take_screenshot_blocking().map(drop));
    says_it_is_off(rec.proof_clip_blocking(10).map(drop));
    says_it_is_off(rec.drop_marker(None));
    says_it_is_off(rec.toggle_manual_record());
    says_it_is_off(rec.set_paused(true));
    says_it_is_off(rec.pause_until_next_game());
    says_it_is_off(rec.restart());
    says_it_is_off(rec.trial_recording(true));
    // The page closes: there is nothing to end, and nothing to complain about.
    rec.trial_recording(false).unwrap();
    // A key has no other place for the answer than a balloon.
    rec.send_save_replay(None);
    let told: Vec<_> = rx.try_iter().collect();
    assert!(
        matches!(&told[..], [DaemonUiEvent::NothingToSave { message }] if message == "Instant Replay is off."),
        "{told:?}"
    );
    // Nobody needs the old replay any more, and it is large.
    let deadline = Instant::now() + Duration::from_secs(5);
    while old_replay.exists() {
        assert!(Instant::now() < deadline, "the old replay is still there");
        thread::sleep(Duration::from_millis(5));
    }

    rec.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn without_a_game_nothing_is_recorded_but_a_trial() {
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

    // Without an NVIDIA GPU the pipeline thread cannot start, so the live part is skipped.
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

    let _turn = the_monitor();
    // Probe whether DXGI desktop duplication is accessible in this session (sandboxed or
    // locked sessions return E_ACCESSDENIED 0x80070005). When accessible, run what the first
    // start does: a trial, a clip of it, and back to standby.
    let can_capture_desktop = GpuDeviceContext::create_nvidia()
        .and_then(|g| DxgiOutputCapturer::new(g, cfg.video.monitor_index, cfg.video.capture_cursor))
        .is_ok();
    if can_capture_desktop && tel.active_game.is_none() && !a_private_window_can_be_seen(&cfg) {
        let wait_for = |what: &str, is_so: &dyn Fn(&DaemonTelemetry) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(15);
            loop {
                let now = rec.telemetry_snapshot();
                // A game that was started meanwhile takes the place of the trial.
                if is_so(&now) || now.active_game.is_some() {
                    return now;
                }
                assert!(Instant::now() < deadline, "{what}: {now:?}");
                thread::sleep(Duration::from_millis(20));
            }
        };
        rec.trial_recording(true).expect("a trial");
        wait_for("no footage of the trial", &|now| now.health.ready_secs >= 1);
        let (clip_id, path_str) = rec.save_replay_blocking(Some(1)).expect("a clip of the trial");
        assert!(!clip_id.is_empty());
        assert!(
            Path::new(&path_str).is_file(),
            "expected test clip at {path_str}"
        );

        rec.trial_recording(false).expect("the end of the trial");
        let after_tel = wait_for("the trial goes on", &|now| now.state == RecorderState::Idle);
        if after_tel.active_game.is_none() {
            assert_eq!(after_tel.width, 0);
            assert_eq!(after_tel.height, 0);
            assert!(after_tel.active_audio_tracks.is_empty());
            assert_eq!(after_tel.audio_peak_db, -96.0);
        }
    }

    rec.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

/// Live GPU test (skipped without an NVIDIA one): without a game and without the desktop
/// there is nothing to record, and the key says so.
#[test]
fn a_recording_that_cannot_start_says_why_and_leaves_no_file() {
    if GpuDeviceContext::create_nvidia().is_err() {
        eprintln!("skipping: no NVIDIA GPU in this session");
        return;
    }
    let (root, paths, mut cfg) = temp_paths("no_recording");
    cfg.buffer.storage_mode = RingStorageMode::RamOnly;
    let (tx, rx) = std::sync::mpsc::channel();
    let rec = RecorderHandle::start(paths, cfg, Some(tx)).expect("start in standby");
    std::thread::sleep(Duration::from_millis(350));
    if rec.telemetry_snapshot().active_game.is_none() {
        rec.toggle_manual_record().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let message = loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left).expect("the key was not answered") {
                DaemonUiEvent::PipelineError { message } => break message,
                DaemonUiEvent::StatusChanged => {}
                other => panic!("unexpected event: {other:?}"),
            }
        };
        assert!(message.starts_with("The recording did not start: no game is being recorded."), "{message}");
        assert!(message.contains("\"Record the desktop too\""), "{message}");
        let tel = rec.telemetry_snapshot();
        assert_eq!((tel.state, tel.width, tel.height), (RecorderState::Idle, 0, 0));
        let has_manual_spill = std::fs::read_dir(&root)
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| e.file_name().to_string_lossy().starts_with("manual_"));
        assert!(!has_manual_spill, "no spill file should be created in standby");
    }

    rec.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

/// What the recorder says about footage of this game.
pub(super) fn elden_ring() -> Footage {
    Footage {
        game_name: "Elden Ring".into(),
        game_exe: "eldenring.exe".into(),
        ..Default::default()
    }
}

/// Windows gives a program each monitor only once: the tests that record this PC's screen take
/// turns. One that has to wait for another recorder is tried again after two seconds, then after
/// five and fifteen, which can be too late.
pub(super) fn the_monitor() -> parking_lot::MutexGuard<'static, ()> {
    static TURN: Mutex<()> = Mutex::new(());
    // LumaClip does so when it starts. To anybody else Windows only gives the screen in SDR.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    TURN.lock()
}

/// Whether the recorder would refuse to record this PC's screen now. The tests that record
/// it for a moment are skipped then: nobody can say when it is over.
pub(super) fn a_private_window_can_be_seen(cfg: &AppConfig) -> bool {
    use windows::Win32::Foundation::RECT;
    let everywhere = RECT { left: -32_000, top: -32_000, right: 32_000, bottom: 32_000 };
    crate::game_detect::private_window_in(everywhere, &cfg.privacy).is_some()
}

pub(super) fn temp_paths(tag: &str) -> (PathBuf, LumaClipPaths, AppConfig) {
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
    let _turn = the_monitor();
    let (root, paths, mut cfg) = temp_paths("save_flush");
    cfg.buffer.storage_mode = RingStorageMode::RamOnly;
    cfg.buffer.replay_duration_secs = 30;
    cfg.video.allow_desktop_recording = true;

    let can_capture_desktop = GpuDeviceContext::create_nvidia()
        .and_then(|g| DxgiOutputCapturer::new(g, cfg.video.monitor_index, cfg.video.capture_cursor))
        .is_ok();
    if !can_capture_desktop || a_private_window_can_be_seen(&cfg) {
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
    let _turn = the_monitor();
    let (root, paths, mut cfg) = temp_paths("live_shot");
    cfg.buffer.storage_mode = RingStorageMode::RamOnly;
    cfg.video.allow_desktop_recording = true;

    let can_capture_desktop = GpuDeviceContext::create_nvidia()
        .and_then(|g| DxgiOutputCapturer::new(g, cfg.video.monitor_index, cfg.video.capture_cursor))
        .is_ok();
    if !can_capture_desktop || a_private_window_can_be_seen(&cfg) {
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
    assert!(!shot.is_hdr || shot.peak_nits > 0, "a black picture");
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
fn a_recorder_that_died_has_stopped_and_is_not_switched_off() {
    let (root, paths, mut cfg) = temp_paths("died");
    cfg.replay_enabled = false;
    let (tx, rx) = std::sync::mpsc::channel();
    let rec = RecorderHandle::start(paths, cfg, Some(tx)).unwrap();
    *rec.telemetry.write() = DaemonTelemetry {
        state: RecorderState::Buffering,
        replay_enabled: true,
        active_game: Some("Elden Ring".into()),
        width: 3840,
        height: 2160,
        buffered_secs: 42,
        hotkey_warnings: vec!["Alt+F10 is taken".into()],
        ..Default::default()
    };
    let why = || problem("no_card", "", "There is no graphics card.", None);

    // Whoever stops it has the last word.
    mark_pipeline_dead(&rec.shared, &AtomicBool::new(true), why());
    assert_eq!(rec.telemetry_snapshot().buffered_secs, 42);

    mark_pipeline_dead(&rec.shared, &AtomicBool::new(false), why());
    let t = rec.telemetry_snapshot();
    assert_eq!((t.state, t.replay_enabled), (RecorderState::Idle, true));
    assert_eq!(t.active_game, None);
    assert_eq!((t.width, t.height, t.buffered_secs), (0, 0, 0));
    assert_eq!(t.hotkey_warnings.len(), 1);
    assert_eq!((t.health.lamp, t.health.title.as_str()), (lumaclip_core::Lamp::Stopped, "Not recording"));
    assert_eq!(t.health.problems[0].code, "no_card");
    assert!(matches!(rx.try_recv(), Ok(DaemonUiEvent::StatusChanged)));

    rec.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

/// The settings stayed locked until the recorder had ended, which reads them itself. With
/// somebody about to change one, neither got any further.
#[test]
fn a_setting_that_is_changed_while_lumaclip_quits_does_not_hold_it_up() {
    let (root, paths, mut cfg) = temp_paths("quit_and_set");
    let _cleanup = RemoveFolder(root);
    cfg.replay_enabled = false;
    let rec = Arc::new(RecorderHandle::start(paths, cfg, None).unwrap());
    let (cmd_tx, _cmd_rx) = bounded(1);
    let stop_flag = Arc::new(AtomicBool::new(false));
    let (stop, config) = (Arc::clone(&stop_flag), Arc::clone(&rec.config));
    let worker = thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            thread::yield_now();
        }
        config.write().show_save_toast = false;
    });
    *rec.runtime.lock() = Some(PipelineRuntime { cmd_tx, stop_flag, worker });
    let (quitting, (over, is_over)) = (Arc::clone(&rec), std::sync::mpsc::channel());
    thread::spawn(move || {
        quitting.shutdown();
        let _ = over.send(());
    });
    is_over.recv_timeout(Duration::from_secs(5)).expect("LumaClip does not come to an end");
    assert!(!rec.config.read().show_save_toast);
}

/// Regression: the spill file is the only copy of a manual recording and used to be deleted
/// before the mux result was even looked at.
#[test]
fn failed_manual_save_keeps_the_spill_file() {
    let (root, paths, mut cfg) = temp_paths("spill_keep");
    let spill_path = root.join("manual_failed.luma");
    let recording = SpillWriter::create(&spill_path).unwrap();
    assert!(recording.push(Arc::new(tiny_gop(0))));
    // A file is where the clips folder should be.
    cfg.buffer.clips_dir = root.join("not a folder");
    std::fs::write(&cfg.buffer.clips_dir, b"").unwrap();

    let (ui_tx, ui_rx) = std::sync::mpsc::channel();
    let footage = elden_ring();
    let outcome = Arc::clone(&footage.outcome);
    let handle = spawn_manual_save_job(
        recording,
        footage,
        cfg,
        paths,
        UiNotifier::new(Some(ui_tx)),
    )
    .expect("spawn save job");
    handle.join().unwrap();

    assert!(spill_path.exists(), "failed save must not delete the recording");
    assert_eq!(outcome.get(), Some(&Outcome::NotYet));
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
pub(super) fn tiny_gop(id: u64) -> GopChunk {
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
pub(super) fn save_events(rx: &std::sync::mpsc::Receiver<DaemonUiEvent>) -> Vec<DaemonUiEvent> {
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
pub(super) struct RemoveFolder(pub(super) PathBuf);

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
            snapshotter.order_replay(3, None),
            3,
            elden_ring(),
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
    let recording = SpillWriter::create(&spill_path).unwrap();
    for id in 0..3 {
        assert!(recording.push(Arc::new(tiny_gop(id))));
    }

    let (ui_tx, ui_rx) = std::sync::mpsc::channel();
    let ui = UiNotifier::new(Some(ui_tx));
    spawn_manual_save_job(
        recording,
        elden_ring(),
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
fn a_spill_can_only_be_claimed_by_one_save_worker_at_a_time() {
    let path = std::env::temp_dir().join(format!("manual_claim_{}.luma", Uuid::new_v4()));
    let first = SpillSaveClaim::try_claim(&path).expect("first claim");
    assert!(SpillSaveClaim::try_claim(&path).is_none(), "already being saved");
    drop(first);
    assert!(SpillSaveClaim::try_claim(&path).is_some(), "released when the worker ends");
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
    // The first frame of a GOP is converted whenever it is there, whatever was converted
    // before: so every GOP gets a histogram sample.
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
