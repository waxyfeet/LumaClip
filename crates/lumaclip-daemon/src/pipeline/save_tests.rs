//! From recorded footage to clips in the Library.

use super::recovery_tests::{all_clips, listener, look, record};
use super::tests::{elden_ring, save_events, temp_paths, tiny_gop, RemoveFolder};
use super::*;
use lumaclip_buffer::{ClipGap, LeftOut, LeftOutWhy, ReplayNotes};
use lumaclip_core::ClipOrigin;

/// A piece in another picture size, as after a change in Settings.
fn larger(id: u64) -> GopChunk {
    GopChunk {
        width: 2560,
        height: 1440,
        ..tiny_gop(id)
    }
}

/// One that no clip can be made of.
fn without_header(id: u64) -> GopChunk {
    GopChunk {
        sequence_header: Vec::new(),
        ..larger(id)
    }
}

/// Records `pieces` and saves them the way the recorder does when the player stops.
fn stop_and_save(
    spill: &Path,
    pieces: impl IntoIterator<Item = GopChunk>,
    cfg: &AppConfig,
    paths: &LumaClipPaths,
) -> Vec<DaemonUiEvent> {
    let recording = SpillWriter::create(spill).unwrap();
    for piece in pieces {
        assert!(recording.push(Arc::new(piece)));
    }
    let (ui, heard) = listener();
    let save = spawn_manual_save_job(recording, elden_ring(), cfg.clone(), paths.clone(), ui);
    save.expect("spawn save job").join().unwrap();
    save_events(&heard)
}

fn files_in(dir: &Path) -> Vec<String> {
    let files = std::fs::read_dir(dir).into_iter().flatten().flatten();
    files.into_iter().map(|file| file.file_name().to_string_lossy().into_owned()).collect()
}

fn clips_folder(cfg: &AppConfig) -> PathBuf {
    lumaclip_core::resolve_storage_layout(&cfg.buffer.clips_dir).clips_dir
}

/// A file describes its pictures once, so another size, codec or HDR state needs another.
#[test]
fn a_recording_whose_picture_changes_becomes_two_clips() {
    let (root, paths, cfg) = temp_paths("two_parts");
    let _cleanup = RemoveFolder(root.clone());
    let spill = root.join("manual_two.luma");
    let events = stop_and_save(&spill, [tiny_gop(0), tiny_gop(1), larger(2)], &cfg, &paths);

    let mut clips = all_clips(&paths);
    clips.sort_by_key(|clip| clip.recorded_at);
    let made: Vec<_> = clips.iter().map(|clip| (clip.width, clip.duration_ms)).collect();
    assert_eq!(made, [(1920, 2_000), (2560, 1_000)]);
    assert!(clips.iter().all(|clip| clip.file_path.is_file()));
    assert!(clips.iter().all(|clip| clip.origin == ClipOrigin::Recording));
    // The save ends with the first one, which says that there is another.
    match events.as_slice() {
        [DaemonUiEvent::SaveStarted { .. }, DaemonUiEvent::SaveEnded { clip_id: Some(made), .. }, DaemonUiEvent::ReplaySaved { clip_id, notes, .. }] =>
        {
            assert_eq!((made, clip_id), (&clips[0].id, &clips[0].id));
            assert_eq!(notes, &["and 1 more clip: the picture settings changed on the way"]);
        }
        other => panic!("unexpected events: {other:?}"),
    }
    assert!(!spill.exists() && !spill_progress_path(&spill).exists());
}

/// A clock in the past: to it, the clips that are there are all from the future.
#[test]
fn a_clip_saved_with_a_clock_in_the_past_is_dated_like_the_newest_one() {
    let (root, paths, cfg) = temp_paths("clock");
    let _cleanup = RemoveFolder(root.clone());
    stop_and_save(&root.join("manual_before.luma"), [tiny_gop(0)], &cfg, &paths);
    let before = all_clips(&paths).remove(0);
    let newest = Utc::now() + chrono::Duration::days(1_800);
    let catalog = ClipCatalog::open(&paths.db_file).unwrap();
    catalog.insert_clip(&ClipRecord { created_at: newest, ..before.clone() }).unwrap();

    stop_and_save(&root.join("manual_after.luma"), [tiny_gop(0)], &cfg, &paths);
    let saved = all_clips(&paths).into_iter().find(|clip| clip.id != before.id).unwrap();
    assert!(saved.recorded_at.unwrap() > newest && saved.created_at >= saved.recorded_at.unwrap());
}

