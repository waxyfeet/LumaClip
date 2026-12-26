//! What the status lamp says, and why.
//!
//! The recorder used to be judged by its own flags: it said "BUFFERING" as long as nobody
//! had told it otherwise, also when no frame had been written for a minute. Here it is
//! judged by what it has done: the recorder's threads leave time stamps in [`Vitals`]
//! (a frame was encoded, a piece reached the ring), and [`judge`] turns them, the settings
//! and the known failures into one [`RecorderHealth`]. The tray icon, the tooltip, the
//! window and the balloons all show that one.
//!
//! [`judge`] is called by whoever wants to know, never by the recorder's own loop: a loop
//! that hangs cannot say so.

use lumaclip_audio::LaneStatus;
use lumaclip_capture::NoPicture;
use lumaclip_core::{HealthFix, HealthProblem, Lamp, RecorderHealth};
use parking_lot::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Pictures come at least 24 times a second: this long without one is not a hiccup.
pub const NO_FRAME_IS_WRONG_AFTER: Duration = Duration::from_secs(3);
/// A piece is stored every 3 seconds; this is five of them.
pub const NO_PIECE_IS_WRONG_AFTER: Duration = Duration::from_secs(15);
/// The replay is stored in pieces of 3 seconds, so "all of it" is reached a little short.
const FULL_WITHIN_SECS: u32 = 3;
/// The one failure that leaves the recording itself alone.
pub const CLIPS_FOLDER_AWAY: &str = "clips_folder_away";

/// Everything [`judge`] looks at.
#[derive(Debug, Clone, Default)]
pub struct Facts {
    /// Instant Replay is switched on.
    pub enabled: bool,
    /// How long the replay gets with the settings in use.
    pub target_secs: u32,
    /// Seconds a save would really hold.
    pub ready_secs: u32,
    /// The game that is being recorded or should be.
    pub game: Option<String>,
    /// No game: the desktop is being recorded because the user asked for that.
    pub desktop: bool,
    /// The game whose footage is in the buffer although it is gone.
    pub closed_game: Option<String>,
    pub paused: bool,
    /// The private window that is hiding the recording ("1Password").
    pub private_window: Option<String>,
    /// Windows shows its lock screen, which no program may record.
    pub locked: bool,
    /// The game is minimised, or it is behind other windows and only the whole screen can be
    /// recorded for it.
    pub in_background: bool,
    /// Only the whole screen can be recorded for the game, and other windows can be seen
    /// beside it.
    pub in_a_window: bool,
    pub recording_secs: Option<u32>,
    /// For how long pictures should have been arriving; `None` while nothing is to be
    /// recorded.
    pub capturing_for: Option<Duration>,
    /// Since the last picture was encoded; `None`: none yet.
    pub since_frame: Option<Duration>,
    /// Since the last piece reached the buffer; `None`: none yet.
    pub since_piece: Option<Duration>,
    /// Known reasons why nothing is recorded or nothing can be saved, worst first.
    pub failures: Vec<HealthProblem>,
    /// Known things that are missing from the recording, worst first.
    pub missing: Vec<HealthProblem>,
}

/// "2:00", "12:05".
pub fn clock(secs: u32) -> String {
    format!("{}:{:02}", secs / 60, secs % 60)
}

/// `short` is what follows "last 2:00 ready, " ("without your voice").
pub fn problem(
    code: &str,
    short: &str,
    text: impl Into<String>,
    fix: Option<HealthFix>,
) -> HealthProblem {
    HealthProblem {
        code: code.into(),
        short: short.into(),
        text: text.into(),
        fix,
    }
}

