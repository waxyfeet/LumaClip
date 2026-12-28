//! What the recorder does with footage, sessions and wishes, without a graphics card: the
//! pictures are made up, and no camera is ever started.

use super::requests::in_a_sentence;
use super::*;
use crate::pipeline::tests::{temp_paths, tiny_gop};
use lumaclip_core::{Lamp, RecorderHealth};

pub(super) struct Stage {
    pub(super) recorder: Recorder,
    events: std::sync::mpsc::Receiver<DaemonUiEvent>,
    folder: PathBuf,
    /// When the next picture is taken.
    clock_us: i64,
}

impl Stage {
    pub(super) fn new(change: impl FnOnce(&mut AppConfig)) -> Self {
        let (folder, paths, mut cfg) = temp_paths("stage");
        cfg.buffer.storage_mode = RingStorageMode::RamOnly;
        change(&mut cfg);
        let (tx, events) = std::sync::mpsc::channel();
        let shared = Shared {
            paths,
            config: Arc::new(RwLock::new(cfg)),
            telemetry: Arc::default(),
            vitals: Arc::default(),
            details: Arc::default(),
            ui: UiNotifier::new(Some(tx)),
            save_workers: Arc::default(),
            trial_until: Arc::default(),
        };
        let recorder = Recorder::new(shared, unbounded().1, Arc::default(), None, None).unwrap();
        Self { recorder, events, folder, clock_us: qpc_now_us() - 60_000_000 }
    }

    /// The windows as they are now, and what the recorder makes of them. It does not get as
    /// far as a graphics card, which not every PC has: none is asked for so soon after a
    /// private window.
    fn see(&mut self, look: Look) {
        let now = Instant::now();
        self.recorder.saw(look);
        self.recorder.private_seen_at = Some(now);
        self.recorder.settle(now);
    }

    /// `subject` is recorded for so many seconds.
    fn film(&mut self, subject: &Subject, secs: usize) {
        if self.recorder.session.is_none() {
            self.recorder.begin_session(subject.clone(), Source::Window(1));
        }
        for _ in 0..secs {
            self.film_into_the_open_piece();
            self.recorder.end_piece(Next::Pictures);
        }
        self.wait_until_written();
    }

    /// One more second, of a piece that is not complete yet.
    fn film_into_the_open_piece(&mut self) {
        let mut piece = tiny_gop(0);
        for mut picture in std::mem::take(&mut piece.video_packets) {
            picture.pts_us += self.clock_us;
            let begins = GopChunk { start_pts_us: self.clock_us, audio_packets: Vec::new(), ..piece.clone() };
            self.recorder.reel.add(picture, || begins);
        }
        self.clock_us += 1_000_000;
        if let Some(session) = &mut self.recorder.session {
            session.goes_on();
        }
    }