#[test]
fn when_a_later_part_fails_the_clips_before_it_stay_and_are_named() {
    let (root, paths, cfg) = temp_paths("second_part");
    let _cleanup = RemoveFolder(root.clone());
    let spill = root.join("manual_two.luma");
    let pieces = [tiny_gop(0), tiny_gop(1), without_header(2)];
    let events = stop_and_save(&spill, pieces, &cfg, &paths);

    let clips = all_clips(&paths);
    assert_eq!(clips.len(), 1);
    match events.as_slice() {
        [DaemonUiEvent::SaveStarted { .. }, DaemonUiEvent::SaveEnded { clip_id: Some(_), .. }, DaemonUiEvent::ReplaySaved { clip_id, .. }, DaemonUiEvent::PipelineError { message }] =>
        {
            assert_eq!(clip_id, &clips[0].id);
            let part = format!("Part of the recording is saved: \"{}\" (0:02).", clips[0].title);
            assert!(message.starts_with(&part), "{message}");
            assert!(message.contains("footage was kept"), "{message}");
        }
        other => panic!("unexpected events: {other:?}"),
    }
    // The next try goes on after the first part, and needs no room for it.
    let rest = look(&spill).pieces[2].offset;
    assert_eq!(SpillProgress::read_beside(&spill), SpillProgress { pieces: 2, bytes: rest });
    assert_eq!(bytes_to_save(&spill), spill_size(&spill) - rest);
    assert_eq!(AboutFootage::read_beside(&spill).unwrap().game_name, "Elden Ring");
    let (ui, _heard) = listener();
    let outcome = recover_one_spill(&spill, &cfg, &paths, &ui, false);
    assert!(matches!(outcome, SpillRecovery::Failed { .. }), "{outcome:?}");
    assert_eq!(all_clips(&paths).len(), 1);
    assert_eq!(files_in(&clips_folder(&cfg)).len(), 1, "a failed part leaves no file");
}

#[test]
fn a_recording_that_the_library_cannot_take_keeps_its_footage_and_leaves_no_clip() {
    let (root, paths, cfg) = temp_paths("db_folder_recording");
    let _cleanup = RemoveFolder(root.clone());
    std::fs::create_dir_all(&paths.db_file).unwrap(); // a folder where the catalogue should be
    let spill = root.join("manual_kept.luma");
    let events = stop_and_save(&spill, [tiny_gop(0)], &cfg, &paths);
    match events.as_slice() {
        [DaemonUiEvent::SaveStarted { .. }, DaemonUiEvent::SaveEnded { clip_id: None, .. }, DaemonUiEvent::PipelineError { message }] => {
            assert!(message.starts_with("The recording is not saved yet:"), "{message}");
        }
        other => panic!("unexpected events: {other:?}"),
    }
    assert!(spill.exists());
    assert_eq!(SpillProgress::read_beside(&spill), SpillProgress::default());
    assert!(files_in(&clips_folder(&cfg)).is_empty(), "it is made again from the recording");
}

/// The buffer in memory with so many pieces, and what a replay of 30 seconds holds.
/// Without a word the player would go and look for the clip.
#[test]
fn a_recording_without_any_footage_says_why() {
    let (root, paths, cfg) = temp_paths("empty_recording");
    let _cleanup = RemoveFolder(root.clone());
    let hidden = Footage {
        gaps: vec![gap(60, 50, "Paused"), gap(50, 0, "Hidden while 1Password is on screen")],
        ..elden_ring()
    };
    for (footage, why) in
        [(elden_ring(), "no pictures arrived in that time"), (hidden, "1Password was on screen")]
    {
        let spill = root.join("manual_empty.luma");
        let recording = SpillWriter::create(&spill).unwrap();
        let (ui, heard) = listener();
        let save = spawn_manual_save_job(recording, footage, cfg.clone(), paths.clone(), ui);
        save.expect("spawn save job").join().unwrap();
        match save_events(&heard).as_slice() {
            [DaemonUiEvent::SaveStarted { .. }, DaemonUiEvent::SaveEnded { clip_id: None, .. }, DaemonUiEvent::NothingToSave { message }] => {
                assert_eq!(message, &format!("Nothing was recorded: {why}."));
            }
            other => panic!("unexpected events: {other:?}"),
        }
        assert!(!spill.exists());
    }
}

fn replay_of(pieces: impl IntoIterator<Item = GopChunk>, paths: &LumaClipPaths) -> ReplayOrder {
    let (mut ring, snapshotter) =
        open_split(RingStorageMode::RamOnly, &paths.ring_file, 30, 20_000).unwrap();
    for piece in pieces {
        ring.push_gop(piece).unwrap();
    }
    snapshotter.order_replay(30, None)
}

