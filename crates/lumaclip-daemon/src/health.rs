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

/// Everything [`judge`] looks at.
#[derive(Debug, Clone, Default)]
pub struct Facts {
    /// Instant Replay is switched on.
    pub enabled: bool,
    /// The length the user chose.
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
    let mut health = RecorderHealth {
        ready_secs: f.ready_secs,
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
    let still_there = || match f.ready_secs {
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
    let hidden = f.paused || f.private_window.is_some();
    let mut failures = f.failures.clone();
    if let Some(running) = f.capturing_for.filter(|_| !hidden) {
        let silent = |since: Option<Duration>, limit: Duration| {
            running >= limit && since.map_or(true, |d| d >= limit)
        };
        if silent(f.since_frame, NO_FRAME_IS_WRONG_AFTER) {
            failures.push(problem(
                "no_frames",
                "",
                "No pictures are arriving.",
                Some(HealthFix::RestartRecorder),
            ));
        } else if silent(f.since_piece, NO_PIECE_IS_WRONG_AFTER) {
            failures.push(problem(
                "nothing_stored",
                "",
                "The recording cannot be written to the replay buffer.",
                Some(HealthFix::RestartRecorder),
            ));
        }
    }
    if let Some(worst) = failures.first() {
        // Nothing can be saved, or nothing is recorded: two different things to be told.
        let title = if worst.code == "clips_folder_away" {
            "Clips cannot be saved"
        } else {
            "Not recording"
        };
        let line = worst.text.trim_end_matches('.').to_string();
        failures.extend(f.missing.iter().cloned());
        say(Lamp::Stopped, title.into(), line, failures);
        return health;
    }

    if hidden {
        let (title, why) = match (&f.private_window, f.paused) {
            (_, true) => ("Paused".to_string(), "nothing is being recorded".to_string()),
            (Some(app), false) => (format!("Hidden while {app} is on screen"), "starts again by itself".into()),
            (None, false) => unreachable!("hidden is one of the two"),
        };
        let line = still_there().unwrap_or(why);
        say(Lamp::Hidden, title, line, Vec::new());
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
    let full = f.ready_secs + FULL_WITHIN_SECS >= f.target_secs;
    let mut line = if full {
        format!("last {} ready", clock(f.target_secs))
    } else if f.ready_secs == 0 {
        format!("just started, filling up to {}", clock(f.target_secs))
    } else {
        format!("last {} ready, filling up to {}", clock(f.ready_secs), clock(f.target_secs))
    };
    if let Some(short) = f.missing.iter().map(|p| p.short.as_str()).find(|s| !s.is_empty()) {
        line = if f.ready_secs == 0 {
            format!("just started, {short}")
        } else {
            format!("last {} ready, {short}", clock(f.ready_secs.min(f.target_secs)))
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
#[derive(Debug, Clone, Default)]
pub struct Known {
    pub game: Option<String>,
    pub desktop: bool,
    pub closed_game: Option<String>,
    pub paused: bool,
    pub private_window: Option<String>,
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
            target_secs,
            ready_secs,
            game: known.game,
            desktop: known.desktop,
            closed_game: known.closed_game,
            paused: known.paused,
            private_window: known.private_window,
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
        assert_eq!(says(&playing(124)), is(Lamp::Recording, "Hades II", "last 2:00 ready"));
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
        let waiting = Facts { game: None, capturing_for: None, failures: vec![away], ..playing(0) };
        assert_eq!(judge(&waiting).lamp, Lamp::Stopped);
    }

    #[test]
    fn standing_still_on_purpose_is_not_a_fault() {
        let quiet = Facts { since_frame: secs(60), since_piece: secs(60), ..playing(72) };
        assert_eq!(
            says(&Facts { paused: true, ..quiet.clone() }),
            is(Lamp::Hidden, "Paused", "the last 1:12 can still be saved")
        );
        assert_eq!(
            says(&Facts { private_window: Some("1Password".into()), ready_secs: 0, ..quiet }),
            is(Lamp::Hidden, "Hidden while 1Password is on screen", "starts again by itself")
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