/// Turns the facts into the one answer that is shown.
pub fn judge(f: &Facts) -> RecorderHealth {
    // A save begins with a whole picture, so it often holds a few seconds more than the
    // length that was chosen. Nobody asked for those: they are not counted.
    let ready_secs = f.ready_secs.min(f.target_secs);
    let mut health = RecorderHealth {
        ready_secs,
        target_secs: f.target_secs,
        recording_secs: f.recording_secs,
        ..Default::default()
    };
    let mut say = |lamp: Lamp, title: String, line: String, problems: Vec<HealthProblem>| {
        health.lamp = lamp;
        health.title = title;
        health.line = line;
        health.problems = problems;
    };
    let still_there = || match ready_secs {
        0 => None,
        secs => Some(format!("the last {} can still be saved", clock(secs))),
    };

    if !f.enabled {
        say(
            Lamp::Off,
            "Instant Replay is off".into(),
            "nothing is being recorded".into(),
            Vec::new(),
        );
        return health;
    }

    health.game = f.game.clone().or_else(|| f.closed_game.clone());
    health.frames_arrive = f.since_frame.is_some_and(|d| d < NO_FRAME_IS_WRONG_AFTER);
    let mut say = |lamp: Lamp, title: String, line: String, problems: Vec<HealthProblem>| {
        health.lamp = lamp;
        health.title = title;
        health.line = line;
        health.problems = problems;
    };

    // Standing still on purpose comes before everything that is wrong because of it.
    let stands_still = stands_still(f);
    let mut failures = f.failures.clone();
    // Who knows the cause need not be told that nothing comes.
    let is_explained = failures.iter().any(|p| p.code != CLIPS_FOLDER_AWAY);
    if let Some(running) = f.capturing_for.filter(|_| stands_still.is_none() && !is_explained) {
        let silent = |since: Option<Duration>, limit: Duration| {
            running >= limit && since.map_or(true, |d| d >= limit)
        };
        if silent(f.since_frame, NO_FRAME_IS_WRONG_AFTER) {
            let restart = Some(HealthFix::RestartRecorder);
            failures.insert(0, problem("no_frames", "", "No pictures are arriving.", restart));
        } else if silent(f.since_piece, NO_PIECE_IS_WRONG_AFTER) {
            let text = "The recorded pictures cannot be stored.";
            let restart = Some(HealthFix::RestartRecorder);
            failures.insert(0, problem("nothing_stored", "", text, restart));
        }
    }
    if let Some(worst) = failures.first() {
        // Nothing can be saved, or nothing is recorded: two different things to be told.
        let title = if worst.code == CLIPS_FOLDER_AWAY {
            "Clips cannot be saved"
        } else {
            "Not recording"
        };
        let line = worst.text.trim_end_matches('.').to_string();
        failures.extend(f.missing.iter().cloned());
        say(Lamp::Stopped, title.into(), line, failures);
        return health;
    }

    if let Some((title, what_next)) = stands_still {
        let line = still_there().unwrap_or_else(|| what_next.into());
        say(Lamp::Hidden, title, line, Vec::new());
        return health;
    }

    if let (None, Some(game)) = (f.capturing_for, &f.game) {
        say(Lamp::Waiting, game.clone(), "starting".into(), f.missing.clone());
        return health;
    }
    if f.capturing_for.is_none() {
        match (&f.closed_game, still_there()) {
            (Some(game), Some(line)) => {
                say(Lamp::Closed, format!("{game} has closed"), line, f.missing.clone())
            }
            _ => say(
                Lamp::Waiting,
                "Waiting for a game".into(),
                "starts by itself".into(),
                f.missing.clone(),
            ),
        }
        return health;
    }

    let title = match (&f.game, f.desktop) {
        (Some(game), _) => game.clone(),
        (None, _) => "Your screen".to_string(),
    };
    let full = ready_secs + FULL_WITHIN_SECS >= f.target_secs;
    let mut line = if full {
        format!("last {} ready", clock(f.target_secs))
    } else if ready_secs == 0 {
        format!("just started, filling up to {}", clock(f.target_secs))
    } else {
        format!("last {} ready, filling up to {}", clock(ready_secs), clock(f.target_secs))
    };
    if let Some(short) = f.missing.iter().map(|p| p.short.as_str()).find(|s| !s.is_empty()) {
        line = if ready_secs == 0 {
            format!("just started, {short}")
        } else {
            format!("last {} ready, {short}", clock(ready_secs))
        };
    }
    if let Some(secs) = f.recording_secs {
        line = format!("recording {}, {line}", clock(secs));
    }
    let lamp = if !f.missing.is_empty() {
        Lamp::Missing
    } else if full {
        Lamp::Recording
    } else {
        Lamp::Filling
    };
    say(lamp, title, line, f.missing.clone());
    health
}