fn save_by_key(order: ReplayOrder, cfg: &AppConfig, paths: &LumaClipPaths) -> Vec<DaemonUiEvent> {
    let (ui, heard) = listener();
    let ticket = ui.begin_save(SaveKind::Replay, "Elden Ring");
    let (cfg, paths) = (cfg.clone(), paths.clone());
    let save = spawn_replay_save_job(order, 30, elden_ring(), cfg, paths, true, ui, None, ticket);
    save.expect("spawn save job").join().unwrap();
    save_events(&heard)
}

/// The game went from full screen to a window a second ago: the moment before that is what
/// the key was pressed for, and it is in the Library too.
#[test]
fn a_replay_whose_picture_has_changed_becomes_two_clips() {
    let (root, paths, cfg) = temp_paths("two_parts_replay");
    let _cleanup = RemoveFolder(root);
    let order = replay_of([tiny_gop(0), tiny_gop(1), tiny_gop(2), larger(3)], &paths);
    let events = save_by_key(order, &cfg, &paths);

    let mut clips = all_clips(&paths);
    clips.sort_by_key(|clip| clip.recorded_at);
    let made: Vec<_> = clips.iter().map(|clip| (clip.width, clip.duration_ms)).collect();
    assert_eq!(made, [(1920, 3_000), (2560, 1_000)]);
    let apart = clips[1].recorded_at.unwrap() - clips[0].recorded_at.unwrap();
    assert_eq!(apart.num_milliseconds(), 1_000);
    assert!(clips.iter().all(|clip| clip.file_path.is_file()));
    assert!(clips.iter().all(|clip| clip.origin == ClipOrigin::Replay));
    // One save, one word: with the longer one, and how much there is of both.
    match events.as_slice() {
        [DaemonUiEvent::SaveStarted { .. }, DaemonUiEvent::SaveEnded { clip_id: Some(made), .. }, DaemonUiEvent::ReplaySaved { clip_id, duration_ms, notes, .. }] =>
        {
            assert_eq!((made, clip_id), (&clips[0].id, &clips[0].id));
            assert_eq!(*duration_ms, 3_000);
            let more = "and 1 more clip: the picture settings changed on the way";
            assert_eq!(notes, &["0:04 of 0:30", more]);
        }
        other => panic!("unexpected events: {other:?}"),
    }
}

#[test]
fn when_the_part_before_cannot_be_saved_the_newest_is_and_the_player_is_told() {
    let (root, paths, cfg) = temp_paths("second_part_replay");
    let _cleanup = RemoveFolder(root);
    let before = [without_header(0), without_header(1), without_header(2)];
    let order = replay_of(before.into_iter().chain([tiny_gop(3)]), &paths);
    let events = save_by_key(order, &cfg, &paths);

    let clips = all_clips(&paths);
    assert_eq!(clips.iter().map(|clip| clip.duration_ms).collect::<Vec<_>>(), [1_000]);
    assert_eq!(files_in(&clips_folder(&cfg)).len(), 1, "a failed part leaves no file");
    match events.as_slice() {
        [DaemonUiEvent::SaveStarted { .. }, DaemonUiEvent::SaveEnded { clip_id: Some(_), .. }, DaemonUiEvent::ReplaySaved { clip_id, notes, .. }, DaemonUiEvent::PipelineError { message }] =>
        {
            assert_eq!(clip_id, &clips[0].id);
            assert_eq!(notes, &["0:01 of 0:30"]);
            assert!(message.starts_with("The part before the picture changed was not saved: "), "{message}");
        }
        other => panic!("unexpected events: {other:?}"),
    }
}

/// The buffer goes on, so this file may soon be the only copy of the footage.
#[test]
fn a_replay_that_the_library_cannot_take_keeps_its_file_and_says_where_it_is() {
    let (root, paths, cfg) = temp_paths("db_folder_replay");
    let _cleanup = RemoveFolder(root);
    std::fs::create_dir_all(&paths.db_file).unwrap(); // a folder where the catalogue should be
    let events = save_by_key(replay_of([tiny_gop(0)], &paths), &cfg, &paths);
    let clip = match files_in(&clips_folder(&cfg)).as_slice() {
        [clip] => clips_folder(&cfg).join(clip),
        other => panic!("unexpected files: {other:?}"),
    };
    assert!(clip.extension().is_some_and(|ext| ext == "mp4"), "{}", clip.display());
    match events.as_slice() {
        [DaemonUiEvent::SaveStarted { .. }, DaemonUiEvent::SaveEnded { clip_id: None, .. }, DaemonUiEvent::PipelineError { message }] => {
            assert!(message.starts_with("The clip is saved as "), "{message}");
            assert!(message.contains(&clip.display().to_string()), "{message}");
        }
        other => panic!("unexpected events: {other:?}"),
    }
}