    pub(super) fn wait_until_written(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !self.recorder.reel.store.is_written() {
            assert!(Instant::now() < deadline, "the footage was not stored");
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn light(&mut self) -> RecorderHealth {
        judge(&self.recorder.facts())
    }

    /// The names of the saves that were started since the last time this was asked.
    fn saves(&self) -> Vec<(SaveKind, String)> {
        let started = self.events.try_iter().filter_map(|event| match event {
            DaemonUiEvent::SaveStarted { kind, game_name, .. } => Some((kind, game_name)),
            _ => None,
        });
        started.collect()
    }

    fn wait_for_saves(&self) {
        for save in std::mem::take(&mut *self.recorder.shared.save_workers.lock()) {
            save.join().unwrap();
        }
    }

    /// Waits for the save of a recording that was still going on as well: it would make the
    /// folder again.
    pub(super) fn end(self) {
        let workers = Arc::clone(&self.recorder.shared.save_workers);
        let _ = self.recorder.finish();
        for save in std::mem::take(&mut *workers.lock()) {
            save.join().unwrap();
        }
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

fn game(pid: u32, name: &str) -> Arc<Game> {
    let exe = format!("{name}.exe");
    Arc::new(Game { hwnd_raw: 1, pid, name: name.into(), exe, path: None })
}

fn playing(game: &Arc<Game>) -> Look {
    Look { game: Some(Arc::clone(game)), game_is_in_front: true, ..Look::default() }
}

#[test]
fn what_may_be_recorded_depends_on_what_can_be_seen() {
    let window = Source::Window(1);
    let screen = Source::Screen(1);
    let stand_in = Source::MonitorOf(1);
    let look = |in_front, fills, minimised| Look {
        game_is_in_front: in_front,
        game_fills_its_screen: fills,
        game_is_minimised: minimised,
        ..Look::default()
    };
    // The game's own window shows nothing but the game, whatever is in front of it. And it is
    // there whenever the monitor cannot be recorded in its place any more.
    for source in [window, screen] {
        assert_eq!(obstacle(source, &look(false, false, false), false), None);
        assert_eq!(obstacle(source, &look(false, false, true), false), Some(Obstacle::InBackground));
    }
    // The whole screen shows everything. In its place only a game that covers it is recorded.
    assert_eq!(obstacle(stand_in, &look(true, true, false), false), None);
    assert_eq!(obstacle(stand_in, &look(false, true, false), false), Some(Obstacle::InBackground));
    assert_eq!(obstacle(stand_in, &look(true, false, false), false), Some(Obstacle::InAWindow));
    // Who chose the whole screen gets it.
    for chosen in [Source::ChosenMonitor, Source::MainMonitor] {
        assert_eq!(obstacle(chosen, &look(false, false, false), false), None);
    }

    let private = Look { private_window: Some("1Password".into()), ..look(true, true, false) };
    for source in [window, screen, stand_in, Source::ChosenMonitor, Source::MainMonitor] {
        assert_eq!(obstacle(source, &private, false), Some(Obstacle::Private("1Password".into())));
        // It is not looked at any more what can be seen.
        assert_eq!(obstacle(source, &private, true), Some(Obstacle::Paused));
    }
}

#[test]
fn the_footage_of_a_closed_game_can_still_be_saved() {
    let mut stage = Stage::new(|_| {});
    let nightline = game(1, "Nightline GT");
    stage.see(playing(&nightline));
    stage.film(&Subject::Game(nightline), 3);
    stage.see(Look::default());
    let light = stage.light();
    assert_eq!((light.lamp, light.title.as_str()), (Lamp::Closed, "Nightline GT has closed"));
    assert_eq!(light.line, "the last 0:03 can still be saved");

    stage.recorder.obey(PipelineCommand::SaveReplay { duration_secs: None, reply: None });
    assert_eq!(stage.saves(), [(SaveKind::Replay, "Nightline GT".into())]);

    // Until there is something of the next game, the replay is still about this one.
    let hades = Subject::Game(game(2, "Hades II"));
    stage.recorder.begin_session(hades.clone(), Source::Window(1));
    stage.wait_for_saves();
    stage.recorder.obey(PipelineCommand::SaveReplay { duration_secs: None, reply: None });
    assert_eq!(stage.saves(), [(SaveKind::Replay, "Nightline GT".into())]);
    assert_eq!(stage.light().ready_secs, 0, "the light is about the new game already");
    stage.film(&hades, 1);
    stage.wait_for_saves();
    stage.recorder.obey(PipelineCommand::SaveReplay { duration_secs: None, reply: None });
    assert_eq!(stage.saves(), [(SaveKind::Replay, "Hades II".into())]);
    stage.end();
}

#[test]
fn half_an_hour_after_a_game_its_footage_is_let_go() {
    let mut stage = Stage::new(|_| {});
    let nightline = game(1, "Nightline GT");
    stage.see(playing(&nightline));
    stage.film(&Subject::Game(nightline), 2);
    stage.see(Look::default());
    stage.recorder.every_second(Instant::now() + Duration::from_secs(29 * 60));
    assert_eq!(stage.light().lamp, Lamp::Closed);
    stage.recorder.every_second(Instant::now() + Duration::from_secs(31 * 60));
    assert_eq!(stage.light().lamp, Lamp::Waiting);
    assert_eq!(stage.saves(), []);

    // Nothing to save is no failure, and the reason is told.
    stage.recorder.obey(PipelineCommand::SaveReplay { duration_secs: None, reply: None });
    let told = stage.events.try_iter().find_map(|event| match event {
        DaemonUiEvent::NothingToSave { message } => Some(message),
        _ => None,
    });
    assert_eq!(told.as_deref(), Some("Nothing recorded yet. LumaClip is waiting for a game."));
    stage.end();
}

#[test]
fn a_game_that_was_put_on_the_list_leaves_nothing_behind() {
    let mut stage = Stage::new(|_| {});
    let editor = game(1, "Editor");
    stage.see(playing(&editor));
    stage.film(&Subject::Game(editor), 2);
    let mut cfg = stage.recorder.wanted.clone();
    cfg.video.ignored_game_executables = vec!["editor.exe".into()];
    stage.recorder.obey(PipelineCommand::UpdateConfig(Box::new(cfg)));
    stage.see(Look::default());
    assert!(!stage.recorder.has_footage());
    assert_eq!(stage.light().lamp, Lamp::Waiting);
    stage.end();
}

#[test]
fn a_key_that_is_held_makes_one_clip() {
    let mut stage = Stage::new(|_| {});
    stage.film(&Subject::Game(game(1, "Nightline GT")), 2);
    let save = |secs| PipelineCommand::SaveReplay { duration_secs: secs, reply: None };
    // Under way until its ticket is let go of, however fast this PC is.
    let ticket = stage.recorder.shared.ui.begin_save(SaveKind::Replay, "Nightline GT");
    stage.recorder.last_save = Some((Instant::now(), 120, ticket.save_id.clone()));
    let _ = stage.saves();
    stage.recorder.obey(save(Some(120)));
    assert_eq!(stage.saves(), []);
    // Another length is another wish, and so is a press after the clip is there.
    stage.recorder.obey(save(Some(30)));
    assert_eq!(stage.saves().len(), 1);
    stage.recorder.last_save = Some((Instant::now(), 120, ticket.save_id.clone()));
    drop(ticket);
    stage.recorder.obey(save(Some(120)));
    assert_eq!(stage.saves().len(), 1);
    stage.end();
}

/// The events about the recording since the last time this was asked.
fn recording(stage: &Stage) -> Vec<bool> {
    let told = stage.events.try_iter().filter_map(|event| match event {
        DaemonUiEvent::ManualRecordToggled { recording } => Some(recording),
        _ => None,
    });
    told.collect()
}

#[test]
fn a_recording_ends_with_its_game_and_not_with_a_restart_of_it() {
    let mut stage = Stage::new(|_| {});
    let nightline = game(1, "Nightline GT");
    stage.see(playing(&nightline));
    stage.film(&Subject::Game(Arc::clone(&nightline)), 1);
    stage.recorder.retry = Retry::default();
    stage.recorder.obey(PipelineCommand::ToggleManualRecord);
    assert_eq!(recording(&stage), [true]);
    stage.film(&Subject::Game(nightline), 1);

    // The game starts itself again, as some do when their settings are changed.
    stage.see(Look::default());
    let again = Subject::Game(game(2, "Nightline GT"));
    stage.recorder.look_after_requests(Instant::now() + Duration::from_secs(2));
    stage.film(&again, 1);
    stage.recorder.look_after_requests(Instant::now() + Duration::from_secs(10));
    assert!(stage.recorder.is_recording() && recording(&stage).is_empty());

    // It is closed for good.
    stage.recorder.look = playing(&game(2, "Nightline GT"));
    stage.see(Look::default());
    stage.recorder.look_after_requests(Instant::now() + Duration::from_secs(4));
    assert!(!stage.recorder.is_recording());
    assert_eq!(recording(&stage), [false]);
    // The replay is not touched by it.
    assert_eq!(stage.light().lamp, Lamp::Closed);
    stage.end();
}

#[test]
fn a_recording_that_ran_when_the_recorder_ends_is_saved() {
    let mut stage = Stage::new(|_| {});
    let nightline = game(1, "Nightline GT");
    stage.see(playing(&nightline));
    stage.recorder.retry = Retry::default();
    stage.recorder.obey(PipelineCommand::ToggleManualRecord);
    stage.film(&Subject::Game(nightline), 2);
    let _ = stage.events.try_iter().count();

    let Stage { recorder, events, folder, .. } = stage;
    let workers = Arc::clone(&recorder.shared.save_workers);
    recorder.finish().unwrap();
    for save in std::mem::take(&mut *workers.lock()) {
        save.join().unwrap();
    }
    let told: Vec<_> = events.try_iter().collect();
    assert!(told.iter().any(|e| matches!(e, DaemonUiEvent::ManualRecordToggled { recording: false })), "{told:?}");
    let saved = told.iter().find_map(|event| match event {
        DaemonUiEvent::ReplaySaved { game_name, duration_ms, .. } => Some((game_name.as_str(), *duration_ms)),
        _ => None,
    });
    let (name, ms) = saved.unwrap_or_else(|| panic!("no clip: {told:?}"));
    assert_eq!(name, "Nightline GT");
    assert!((1900..2100).contains(&ms), "{ms}");
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn a_recording_that_cannot_go_on_ends_with_a_word_and_the_replay_does_not() {
    let mut stage = Stage::new(|_| {});
    let nightline = game(1, "Nightline GT");
    stage.see(playing(&nightline));
    let nightline = Subject::Game(nightline);
    let begin = |stage: &mut Stage| {
        stage.recorder.retry = Retry::default();
        stage.recorder.obey(PipelineCommand::ToggleManualRecord);
        assert_eq!(recording(stage), [true]);
        stage.film(&nightline, 2);
    };
    // While there is still room for the finished clip, not when nothing fits any more.
    begin(&mut stage);
    stage.recorder.look_after_recording();
    assert!(stage.recorder.is_recording());
    stage.recorder.folders.free_bytes = Some(1);
    stage.recorder.look_after_recording();
    assert!(!stage.recorder.is_recording());
    let drive = in_a_sentence(&drive_name(&stage.folder));
    let why = format!("The recording stopped at 0:00, because {drive} is almost full.");
    let ended = stage.light().problems[0].clone();
    assert_eq!(ended.code, "recording_ended");
    assert!(ended.text.starts_with(&why), "{}", ended.text);
    assert!(stage.recorder.has_footage());
    stage.wait_for_saves();
    assert_eq!(stage.light().problems[0].text, format!("{why} The part until then is saved."));
    let told: Vec<_> = stage.events.try_iter().collect();
    let count = |is_it: fn(&DaemonUiEvent) -> bool| told.iter().filter(|event| is_it(event)).count();
    assert_eq!(count(|e| matches!(e, DaemonUiEvent::ManualRecordToggled { recording: false })), 1);
    assert_eq!(count(|e| matches!(e, DaemonUiEvent::ReplaySaved { .. })), 1, "{told:?}");

    // A folder that nothing can be written to.
    let in_the_way = stage.folder.join("a file");
    std::fs::write(&in_the_way, "").unwrap();
    (stage.recorder.folders.recordings, stage.recorder.folders.free_bytes) = (in_the_way, None);
    begin(&mut stage);
    assert_eq!(stage.light().problems, [], "the next one begins without the old word");
    let deadline = Instant::now() + Duration::from_secs(20);
    while stage.recorder.is_recording() {
        assert!(Instant::now() < deadline, "it goes on for ever");
        thread::sleep(Duration::from_millis(1));
        stage.recorder.look_after_recording();
    }
    assert_eq!(recording(&stage), [false]);
    stage.wait_for_saves();
    let ended = stage.light().problems[0].clone();
    assert_eq!(ended.code, "recording_ended");
    assert!(ended.text.ends_with(". Nothing of it was recorded."), "{}", ended.text);

    // As long as nobody knows, nothing is promised.
    let ended = EndedByItself { why: "It stopped.".into(), outcome: Arc::default() };
    assert_eq!(ended.told().text, "It stopped. The part until then is being saved.");
    ended.outcome.set(Outcome::NotYet).unwrap();
    assert_eq!(ended.told().text, "It stopped. The part until then is not saved yet.");
    stage.end();
}

#[test]
fn a_recording_does_not_start_where_nothing_is_recorded() {
    let refused = |stage: &mut Stage| {
        stage.recorder.obey(PipelineCommand::ToggleManualRecord);
        assert!(!stage.recorder.is_recording());
        let told = stage.events.try_iter().find_map(|event| match event {
            DaemonUiEvent::PipelineError { message } => Some(message),
            _ => None,
        });
        told.unwrap()
    };
    let mut stage = Stage::new(|_| {});
    assert!(refused(&mut stage).contains("turn on \"Record the desktop too\" in Settings"));

    let nightline = game(1, "Nightline GT");
    let private = Look { private_window: Some("1Password".into()), ..playing(&nightline) };
    stage.see(private);
    assert_eq!(
        refused(&mut stage),
        "The recording did not start: 1Password is on screen, so nothing is recorded."
    );
    stage.see(Look { is_locked: true, ..playing(&nightline) });
    assert_eq!(refused(&mut stage), "The recording did not start: Windows is locked.");
    stage.see(playing(&nightline));
    stage.recorder.obey(PipelineCommand::SetPaused(true));
    assert!(refused(&mut stage).starts_with("The recording did not start: recording is paused. Choose"));
    stage.end();
}

#[test]
fn a_recording_can_be_stopped_while_nothing_is_recorded() {
    let nightline = game(1, "Nightline GT");
    let private = Look { private_window: Some("1Password".into()), ..playing(&nightline) };
    for hidden_by in [None, Some(private)] {
        let mut stage = Stage::new(|_| {});
        stage.see(playing(&nightline));
        stage.recorder.retry = Retry::default();
        stage.recorder.obey(PipelineCommand::ToggleManualRecord);
        stage.film(&Subject::Game(Arc::clone(&nightline)), 2);
        match hidden_by {
            Some(look) => stage.see(look),
            None => stage.recorder.obey(PipelineCommand::SetPaused(true)),
        }
        assert_eq!(recording(&stage), [true], "it goes on afterwards");
        stage.recorder.obey(PipelineCommand::ToggleManualRecord);
        assert!(!stage.recorder.is_recording());
        assert_eq!(recording(&stage), [false]);
        stage.end();
    }
}

/// In exclusive full screen Windows can stop handing out a game's window, and take the monitor
/// away from everyone who looks at it.
#[test]
fn a_game_that_nobody_gets_a_picture_of_is_told_with_what_helps() {
    let mut stage = Stage::new(|_| {});
    let minecraft = game(7, "Minecraft");
    let look = Look { game_fills_its_screen: true, ..playing(&minecraft) };
    let subject = Subject::Game(minecraft);
    stage.see(look.clone());
    stage.film(&subject, 9);
    let start = Instant::now();
    for step in 0..30 {
        let now = start + Duration::from_millis(100) * step;
        let ask = || Ok(Box::new(|| Beside::Taken) as Monitor);
        assert!(!stage.recorder.second_look.finds_it_stuck(Duration::from_secs(9), now, ask));
    }
    let light = stage.light();
    assert_eq!((light.lamp, light.title.as_str()), (Lamp::Stopped, "Not recording"));
    assert_eq!(light.problems[0].code, "screen_taken");
    assert!(light.line.ends_with("Choose borderless or windowed in the game's settings"), "{}", light.line);
    // It may be a menu that stands still: its window is recorded as before.
    assert_eq!(stage.recorder.source_of(&subject), Source::Window(1));

    // Once the monitor has shown that the game goes on, it is recorded in the window's place.
    stage.recorder.window_is_stuck(1);
    assert_eq!(stage.recorder.source_of(&subject), Source::MonitorOf(1));
    stage.see(look.clone());
    assert_eq!(stage.recorder.obstacle, None);
    // The whole screen shows more than the game.
    stage.see(Look { game_is_in_front: false, ..look });
    assert_eq!(stage.recorder.obstacle, Some(Obstacle::InBackground));
    stage.end();
}

#[test]
fn a_card_that_cannot_be_used_says_why_where_that_is_known() {
    let mut stage = Stage::new(|_| {});
    stage.see(playing(&game(1, "Nightline GT")));
    let told = |stage: &mut Stage, error: &str| {
        // The first try after a failure comes at once, and is not told.
        stage.recorder.failed(&anyhow!(error.to_string()));
        stage.recorder.failed(&anyhow!(error.to_string()));
        stage.light().problems[0].code.clone()
    };
    assert_eq!(told(&mut stage, "0x887A0005"), "card_lost");
    assert_eq!(told(&mut stage, lumaclip_encode::EVERY_ENCODER_IS_TAKEN), "encoder_taken");
    stage.end();
}

#[test]
fn a_change_that_would_empty_the_replay_waits_for_the_next_game() {
    let mut stage = Stage::new(|cfg| cfg.video.fps = 60);
    let nightline = game(1, "Nightline GT");
    stage.see(playing(&nightline));
    stage.film(&Subject::Game(nightline), 2);

    let mut cfg = stage.recorder.wanted.clone();
    cfg.video.fps = 120;
    cfg.buffer.replay_duration_secs = 30;
    cfg.audio.capture_mic_track = !cfg.audio.capture_mic_track;
    let mic = cfg.audio.capture_mic_track;
    stage.recorder.obey(PipelineCommand::UpdateConfig(Box::new(cfg)));
    assert_eq!(stage.recorder.cfg.video.fps, 60);
    assert_eq!(stage.recorder.cfg.audio.capture_mic_track, mic, "this one costs nothing");
    assert!(stage.recorder.has_footage());
    // What the light promises is what a save holds.
    assert_eq!(stage.light().target_secs, 120);

    stage.see(Look::default());
    stage.film(&Subject::Game(game(2, "Hades II")), 1);
    assert_eq!(stage.recorder.cfg.video.fps, 120);
    assert_eq!(stage.light().target_secs, 30);

    // With nothing to lose it is used at once.
    let mut empty = Stage::new(|cfg| cfg.video.fps = 60);
    let mut cfg = empty.recorder.wanted.clone();
    cfg.video.fps = 120;
    empty.recorder.obey(PipelineCommand::UpdateConfig(Box::new(cfg)));
    assert_eq!(empty.recorder.cfg.video.fps, 120);
    empty.end();
    stage.end();
}

#[test]
fn a_trial_does_not_take_the_place_of_a_closed_game() {
    let mut stage = Stage::new(|_| {});
    let nightline = game(1, "Nightline GT");
    stage.see(playing(&nightline));
    stage.film(&Subject::Game(nightline), 2);
    *stage.recorder.shared.trial_until.lock() = Some(Instant::now() + SECOND);
    stage.see(Look::default());
    stage.see(Look::default());
    assert_eq!(stage.light().lamp, Lamp::Closed);
    assert!(stage.recorder.subject(Instant::now()).is_none());

    assert!(stage.recorder.has_footage());

    // Half an hour later there is nothing left that could be lost.
    let later = Instant::now() + Duration::from_secs(31 * 60);
    stage.recorder.every_second(later);
    *stage.recorder.shared.trial_until.lock() = Some(later + SECOND);
    assert!(matches!(stage.recorder.subject(later), Some(Subject::Trial)));
    stage.end();
}

#[test]
fn a_trial_is_told_as_the_screen_and_ends_with_the_first_game() {
    let mut stage = Stage::new(|_| {});
    let nightline = game(1, "Nightline GT");
    *stage.recorder.shared.trial_until.lock() = Some(Instant::now() + SECOND);
    stage.see(Look::default());
    let subject = stage.recorder.subject(Instant::now()).unwrap();
    assert!(matches!(subject, Subject::Trial));
    assert_eq!(stage.recorder.source_of(&subject), Source::MainMonitor);
    stage.film(&subject, 2);
    let light = stage.light();
    assert_eq!((light.game, stage.recorder.shared.telemetry.read().active_game.clone()), (None, None));
    let session = stage.recorder.session.as_ref().unwrap();
    assert!(session.footage(Vec::new()).trial);

    // Its footage is of no use to anybody once a game is there.
    stage.see(playing(&nightline));
    assert!(stage.recorder.shared.trial_until.lock().is_none());
    assert!(!stage.recorder.has_footage());
    assert_eq!(stage.recorder.shared.telemetry.read().active_game, None);
    assert_eq!(stage.light().game.as_deref(), Some("Nightline GT"));
    assert_eq!(stage.recorder.shared.telemetry.read().active_game_exe.as_deref(), Some("Nightline GT.exe"));
    stage.end();
}

#[test]
fn what_a_private_window_shows_is_told_and_not_kept() {
    let mut stage = Stage::new(|cfg| cfg.video.allow_desktop_recording = true);
    let area = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
    let seen = |private: Option<&str>, clean_at_us| Look {
        area: Some(area),
        clean_at_us,
        private_window: private.map(str::to_string),
        ..Look::default()
    };
    stage.recorder.source = Some(Source::ChosenMonitor);
    stage.recorder.watch(Some(area));
    stage.recorder.reel.is_watched = true;
    let began_us = stage.clock_us;
    stage.recorder.begin_session(Subject::Desktop, Source::ChosenMonitor);
    stage.see(seen(None, began_us + 3_000_000));
    stage.film(&Subject::Desktop, 2);

    // Two more seconds, and 1Password comes up after the first of them.
    stage.film(&Subject::Desktop, 2);
    assert!(stage.recorder.reel.waits());
    stage.see(seen(Some("1Password"), began_us + 3_000_000));
    assert!(!stage.recorder.reel.waits());
    let light = stage.light();
    assert_eq!((light.lamp, light.title.as_str()), (Lamp::Hidden, "Hidden while 1Password is on screen"));
    assert_eq!(stage.recorder.shared.telemetry.read().state, RecorderState::PrivacyBlanked);
    stage.wait_until_written();
    assert_eq!(stage.recorder.reel.store.ready_secs(), 3, "what came before it stays");
    // A window that closes can be seen a moment longer.
    stage.see(seen(None, began_us + 3_000_000));
    assert_eq!(stage.recorder.patience, LOOK_AGAIN_EVERY);
    stage.end();
}

/// It can come and go many times a minute, and nobody has to be told anything about it.
#[test]
fn the_pointer_says_which_picture_costs_less_and_is_no_news() {
    let mut stage = Stage::new(|_| {});
    let hades = game(7, "Hades II");
    let look = |game_is_alone, pointer_is_seen| Look {
        game_is_alone,
        pointer_is_seen,
        ..playing(&hades)
    };
    stage.see(look(false, false));
    assert!(!stage.recorder.screen_costs_less());
    stage.recorder.has_news = false;
    stage.recorder.saw(look(true, true));
    assert!(!stage.recorder.has_news);
    assert!(stage.recorder.screen_costs_less());
    // The monitor's picture would have to be copied for it.
    stage.recorder.cfg.video.capture_cursor = true;
    assert!(!stage.recorder.screen_costs_less());

    stage.recorder.saw(Look { game_is_in_front: false, ..look(false, false) });
    assert!(stage.recorder.has_news);

    // What was found out about one game says nothing about the next one.
    stage.film(&Subject::Game(Arc::clone(&hades)), 1);
    stage.recorder.shortcut.give_up();
    stage.see(look(true, true));
    assert!(stage.recorder.shortcut.is_given_up);
    stage.see(Look::default());
    assert!(!stage.recorder.shortcut.is_given_up);
    stage.end();
}

/// Without a camera, as when it has been stopped and the last piece still waits for a look.
#[test]
fn what_comes_up_over_a_game_is_not_kept_of_its_screen() {
    let mut stage = Stage::new(|_| {});
    let hades = game(7, "Hades II");
    let (subject, began_us) = (Subject::Game(Arc::clone(&hades)), stage.clock_us);
    let area = Some(RECT { left: 0, top: 0, right: 1920, bottom: 1080 });
    let look = |game_is_alone, secs: i64| Look {
        area,
        game_is_alone,
        game_fills_its_screen: true,
        clean_at_us: began_us + secs * 1_000_000,
        ..playing(&hades)
    };
    stage.recorder.source = Some(Source::Window(1));
    stage.recorder.watch(None);
    assert!(stage.recorder.if_alone, "the monitor may take its place");
    stage.recorder.source = Some(Source::Screen(1));
    stage.recorder.watch(area);
    stage.recorder.reel.is_watched = true;
    stage.see(look(true, 2));
    stage.film(&subject, 4);
    assert!(stage.recorder.reel.waits(), "nobody has looked at the last two seconds");
    assert!(stage.light().problems.is_empty(), "nothing is missing: {:?}", stage.light().problems);

    // A message comes up after three of them. It is no obstacle: the window does not show it.
    stage.see(look(false, 3));
    stage.wait_until_written();
    assert!(!stage.recorder.reel.waits());
    assert_eq!(stage.recorder.reel.store.ready_secs(), 3);
    assert_eq!(stage.recorder.obstacle, None);
    assert_eq!(stage.recorder.source_of(&subject), Source::Window(1));

    // Another game comes up. It has the screen to itself, and that is not a picture of this one.
    stage.recorder.source = Some(Source::Screen(1));
    stage.see(look(true, 4));
    stage.film(&subject, 2);
    let nightline = Arc::new(Game { hwnd_raw: 2, ..(*game(8, "Nightline GT")).clone() });
    stage.see(Look { game: Some(nightline), ..look(true, 6) });
    stage.wait_until_written();
    assert!(!stage.recorder.reel.waits());
    assert_eq!(stage.recorder.reel.store.ready_secs(), 3, "nothing since the last look at this one");

    // Who wants the window gets nothing else, from now on.
    let mut cfg = stage.recorder.wanted.clone();
    cfg.video.always_the_window = true;
    stage.recorder.obey(PipelineCommand::UpdateConfig(Box::new(cfg)));
    stage.recorder.source = Some(Source::Window(1));
    stage.recorder.watch(None);
    assert!(!stage.recorder.if_alone);
    stage.end();
}

/// A game goes on behind the lock screen, and so do its sound and the microphone.
#[test]
fn nothing_is_recorded_while_windows_is_locked() {
    let hades = game(7, "Hades II");
    let open = Look { game_fills_its_screen: true, ..playing(&hades) };
    let locked = Look { is_locked: true, ..open.clone() };
    let of_the_game = [Source::Window(1), Source::Screen(1), Source::MonitorOf(1)];
    for source in of_the_game.into_iter().chain([Source::ChosenMonitor, Source::MainMonitor]) {
        assert_eq!(obstacle(source, &open, false), None);
        assert_eq!(obstacle(source, &locked, false), Some(Obstacle::Locked));
    }

    let mut stage = Stage::new(|_| {});
    let (subject, began_us) = (Subject::Game(hades), stage.clock_us);
    let at = |look: &Look, secs: i64| Look { clean_at_us: began_us + secs * 1_000_000, ..look.clone() };
    stage.recorder.source = Some(Source::Window(1));
    stage.see(at(&open, 0));
    stage.film(&subject, 4);
    stage.recorder.retry = Retry::default();
    stage.recorder.obey(PipelineCommand::ToggleManualRecord);
    // Windows is locked after the first of two more seconds.
    stage.film_into_the_open_piece();
    stage.film_into_the_open_piece();
    stage.see(at(&locked, 5));
    stage.wait_until_written();
    assert_eq!(stage.recorder.reel.store.ready_secs(), 5, "what came before it stays");
    let light = stage.light();
    assert_eq!((light.lamp, light.title.as_str()), (Lamp::Hidden, "Windows is locked"));
    assert_eq!(light.line, "the last 0:05 can still be saved");
    assert!(stage.recorder.is_recording(), "it goes on afterwards");

    // Nobody has to know what else is on a monitor that is not recorded any more. But whoever
    // chose it still has to be told of a private window there.
    let area = Some(RECT { left: 0, top: 0, right: 1920, bottom: 1080 });
    for (source, is_done) in [(Source::Screen(1), true), (Source::ChosenMonitor, false)] {
        stage.recorder.source = Some(source);
        stage.recorder.watch(area);
        stage.see(Look { area, game_is_alone: true, ..at(&locked, 5) });
        assert_eq!(stage.recorder.area.is_none(), is_done, "{source:?}");
    }
    stage.recorder.source = Some(Source::Window(1));
    stage.recorder.watch(None);

    stage.see(at(&open, 9));
    assert_eq!(stage.recorder.obstacle, None);
    assert_ne!(stage.light().title, "Windows is locked");
    stage.film(&subject, 1);
    let gaps = stage.recorder.session.as_ref().unwrap().footage(Vec::new()).gaps;
    assert_eq!(gaps.iter().map(|gap| gap.reason.as_str()).collect::<Vec<_>>(), ["Windows was locked"]);
    stage.end();
}

/// It stayed in the light when something else was in the way after unlocking: a monitor that
/// had been unplugged, for example. Then nobody was told that nothing is recorded.
#[test]
fn the_light_says_that_windows_is_locked_only_for_as_long_as_that_is_true() {
    let mut stage = Stage::new(|_| {});
    let nightline = game(1, "Nightline GT");
    let title = |stage: &mut Stage| stage.light().title;
    stage.recorder.source = Some(Source::Window(1));
    stage.see(playing(&nightline));
    stage.recorder.begin_session(Subject::Game(Arc::clone(&nightline)), Source::Window(1));
    stage.recorder.failed(&anyhow::Error::msg(NoPicture::LockScreen));
    assert_eq!(title(&mut stage), "Windows is locked");

    stage.see(Look { game_is_minimised: true, ..playing(&nightline) });
    assert_eq!(title(&mut stage), "Nightline GT is in the background");
    stage.see(playing(&nightline));

    let unplugged = anyhow::Error::msg(NoPicture::MonitorGone("The chosen monitor".into()));
    for _ in 0..4 {
        stage.recorder.failed(&unplugged);
        assert_ne!(title(&mut stage), "Windows is locked");
    }
    let light = stage.light();
    assert_eq!((light.lamp, light.title.as_str()), (Lamp::Stopped, "Not recording"));
    stage.end();
}

#[test]
fn a_moment_is_as_loud_as_the_settings_say() {
    // Levels in the settings of earlier versions count as the nearest of today's three.
    assert_eq!([-3.0, -9.0, -12.0, -15.0, -18.0, -40.0].map(loud_from), [-6.0, -6.0, -12.0, -12.0, -18.0, -18.0]);
}