/// Why nothing is recorded although nothing is wrong, and what comes next.
fn stands_still(f: &Facts) -> Option<(String, &'static str)> {
    const BY_ITSELF: &str = "starts again by itself";
    if f.paused {
        return Some(("Paused".into(), "nothing is being recorded"));
    }
    if f.locked {
        return Some(("Windows is locked".into(), BY_ITSELF));
    }
    if let Some(app) = &f.private_window {
        // The gaps of a play session are told from this form: "1Password was on screen".
        return Some((format!("Hidden while {app} is on screen"), BY_ITSELF));
    }
    let game = f.game.as_deref().unwrap_or("The game");
    if f.in_a_window {
        let title = format!("{game} does not fill the screen");
        return Some((title, "its window cannot be recorded by itself"));
    }
    f.in_background.then(|| (format!("{game} is in the background"), BY_ITSELF))
}

/// What is told when there is nothing that a save could hold.
pub fn nothing_to_save(f: &Facts) -> String {
    let health = judge(f);
    match health.lamp {
        Lamp::Off => "Instant Replay is off.".into(),
        Lamp::Hidden => format!("{}: nothing from the last {}.", health.title, clock(f.target_secs)),
        Lamp::Stopped => {
            let why = health.problems.first().map_or("", |p| p.text.as_str());
            format!("{}. {why}", health.title)
        }
        Lamp::Waiting if f.game.is_none() => {
            "Nothing recorded yet. LumaClip is waiting for a game.".into()
        }
        _ => "Nothing recorded yet.".into(),
    }
}

/// Why nothing is being recorded at this moment, as it can stand after "The recording did
/// not start: ".
pub fn why_not_now(f: &Facts) -> String {
    let game = f.game.as_deref().unwrap_or("the game");
    if !f.enabled {
        "Instant Replay is off.".into()
    } else if f.paused {
        "recording is paused. Choose \"Record again\" in LumaClip's menu next to the clock first.".into()
    } else if f.locked {
        "Windows is locked.".into()
    } else if let Some(app) = &f.private_window {
        format!("{app} is on screen, so nothing is recorded.")
    } else if f.in_a_window {
        format!("{game} does not fill the screen, and its window cannot be recorded by itself.")
    } else if f.in_background {
        format!("{game} is in the background.")
    } else if let Some(failure) = f.failures.iter().find(|p| p.code != CLIPS_FOLDER_AWAY) {
        failure.text.clone()
    } else if f.game.is_none() && !f.desktop {
        "no game is being recorded.".into()
    } else {
        "the recorder is only just starting.".into()
    }
}

/// Why the recorder could not start, or could not go on.
pub fn why_not_recording(error: &anyhow::Error) -> HealthProblem {
    if let Some(why) = error.downcast_ref::<NoPicture>() {
        let (code, fix) = match why {
            NoPicture::MonitorGone(_) => ("monitor_gone", Some(HealthFix::PictureSettings)),
            _ => ("screen_taken", None),
        };
        return problem(code, "", why.to_string(), fix);
    }
    if error.chain().any(|e| e.to_string() == lumaclip_encode::EVERY_ENCODER_IS_TAKEN) {
        let text = "Too many programs are using the graphics card's video encoder at the same time.";
        return problem("encoder_taken", "", text, None);
    }
    let text = format!("The picture cannot be recorded ({}).", error.root_cause());
    problem("capture_failed", "", text, Some(HealthFix::RestartRecorder))
}