#[test]
fn a_replay_without_any_footage_is_nothing_to_save_and_not_an_error() {
    let (root, paths, cfg) = temp_paths("nothing_yet");
    // By key: the reason comes as a notice.
    let order = replay_of([], &paths);
    match save_by_key(order, &cfg, &paths).as_slice() {
        [DaemonUiEvent::SaveStarted { save_id, .. }, DaemonUiEvent::SaveEnded { save_id: ended, clip_id: None }, DaemonUiEvent::NothingToSave { message }] =>
        {
            assert_eq!(ended, save_id);
            assert!(message.starts_with("The recording has only just started"), "{message}");
        }
        other => panic!("unexpected events: {other:?}"),
    }

    // By button: the reason goes to whoever is waiting for the answer, not out as a
    // notice, and the sign still comes down.
    let (ui, heard) = listener();
    let (reply_tx, reply_rx) = bounded(1);
    let ticket = ui.begin_save(SaveKind::Replay, "Elden Ring");
    let order = replay_of([], &paths);
    let reply = Some(reply_tx);
    spawn_replay_save_job(order, 30, elden_ring(), cfg, paths, false, ui.clone(), reply, ticket)
        .expect("spawn save job")
        .join()
        .unwrap();
    let told = reply_rx.try_recv().unwrap().unwrap_err();
    assert!(told.to_string().starts_with("The recording has only just started"), "{told:#}");
    assert!(matches!(
        save_events(&heard).as_slice(),
        [DaemonUiEvent::SaveStarted { .. }, DaemonUiEvent::SaveEnded { clip_id: None, .. }]
    ));
    assert!(ui.saves_in_progress().is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

/// The button in the window shows by itself that a save has worked, but not how.
#[test]
fn what_there_is_to_know_about_a_clip_is_told_also_when_it_was_saved_by_button() {
    let (root, paths, cfg) = temp_paths("by_button");
    let _cleanup = RemoveFolder(root);
    let save = |asked_secs| {
        let (ui, heard) = listener();
        let (reply_tx, reply_rx) = bounded(1);
        let ticket = ui.begin_save(SaveKind::Replay, "Elden Ring");
        let order = replay_of([tiny_gop(0), tiny_gop(1)], &paths);
        let (cfg, paths) = (cfg.clone(), paths.clone());
        spawn_replay_save_job(order, asked_secs, elden_ring(), cfg, paths, false, ui, Some(reply_tx), ticket)
            .expect("spawn save job")
            .join()
            .unwrap();
        assert!(reply_rx.try_recv().unwrap().is_ok());
        save_events(&heard)
    };
    assert_eq!(save(2).len(), 2, "started and ended");
    match save(30).as_slice() {
        [_, _, DaemonUiEvent::ReplaySaved { notes, .. }] => assert_eq!(notes, &["0:02 of 0:30"]),
        other => panic!("unexpected events: {other:?}"),
    }
}

/// A piece in the codec that the window plays as it is. Not a picture anybody could decode.
fn in_av1(id: u64) -> GopChunk {
    let mut piece = GopChunk {
        codec: lumaclip_core::VideoCodec::Av110Bit,
        sequence_header: vec![0x0A, 0x03, 0, 0, 0],
        ..tiny_gop(id)
    };
    for picture in &mut piece.video_packets {
        picture.data = vec![0x32, 0x01, 0x55];
    }
    piece
}

#[test]
fn the_film_of_the_last_seconds_is_the_only_one_and_not_in_the_library() {
    let (root, paths, cfg) = temp_paths("proof");
    let _cleanup = RemoveFolder(root);
    std::fs::create_dir_all(paths.proof_dir()).unwrap();
    std::fs::write(paths.proof_dir().join("earlier.mp4"), b"film").unwrap();
    let replay = replay_of([in_av1(0), in_av1(1)], &paths).wait(Duration::ZERO);
    let film = proof::make_proof(&replay, &paths, &cfg).unwrap();
    assert_eq!(files_in(&paths.proof_dir()), [film.file_name().unwrap().to_string_lossy()]);
    assert!(std::fs::read(&film).unwrap().windows(4).any(|kind| kind == b"av01"));
    assert!(!paths.db_file.exists());

    let nothing = replay_of([], &paths).wait(Duration::ZERO);
    let error = proof::make_proof(&nothing, &paths, &cfg).unwrap_err();
    assert!(error.to_string().starts_with("The recording has only just started"), "{error:#}");
}

/// The window plays only the first track. The voice is in another one.
#[test]
fn all_sound_tracks_of_the_last_seconds_are_heard() {
    use lumaclip_export::{count_audio_streams, resolve_ffmpeg_binary};
    let ffmpeg = resolve_ffmpeg_binary(None).unwrap_or_default();
    let run = |args: &[&str]| std::process::Command::new(&ffmpeg).args(args).output();
    if run(&["-version"]).is_err() {
        eprintln!("skipping: there is no ffmpeg");
        return;
    }
    let (root, _paths, _cfg) = temp_paths("proof_sound");
    let _cleanup = RemoveFolder(root.clone());
    let [recorded, film] = ["recorded.mp4", "film.mp4"].map(|name| root.join(name));
    let path = |file: &Path| file.to_string_lossy().into_owned();
    // A silent game, and a voice that sets in after a second.
    let made = run(&[
        "-f", "lavfi", "-i", "testsrc=size=320x180:rate=30:duration=2",
        "-f", "lavfi", "-i", "anullsrc=sample_rate=48000:duration=2",
        "-itsoffset", "1", "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=1",
        "-map", "0", "-map", "1", "-map", "2", "-c:v", "mpeg4", "-c:a", "aac", &path(&recorded),
    ])
    .unwrap();
    assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
    assert_eq!(count_audio_streams(&ffmpeg, &recorded), Some(2));

    proof::with_one_track(&recorded, &recorded, 2, &film, &ffmpeg).unwrap();
    assert_eq!(count_audio_streams(&ffmpeg, &film), Some(1));
    let loudest = |from: &str| -> f32 {
        let film = path(&film);
        let measure = ["-ss", from, "-t", "0.8", "-i", &film, "-af", "volumedetect", "-f", "null", "-"];
        let told = String::from_utf8_lossy(&run(&measure).unwrap().stderr).into_owned();
        let level = told.split("max_volume: ").nth(1).expect("a level");
        level.split(' ').next().unwrap().parse().unwrap()
    };
    assert!(loudest("0") < -60.0, "silence, until the voice sets in: {}", loudest("0"));
    assert!(loudest("1.1") > -30.0, "the voice: {}", loudest("1.1"));
}

fn marked(mut piece: GopChunk, ms: u64, kind: MarkerKind) -> GopChunk {
    piece.markers.push(HighlightMarker {
        id: Uuid::new_v4().to_string(),
        timestamp_ms: ms,
        kind,
        label: None,
    });
    piece
}

#[test]
fn a_clip_knows_when_it_was_recorded_where_it_comes_from_and_its_moment() {
    let (root, paths, cfg) = temp_paths("rows");
    let _cleanup = RemoveFolder(root.clone());
    let pieces = || {
        [
            tiny_gop(0),
            marked(tiny_gop(1), 1_300, MarkerKind::AutoAudioSpike),
            marked(tiny_gop(2), 2_400, MarkerKind::ManualPin),
            marked(tiny_gop(3), 3_100, MarkerKind::ManualPin),
        ]
    };
    let (ui, _heard) = listener();
    let replay = replay_of(pieces(), &paths).wait(Duration::ZERO);
    let before = Utc::now();
    let (saved, _) = save_replay(&replay, &elden_ring(), &cfg, &paths, &ui).unwrap();
    let row = |id: &str| {
        ClipCatalog::open(&paths.db_file).unwrap().get_clip(id).unwrap().expect("in the library")
    };
    let clip = row(&saved[0].id);
    assert_eq!((clip.game_name.as_str(), clip.game_exe.as_str()), ("Elden Ring", "eldenring.exe"));
    assert_eq!(clip.origin, ClipOrigin::Replay);
    assert!(clip.created_at >= before);
    // The clock of these time stamps began with the PC, and so did this footage.
    let since_the_pc_started = chrono::Duration::microseconds(qpc_now_us() - 4_000_000);
    let recorded = clip.recorded_at.unwrap();
    assert!((Utc::now() - since_the_pc_started - recorded).num_seconds().abs() < 5);
    // Not set by hand: the Library takes the last mark, and without one the end.
    assert_eq!((clip.moment_ms, clip.moment()), (None, 3_100));

    // A recording is about the first thing that its player marked.
    let spill = root.join("manual_marks.luma");
    let parts = record(&spill, pieces());
    let about = AboutFootage {
        game_name: "Hades II".into(),
        game_exe: "Hades2.exe".into(),
        wall: "2026-12-24T20:15:00Z".parse().unwrap(),
        clock_us: 0,
    };
    let save = save_recording(&spill, &parts, &about, about.wall, &cfg, &paths, &ui, &|| false);
    assert!(save.error.is_none());
    let clip = row(&save.clips[0].id);
    assert_eq!(clip.origin, ClipOrigin::Recording);
    assert_eq!(clip.moment_ms, Some(2_400));
    let last = tiny_gop(3).video_packets.pop().unwrap();
    assert_eq!(clip.recorded_at, Some(about.time_of(last.pts_us + last.duration_us)));
}

/// Quitting took as long as it takes to write the whole film, minutes on a slow drive.
#[test]
fn a_long_recording_is_left_for_the_next_start_when_lumaclip_closes() {
    let (root, paths, cfg) = temp_paths("closing");
    let _cleanup = RemoveFolder(root.clone());
    let spill = root.join("manual_long.luma");
    let pieces = || (0..4).map(tiny_gop);
    let parts = record(&spill, pieces());
    let about = AboutFootage::now("Elden Ring", "eldenring.exe");
    let (ui, _heard) = listener();
    // Told to close when two pieces are in the film already.
    let asked = std::cell::Cell::new(0);
    let is_over = || asked.replace(asked.get() + 1) >= 2;
    let save = save_recording(&spill, &parts, &about, about.wall, &cfg, &paths, &ui, &is_over);
    assert!(save.error.is_some_and(|e| e.is::<LumaClipCloses>()));
    assert_eq!(asked.get(), 3, "it does not go on to the end");
    assert!(save.clips.is_empty() && all_clips(&paths).is_empty());
    assert!(files_in(&clips_folder(&cfg)).is_empty(), "no half of a film");
    std::fs::remove_file(&spill).unwrap();

    let stop_while = |closing: Closing| {
        let recording = SpillWriter::create(&spill).unwrap();
        pieces().for_each(|piece| assert!(recording.push(Arc::new(piece))));
        let (mut ui, heard) = listener();
        ui.closing = closing;
        let save = spawn_manual_save_job(recording, elden_ring(), cfg.clone(), paths.clone(), ui);
        save.expect("spawn save job").join().unwrap();
        save_events(&heard)
    };
    // It has some time. When that is over nobody is told of a failure: there is none.
    let events = stop_while(Closing::since(Instant::now() - CLOSING_WAITS));
    assert!(
        matches!(events[..], [DaemonUiEvent::SaveStarted { .. }, DaemonUiEvent::SaveEnded { clip_id: None, .. }]),
        "{events:?}"
    );
    assert!(spill.exists() && !spill_failures_path(&spill).exists());
    let (ui, _heard) = listener();
    save_waiting(&cfg, &paths, &ui);
    assert!(!spill.exists());
    let clips = all_clips(&paths);
    assert_eq!((clips.len(), clips[0].duration_ms, clips[0].game_name.as_str()), (1, 4_000, "Elden Ring"));

    stop_while(Closing::since(Instant::now()));
    assert!(!spill.exists());
    assert_eq!(all_clips(&paths).len(), 2, "a short one is finished before LumaClip goes");
}

/// Its clip lies in the clips folder and is so many GB by the catalogue.
fn old_clip(id: &str, gb: u64, cfg: &AppConfig, paths: &LumaClipPaths) -> ClipRecord {
    let folder = clips_folder(cfg);
    std::fs::create_dir_all(&folder).unwrap();
    let clip = ClipRecord {
        id: id.into(),
        title: id.into(),
        file_path: folder.join(format!("{id}.mp4")),
        created_at: Utc::now() - chrono::Duration::days(60),
        file_size_bytes: gb << 30,
        duration_ms: 1_000,
        ..Default::default()
    };
    std::fs::write(&clip.file_path, b"film").unwrap();
    ClipCatalog::open(&paths.db_file).unwrap().insert_clip(&clip).unwrap();
    clip
}

#[test]
fn room_is_made_with_every_new_clip_and_those_in_use_left_alone() {
    let (root, paths, mut cfg) = temp_paths("tidy");
    let _cleanup = RemoveFolder(root);
    cfg.buffer.max_unstarred_storage_gb = 1;
    let old = old_clip("old", 3, &cfg, &paths);
    let edited = old_clip("edited", 3, &cfg, &paths);
    // Two clips of one recording, both over the limit on their own.
    let first = old_clip("first", 3, &cfg, &paths);
    let second = old_clip("second", 3, &cfg, &paths);
    let saved = [&first, &second].map(|clip| SavedClip {
        id: clip.id.clone(),
        path: clip.file_path.clone(),
        title: clip.title.clone(),
        duration_ms: 1_000,
        ended_at: Utc::now(),
        gaps: Vec::new(),
        unreadable_ms: 0,
    });
    let prepared = paths.previews_dir.join("old");
    std::fs::create_dir_all(&prepared).unwrap();

    let (ui, heard) = listener();
    let _in_the_editor = ui.clips_in_use.hold("edited");
    let mut went = Vec::new();
    make_room_after_save(&cfg, &paths, &saved, &ui, &mut |file| {
        went.push(file.to_path_buf());
        std::fs::remove_file(file)?;
        Ok(true)
    });
    assert_eq!(went, [old.file_path.clone()]);
    assert!(edited.file_path.exists() && first.file_path.exists() && second.file_path.exists());
    assert!(!prepared.exists(), "what the editor had prepared for it goes too");
    match save_events(&heard).as_slice() {
        [DaemonUiEvent::LibraryTidied { receipt }] => {
            assert_eq!(receipt.removed.len(), 1);
            assert_eq!(receipt.removed[0].id, "old");
            assert!(receipt.to_recycle_bin);
            assert_eq!(receipt.freed_bytes, 3 << 30);
        }
        other => panic!("unexpected events: {other:?}"),
    }

    // Nothing left to take: nothing to say.
    make_room_after_save(&cfg, &paths, &saved, &ui, &mut |file| panic!("{}", file.display()));
    assert!(save_events(&heard).is_empty());

    // The clips folder is not there (its drive is away): its clips are not gone.
    std::fs::rename(clips_folder(&cfg), clips_folder(&cfg).with_file_name("Elsewhere")).unwrap();
    make_room_after_save(&cfg, &paths, &[], &ui, &mut |file| panic!("{}", file.display()));
    assert!(save_events(&heard).is_empty());
    assert_eq!(all_clips(&paths).len(), 3);
}

#[test]
fn a_full_drive_is_named_before_anything_is_written() {
    let (root, _paths, cfg) = temp_paths("full");
    check_room(1, &cfg).unwrap();
    let drive = ClipCatalog::drive_name(&root);
    let told = format!("{:#}", check_room(u64::MAX, &cfg).unwrap_err());
    assert!(told.starts_with(&format!("{drive} has ")), "{told}");
    assert!(told.ends_with("Make room there, or choose another clips folder in Settings"), "{told}");

    // And when it fills up on the way, in the same words.
    let full = anyhow::Error::new(std::io::Error::from(std::io::ErrorKind::StorageFull));
    let told = why_not_saved(&full.context(SpillSaveStage::Mux), &cfg);
    assert!(told.starts_with(&format!("{drive} is full. Make room there")), "{told}");
    let _ = std::fs::remove_dir_all(&root);
}

/// The clips in the cases below end here.
fn end() -> DateTime<Utc> {
    "2026-12-24T20:15:00Z".parse().unwrap()
}

fn secs_before_end(secs: i64) -> DateTime<Utc> {
    end() - chrono::Duration::seconds(secs)
}

/// `gaps`: where the clip jumps over how much, in seconds.
fn clip_of(secs: u64, gaps: &[(u64, u64)]) -> SavedClip {
    SavedClip {
        id: "clip".into(),
        path: "clip.mp4".into(),
        title: "Hades II".into(),
        duration_ms: secs * 1000,
        ended_at: end(),
        gaps: gaps
            .iter()
            .map(|&(at, length)| ClipGap { at_ms: at * 1000, length_ms: length * 1000 })
            .collect(),
        unreadable_ms: 0,
    }
}

fn gap(from_secs: i64, to_secs: i64, reason: &str) -> SessionGap {
    SessionGap {
        from: secs_before_end(from_secs),
        to: secs_before_end(to_secs),
        reason: reason.into(),
    }
}

#[test]
fn the_notes_say_what_is_not_as_the_player_expects() {
    let silent = |names: &[&str]| Footage {
        silent: names.iter().map(|name| name.to_string()).collect(),
        ..Default::default()
    };
    let began = |secs| Footage { began: Some(secs_before_end(secs)), ..Default::default() };
    let because = |why| ReplayNotes {
        left_out: Some(LeftOut { footage_ms: 60_000, why }),
        ..Default::default()
    };
    let without_end = |lost_at_end_ms| ReplayNotes { lost_at_end_ms, ..Default::default() };
    let while_away = |gaps: Vec<SessionGap>| Footage { gaps, ..Default::default() };
    let plain = ReplayNotes::default;
    let nothing_special = Footage::default;

    let cases: Vec<(SavedClip, Footage, ReplayNotes, Vec<&str>)> = vec![
        // What was asked for, give or take a piece.
        (clip_of(120, &[]), began(4_000), plain(), vec![]),
        (clip_of(119, &[]), nothing_special(), plain(), vec![]),
        // Shorter, with the reason when it is known.
        (
            clip_of(20, &[]),
            began(21),
            plain(),
            vec!["0:20 of 2:00: the recording had only just started"],
        ),
        (clip_of(20, &[]), began(4_000), plain(), vec!["0:20 of 2:00"]),
        (
            clip_of(20, &[]),
            began(4_000),
            because(LeftOutWhy::OtherFormat),
            vec!["0:20 of 2:00: the picture settings changed just before"],
        ),
        (
            clip_of(20, &[]),
            began(4_000),
            because(LeftOutWhy::LongGap),
            vec!["0:20 of 2:00: nothing was recorded for a while before that"],
        ),
        // The seconds that the key was pressed for.
        (clip_of(120, &[]), nothing_special(), without_end(3_100), vec!["without the last 3 seconds"]),
        (clip_of(120, &[]), nothing_special(), without_end(900), vec!["without the last second"]),
        // Tracks without a source.
        (clip_of(120, &[]), silent(&["your voice"]), plain(), vec!["without your voice"]),
        (
            clip_of(120, &[]),
            silent(&["the game's sound", "your voice", "your friends"]),
            plain(),
            vec!["without the game's sound, your voice and your friends"],
        ),
        // A break it jumps over, with the reason that fits in time.
        (
            clip_of(120, &[(90, 6)]),
            while_away(vec![
                gap(200, 180, "Paused"),
                gap(36, 30, "Hidden while 1Password is on screen"),
            ]),
            plain(),
            vec!["6 seconds are left out: 1Password was on screen"],
        ),
        // Two of them (the later one ends 10 s before the end) and one nobody can explain.
        (
            clip_of(120, &[(30, 600), (80, 5), (110, 20)]),
            while_away(vec![gap(30, 10, "Paused"), gap(715, 115, "The game was closed")]),
            plain(),
            vec![
                "10 minutes are left out: the game was closed",
                "20 seconds are left out: it was paused",
                "5 seconds are left out: nothing was recorded then",
            ],
        ),
        // The most important first, and not more than anyone reads.
        (
            SavedClip { unreadable_ms: 6_000, ..clip_of(20, &[(10, 6)]) },
            Footage {
                gaps: vec![gap(16, 10, "Paused")],
                ..silent(&["your voice"])
            },
            without_end(3_000),
            vec!["without the last 3 seconds", "6 seconds of it could not be read", "0:20 of 2:00"],
        ),
    ];
    for (clip, footage, replay, expected) in cases {
        assert_eq!(notes::on_a_replay(&[clip.clone()], 120, &footage, &replay), expected, "{clip:?}");
    }
    // Two clips are as long as they are together.
    let in_two = [clip_of(5, &[]), SavedClip { ended_at: secs_before_end(5), ..clip_of(115, &[]) }];
    let more = "and 1 more clip: the picture settings changed on the way";
    assert_eq!(notes::on_a_replay(&in_two, 120, &began(4_000), &plain()), [more]);
    let shorter = "0:05 of 2:00: the recording had only just started";
    assert_eq!(notes::on_a_replay(&in_two[..1], 120, &began(6), &plain()), [shorter]);
    let shorter = "2:00 of 3:00: the recording had only just started";
    assert_eq!(notes::on_a_replay(&in_two, 180, &began(121), &plain()), [shorter, more]);

    let clips = [clip_of(600, &[]), clip_of(60, &[]), clip_of(60, &[])];
    assert_eq!(notes::on_a_recording(&clips[..1], &nothing_special(), None), Vec::<String>::new());
    assert_eq!(
        notes::on_a_recording(&clips, &silent(&["your voice"]), Some("D: is full.")),
        [
            "it ends early: D: is full",
            "and 2 more clips: the picture settings changed on the way",
            "without your voice"
        ]
    );
}

#[test]
fn a_clip_is_named_after_its_game_and_its_time_and_goes_into_one_folder() {
    let root = std::env::temp_dir().join(format!("lumaclip_flat_dest_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let cfg = AppConfig::default_with_clips_dir(root.clone());

    let at = Utc::now();
    let path = clip_destination(
        "12345678-aaaa-bbbb-cccc-000000000000",
        "Americas | larp 29 fps 34.8 ms/frame 6591 draws/frame",
        at,
        &cfg,
    )
    .unwrap();

    let expected_clips_dir = root.join("LumaClip").join("Clips");
    assert_eq!(path.parent().unwrap(), expected_clips_dir.as_path());
    let fname = path.file_name().unwrap().to_string_lossy();
    assert!(fname.starts_with("Americas_larp_29_fps_34_8_ms_frame_6591_"));
    let at = at.with_timezone(&chrono::Local);
    assert!(fname.contains(&at.format("_%Y-%m-%d_%H-%M-%S_").to_string()), "{fname}");
    assert!(fname.ends_with("_12345678.mp4"));

    // Stem collapses repeated punctuation, trims edges, and stays bounded
    assert_eq!(sanitize_clip_stem("   "), "Desktop");
    assert_eq!(sanitize_clip_stem("Path of Exile 2!!"), "Path_of_Exile_2");

    let _ = std::fs::remove_dir_all(&root);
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
    let err = clip_destination("12345678-aaaa-bbbb-cccc-000000000000", "Game", Utc::now(), &cfg)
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