/// What the sound tracks do not have, worst first.
pub fn missing_sound(lanes: &[LaneStatus]) -> Vec<HealthProblem> {
    let of = |name: &str| lanes.iter().find(|lane| lane.name == name && lane.problem.is_some());
    let told = |lane: Option<&LaneStatus>, code: &str, short: &str| {
        let text = lane?.problem.clone()?;
        Some(problem(code, short, text, Some(HealthFix::SoundSettings)))
    };
    // A track can also have another sound than the one it was meant for.
    let (game, mic) = (of("Game"), of("Microphone"));
    [
        if game.is_some_and(|lane| lane.recording) {
            told(game, "game_sound_mixed", "with other sound in the game's track")
        } else {
            told(game, "no_game_sound", "without the game's sound")
        },
        if mic.is_some_and(|lane| lane.recording) {
            told(mic, "other_microphone", "with another microphone")
        } else {
            told(mic, "no_microphone", "without your voice")
        },
        told(of("Voice"), "voice_missing", "without voice chat"),
        told(of("Other"), "no_other_sound", "without music and browser"),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// What the recorder's threads leave behind for [`judge`]. One per [`crate::RecorderHandle`],
/// shared by the capture thread, the ring's writer thread and the sound manager; it
/// outlives them, so a thread that has died is seen by the time stamp it no longer renews.
pub struct Vitals {
    born: Instant,
    /// Milliseconds since `born`, plus one; 0: never.
    last_frame: AtomicU64,
    last_piece: AtomicU64,
    capturing_since: AtomicU64,
    /// Ticks the recorder was too late for, so that a frame is missing.
    late_frames: AtomicU64,
    pub known: Mutex<Known>,
}

/// What is known by name rather than by the clock.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Known {
    /// How long the replay gets, when that is not what the settings say by now.
    pub target_secs: Option<u32>,
    pub game: Option<String>,
    pub desktop: bool,
    pub closed_game: Option<String>,
    pub paused: bool,
    pub private_window: Option<String>,
    pub locked: bool,
    pub in_background: bool,
    pub in_a_window: bool,
    pub recording_since: Option<Instant>,
    pub failures: Vec<HealthProblem>,
    pub missing: Vec<HealthProblem>,
}

impl Default for Vitals {
    fn default() -> Self {
        Self {
            born: Instant::now(),
            last_frame: AtomicU64::new(0),
            last_piece: AtomicU64::new(0),
            capturing_since: AtomicU64::new(0),
            late_frames: AtomicU64::new(0),
            known: Mutex::default(),
        }
    }
}

impl Vitals {
    fn now(&self) -> u64 {
        self.born.elapsed().as_millis() as u64 + 1
    }

    fn since(&self, stamp: &AtomicU64) -> Option<Duration> {
        match stamp.load(Ordering::Relaxed) {
            0 => None,
            at => Some(Duration::from_millis(self.now().saturating_sub(at))),
        }
    }

    pub fn frame_encoded(&self) {
        self.last_frame.store(self.now(), Ordering::Relaxed);
    }

    pub fn piece_stored(&self) {
        self.last_piece.store(self.now(), Ordering::Relaxed);
    }

    pub fn frames_missed(&self, n: u64) {
        self.late_frames.fetch_add(n, Ordering::Relaxed);
    }

    pub fn late_frames(&self) -> u64 {
        self.late_frames.load(Ordering::Relaxed)
    }

    /// Pictures should be arriving from now on (`true`), or no longer (`false`). Saying so
    /// again changes nothing: the clock runs from the first time.
    pub fn set_capturing(&self, on: bool) {
        if !on {
            self.capturing_since.store(0, Ordering::Relaxed);
        } else if self.capturing_since.load(Ordering::Relaxed) == 0 {
            self.last_frame.store(0, Ordering::Relaxed);
            self.last_piece.store(0, Ordering::Relaxed);
            self.capturing_since.store(self.now(), Ordering::Relaxed);
        }
    }

    pub fn facts(&self, enabled: bool, target_secs: u32, ready_secs: u32) -> Facts {
        let known = self.known.lock().clone();
        Facts {
            enabled,
            target_secs: known.target_secs.unwrap_or(target_secs),
            ready_secs,
            game: known.game,
            desktop: known.desktop,
            closed_game: known.closed_game,
            paused: known.paused,
            private_window: known.private_window,
            locked: known.locked,
            in_background: known.in_background,
            in_a_window: known.in_a_window,
            recording_secs: known.recording_since.map(|t| t.elapsed().as_secs() as u32),
            capturing_for: self.since(&self.capturing_since),
            since_frame: self.since(&self.last_frame),
            since_piece: self.since(&self.last_piece),
            failures: known.failures,
            missing: known.missing,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(s: u64) -> Option<Duration> {
        Some(Duration::from_secs(s))
    }

    /// A game is running and all is well.
    fn playing(ready_secs: u32) -> Facts {
        Facts {
            enabled: true,
            target_secs: 120,
            ready_secs,
            game: Some("Hades II".into()),
            capturing_for: secs(300),
            since_frame: Some(Duration::from_millis(16)),
            since_piece: secs(2),
            ..Default::default()
        }
    }

    fn says(f: &Facts) -> (Lamp, String, String) {
        let h = judge(f);
        (h.lamp, h.title, h.line)
    }

    fn is(lamp: Lamp, title: &str, line: &str) -> (Lamp, String, String) {
        (lamp, title.into(), line.into())
    }

    #[test]
    fn the_six_states_and_their_words() {
        assert_eq!(says(&playing(120)), is(Lamp::Recording, "Hades II", "last 2:00 ready"));
        // Stored in pieces of 3 seconds: 1:58 of 2:00 is all there is to have.
        assert_eq!(says(&playing(118)), is(Lamp::Recording, "Hades II", "last 2:00 ready"));
        // A save begins with a whole picture: a little more than was asked for. Every number
        // that is shown says what was asked for.
        assert_eq!(says(&playing(124)), is(Lamp::Recording, "Hades II", "last 2:00 ready"));
        assert_eq!(judge(&playing(124)).ready_secs, 120);
        assert_eq!(
            says(&playing(41)),
            is(Lamp::Filling, "Hades II", "last 0:41 ready, filling up to 2:00")
        );
        assert_eq!(says(&playing(0)), is(Lamp::Filling, "Hades II", "just started, filling up to 2:00"));

        let closed = Facts {
            game: None,
            closed_game: Some("Hades II".into()),
            capturing_for: None,
            ..playing(100)
        };
        assert_eq!(
            says(&closed),
            is(Lamp::Closed, "Hades II has closed", "the last 1:40 can still be saved")
        );
        assert_eq!(
            says(&Facts { ready_secs: 123, ..closed.clone() }),
            is(Lamp::Closed, "Hades II has closed", "the last 2:00 can still be saved")
        );
        // Once its footage is gone there is nothing left to say about that game.
        assert_eq!(
            says(&Facts { ready_secs: 0, ..closed }),
            is(Lamp::Waiting, "Waiting for a game", "starts by itself")
        );
        let no_voice = Facts {
            missing: vec![problem("no_microphone", "without your voice", "The microphone was unplugged.", Some(HealthFix::SoundSettings))],
            ..playing(120)
        };
        assert_eq!(
            says(&no_voice),
            is(Lamp::Missing, "Hades II", "last 2:00 ready, without your voice")
        );
        assert_eq!(judge(&no_voice).problems[0].code, "no_microphone");
        assert_eq!(
            says(&Facts { enabled: false, ..playing(120) }),
            is(Lamp::Off, "Instant Replay is off", "nothing is being recorded")
        );
    }

    #[test]
    fn a_recorder_that_only_claims_to_record_is_found_out() {
        // No picture for 3 seconds, or none at all since the start.
        for since_frame in [secs(3), None] {
            let h = judge(&Facts { since_frame, ..playing(120) });
            assert_eq!((h.lamp, h.title.as_str()), (Lamp::Stopped, "Not recording"));
            assert_eq!(h.problems[0].code, "no_frames");
            assert!(!h.frames_arrive);
        }
        // It has only just been started: that is not yet a fault.
        let started = Facts { capturing_for: secs(2), since_frame: None, since_piece: None, ..playing(0) };
        assert_eq!(judge(&started).lamp, Lamp::Filling);
        // Pictures arrive and none of them reaches the buffer.
        let h = judge(&Facts { since_piece: secs(15), ..playing(120) });
        assert_eq!((h.lamp, h.problems[0].code.as_str()), (Lamp::Stopped, "nothing_stored"));
        assert!(h.frames_arrive);
    }

    #[test]
    fn a_known_failure_is_named() {
        let away = problem("clips_folder_away", "", "Drive D: is not connected.", Some(HealthFix::ClipsFolder));
        assert_eq!(
            says(&Facts { failures: vec![away.clone()], ..playing(120) }),
            is(Lamp::Stopped, "Clips cannot be saved", "Drive D: is not connected")
        );
        // Also with no game running: better now than after the first save.
        let waiting = Facts { game: None, capturing_for: None, failures: vec![away.clone()], ..playing(0) };
        assert_eq!(judge(&waiting).lamp, Lamp::Stopped);

        // It is not why no pictures come, so that is told as well, and first. A failure that
        // is the cause stands alone.
        let codes = |failures: Vec<HealthProblem>| {
            let h = judge(&Facts { failures, since_frame: None, ..playing(120) });
            h.problems.into_iter().map(|p| p.code).collect::<Vec<_>>()
        };
        assert_eq!(codes(vec![away.clone()]), ["no_frames", "clips_folder_away"]);
        let taken = problem("encoder_taken", "", "Too many programs are using it.", None);
        assert_eq!(codes(vec![taken, away]), ["encoder_taken", "clips_folder_away"]);
    }

    #[test]
    fn a_game_whose_recording_has_not_begun_is_not_waited_for() {
        let found = Facts { capturing_for: None, since_frame: None, since_piece: None, ..playing(0) };
        assert_eq!(says(&found), is(Lamp::Waiting, "Hades II", "starting"));
    }

    #[test]
    fn an_empty_save_says_why() {
        let quiet = Facts { since_frame: None, since_piece: None, capturing_for: None, ..playing(0) };
        let waiting = Facts { game: None, ..quiet.clone() };
        let private = Facts { private_window: Some("1Password".into()), ..quiet.clone() };
        let hidden = "Hidden while 1Password is on screen: nothing from the last 2:00.";
        let away = problem("monitor_gone", "", "DELL AW3423DW is switched off or not connected.", None);
        for (facts, told) in [
            (Facts { enabled: false, ..quiet.clone() }, "Instant Replay is off."),
            (quiet.clone(), "Nothing recorded yet."),
            (waiting, "Nothing recorded yet. LumaClip is waiting for a game."),
            (private, hidden),
            (Facts { paused: true, ..quiet.clone() }, "Paused: nothing from the last 2:00."),
            (
                Facts { failures: vec![away], ..quiet },
                "Not recording. DELL AW3423DW is switched off or not connected.",
            ),
        ] {
            assert_eq!(nothing_to_save(&facts), told);
        }
    }

    #[test]
    fn a_key_that_cannot_work_now_is_told_why() {
        let none = Facts { enabled: true, ..Default::default() };
        assert_eq!(why_not_now(&none), "no game is being recorded.");
        let paused = why_not_now(&Facts { paused: true, ..none.clone() });
        assert!(paused.starts_with("recording is paused. Choose \"Record again\""), "{paused}");
        assert_eq!(why_not_now(&Facts { desktop: true, ..none }), "the recorder is only just starting.");
        assert_eq!(why_not_now(&Facts { locked: true, ..playing(9) }), "Windows is locked.");
        let behind = Facts { in_background: true, ..playing(9) };
        assert_eq!(why_not_now(&behind), "Hades II is in the background.");
    }

    #[test]
    fn a_start_that_failed_is_told_in_the_users_words() {
        let gone = anyhow::anyhow!("0x887A0002").context(NoPicture::MonitorGone("DELL AW3423DW".into()));
        let told = why_not_recording(&gone.context("Failed to start"));
        assert_eq!(told.code, "monitor_gone");
        assert_eq!(told.text, "DELL AW3423DW is switched off or not connected.");
        let told = why_not_recording(&anyhow::Error::msg(NoPicture::ExclusiveAccess));
        assert_eq!(told.code, "screen_taken");
        assert_eq!(
            told.text,
            "LumaClip gets no picture of this game. Choose borderless or windowed in the game's settings."
        );
        let taken = anyhow::anyhow!("{}", lumaclip_encode::EVERY_ENCODER_IS_TAKEN);
        assert_eq!(why_not_recording(&taken).code, "encoder_taken");
        let other = anyhow::anyhow!("out of memory").context("Failed to create a texture");
        let told = why_not_recording(&other);
        assert_eq!(told.code, "capture_failed");
        assert_eq!(told.text, "The picture cannot be recorded (out of memory).");
    }

    #[test]
    fn a_sound_track_that_lacks_something_is_told() {
        let lane = |name: &str, recording: bool, problem: Option<&str>| LaneStatus {
            name: name.into(),
            recording,
            problem: problem.map(str::to_string),
            ..Default::default()
        };
        let all_well = [
            lane("Game", true, None),
            // Nobody is in a call: that is no fault.
            lane("Voice", false, None),
            lane("Microphone", true, None),
        ];
        assert_eq!(missing_sound(&all_well), []);
        let told = missing_sound(&[
            lane("Game", true, Some("The whole PC is recorded instead.")),
            lane("Voice", false, Some("The sound of Discord cannot be recorded.")),
            lane("Microphone", false, Some("No microphone is connected.")),
        ]);
        let codes: Vec<&str> = told.iter().map(|p| p.code.as_str()).collect();
        assert_eq!(codes, ["game_sound_mixed", "no_microphone", "voice_missing"]);
        assert_eq!(told[1].text, "No microphone is connected.");
        let h = judge(&Facts { missing: told[1..].to_vec(), ..playing(120) });
        assert_eq!((h.lamp, h.line.as_str()), (Lamp::Missing, "last 2:00 ready, without your voice"));
    }

    #[test]
    fn standing_still_on_purpose_is_not_a_fault() {
        let quiet = Facts { since_frame: secs(60), since_piece: secs(60), ..playing(72) };
        assert_eq!(
            says(&Facts { paused: true, ..quiet.clone() }),
            is(Lamp::Hidden, "Paused", "the last 1:12 can still be saved")
        );
        assert_eq!(
            says(&Facts { private_window: Some("1Password".into()), ready_secs: 0, ..quiet.clone() }),
            is(Lamp::Hidden, "Hidden while 1Password is on screen", "starts again by itself")
        );
        assert_eq!(
            says(&Facts { locked: true, ready_secs: 0, ..quiet.clone() }),
            is(Lamp::Hidden, "Windows is locked", "starts again by itself")
        );
        assert_eq!(
            says(&Facts { in_background: true, ..quiet.clone() }),
            is(Lamp::Hidden, "Hades II is in the background", "the last 1:12 can still be saved")
        );
        let windowed = Facts { in_a_window: true, ready_secs: 0, ..quiet };
        assert_eq!(
            says(&windowed),
            is(
                Lamp::Hidden,
                "Hades II does not fill the screen",
                "its window cannot be recorded by itself"
            )
        );
    }

    #[test]
    fn a_manual_recording_is_in_the_line() {
        let h = judge(&Facts { recording_secs: Some(760), ..playing(120) });
        assert_eq!(h.line, "recording 12:40, last 2:00 ready");
        assert_eq!(h.lamp, Lamp::Recording);
    }

    #[test]
    fn the_clock_of_a_capture_runs_from_its_first_start() {
        let v = Vitals::default();
        assert!(v.facts(true, 60, 0).capturing_for.is_none());
        v.frame_encoded();
        v.set_capturing(true);
        let first = v.capturing_since.load(Ordering::Relaxed);
        // A frame from before this capture says nothing about it.
        assert!(v.facts(true, 60, 0).since_frame.is_none());
        v.frame_encoded();
        v.set_capturing(true);
        assert_eq!(v.capturing_since.load(Ordering::Relaxed), first);
        assert!(v.facts(true, 60, 0).since_frame.is_some());
        v.set_capturing(false);
        assert!(v.facts(true, 60, 0).capturing_for.is_none());
    }
}
