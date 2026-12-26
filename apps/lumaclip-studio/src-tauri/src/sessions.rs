//! Writes down when which game was played and which parts of it were not recorded: the
//! Library says so above the clips of the last evening.
//!
//! [`look`] reads the recorder's status, [`Tracker`] decides what it means for the session,
//! and the thread of [`spawn`] adds the clock and the catalogue. The same thread sees to it
//! that the clips from before are listed under the same game ([`name_older_clips`]).

use crate::*;
use chrono::{DateTime, TimeDelta, Utc};
use lumaclip_core::Lamp;
use lumaclip_daemon::game_detect::is_name_for_every_clip;
use parking_lot::Mutex;
use std::sync::mpsc::Sender;
use std::time::Duration;

/// How often the recorder's status is looked at. One look copies a struct.
const LOOK_EVERY: Duration = Duration::from_secs(2);
/// A game that is back within this time goes on with its session.
const GONE_AFTER: TimeDelta = TimeDelta::minutes(5);
/// Less is no gap: the recorder starts anew when a game changes the display mode.
const SHORTEST_GAP: TimeDelta = TimeDelta::seconds(5);
const WRITE_EVERY: TimeDelta = TimeDelta::seconds(60);
/// So long between two looks only when the PC slept.
const SLEPT_AFTER: TimeDelta = TimeDelta::seconds(30);
/// How often Windows is asked for the running programs, while the recorder cannot say
/// whether the game is still there.
const ASK_WINDOWS_EVERY: Duration = Duration::from_secs(20);

/// A game as the recorder names it.
#[derive(Debug, Clone, PartialEq)]
struct Game {
    name: String,
    exe: String,
    path: Option<String>,
}

impl Game {
    /// The program decides and not the name, which can be the title of the window and
    /// change in the middle of a game.
    fn is(&self, other: &Game) -> bool {
        match (&self.path, &other.path) {
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
            _ => self.exe.eq_ignore_ascii_case(&other.exe),
        }
    }
}

/// What one look at the recorder shows.
#[derive(Debug, Clone, PartialEq)]
enum Seen {
    Recorded(Game),
    /// Nothing of a game is being recorded, and why, in the words the user reads. The game
    /// is named when it is there all the same.
    NotRecorded { game: Option<Game>, why: String },
}

impl Seen {
    fn game(&self) -> Option<&Game> {
        match self {
            Seen::Recorded(game) => Some(game),
            Seen::NotRecorded { game, .. } => game.as_ref(),
        }
    }
}

/// `still_runs` is asked when the recorder is off or has failed and so cannot say whether
/// the game of the session is still there.
fn look(status: &DaemonTelemetry, still_runs: impl FnOnce() -> Option<Game>) -> Seen {
    let health = &status.health;
    let mut game = status
        .active_game
        .clone()
        .map(|name| Game {
            name,
            exe: status.active_game_exe.clone().unwrap_or_default(),
            path: status.active_game_path.clone(),
        })
        // This is how the recorder names the desktop.
        .filter(|game| !game.exe.eq_ignore_ascii_case("explorer.exe"));
    let recorded = match health.lamp {
        Lamp::Filling | Lamp::Recording | Lamp::Missing => true,
        // Also "Clips cannot be saved", while the buffer goes on being filled.
        Lamp::Stopped => health.frames_arrive && !health.problems.iter().any(|p| p.code == "nothing_stored"),
        Lamp::Off | Lamp::Waiting | Lamp::Closed | Lamp::Hidden => false,
    };
    if recorded {
        if let Some(game) = game {
            return Seen::Recorded(game);
        }
    } else if game.is_none() && matches!(health.lamp, Lamp::Off | Lamp::Stopped) {
        game = still_runs();
    }
    let why = match health.lamp {
        _ if game.is_none() => "The game was closed".into(),
        Lamp::Off => "Instant Replay was off".into(),
        Lamp::Hidden => why_hidden(&health.title),
        _ => "The recorder had stopped".into(),
    };
    Seen::NotRecorded { game, why }
}

/// "Hidden while 1Password is on screen", told afterwards.
fn why_hidden(title: &str) -> String {
    let others = [
        ("Windows is locked", "Windows was locked"),
        (" is in the background", "The game was in the background"),
        (" does not fill the screen", "The game did not fill the screen"),
    ];
    if let Some((_, why)) = others.iter().find(|(ending, _)| title.ends_with(ending)) {
        return (*why).into();
    }
    match title.strip_prefix("Hidden while ").and_then(|rest| rest.strip_suffix(" is on screen")) {
        Some(app) => match app.strip_prefix("a ") {
            Some(unnamed) => format!("A {unnamed} was on screen"),
            None => format!("{app} was on screen"),
        },
        None => "Paused".into(),
    }
}

/// What has to be done in the catalogue.
#[derive(Debug, Clone, PartialEq)]
enum Change {
    Write(PlaySession),
    /// It is over: written for the last time, or forgotten when it was too short.
    End(PlaySession),
}

/// Keeps the one session under way.
struct Tracker {
    open: Option<Open>,
}

struct Open {
    game: Game,
    /// `ended_at` is the last look that saw the game; `gaps` are the finished ones.
    session: PlaySession,
    /// The gap under way (its `to` means nothing yet).
    gap: Option<SessionGap>,
    looked_at: DateTime<Utc>,
    written_at: DateTime<Utc>,
    /// A gap has ended since the session was written.
    gap_ended: bool,
}

impl Tracker {
    fn observe(&mut self, now: DateTime<Utc>, seen: Seen) -> Vec<Change> {
        let mut changes = Vec::new();
        if let Some(mut open) = self.open.take() {
            if open.goes_on(now, &seen) {
                if open.gap_ended || now - open.written_at >= WRITE_EVERY {
                    changes.push(Change::Write(open.so_far()));
                    open.written_at = now;
                    open.gap_ended = false;
                }
                self.open = Some(open);
            } else {
                changes.push(Change::End(open.so_far()));
            }
        }
        if self.open.is_none() {
            if let Seen::Recorded(game) = seen {
                let open = Open::begin(now, game);
                changes.push(Change::Write(open.so_far()));
                self.open = Some(open);
            }
        }
        changes
    }
}

impl Open {
    fn begin(now: DateTime<Utc>, game: Game) -> Self {
        Self {
            session: PlaySession {
                id: Uuid::new_v4().to_string(),
                game_name: game.name.clone(),
                game_exe: game.exe.clone(),
                started_at: now,
                ended_at: now,
                gaps: Vec::new(),
            },
            game,
            gap: None,
            looked_at: now,
            written_at: now,
            gap_ended: false,
        }
    }

    /// Takes one look in. `false`: the session is over and this look is not part of it.
    fn goes_on(&mut self, now: DateTime<Utc>, seen: &Seen) -> bool {
        let game = seen.game();
        if game.is_some_and(|game| !game.is(&self.game)) || now - self.session.ended_at >= GONE_AFTER {
            return false;
        }
        // The clock was set back. By a little: it stands still until it has caught up.
        if now < self.looked_at - SLEPT_AFTER {
            return false;
        }
        let now = now.max(self.looked_at);
        if now - self.looked_at >= SLEPT_AFTER {
            self.not_recorded_since(self.looked_at, "The PC was asleep");
            self.looked_at = now;
        }
        match seen {
            Seen::Recorded(_) => {
                if let Some(gap) = self.gap.take() {
                    self.end_gap(gap, now);
                }
            }
            Seen::NotRecorded { why, .. } => self.not_recorded_since(self.looked_at, why),
        }
        if game.is_some() {
            self.session.ended_at = now;
        }
        self.looked_at = now;
        true
    }

    fn not_recorded_since(&mut self, since: DateTime<Utc>, why: &str) {
        let from = match self.gap.take() {
            Some(gap) if gap.reason != why && since - gap.from >= SHORTEST_GAP => {
                self.end_gap(gap, since);
                since
            }
            // The same reason still, or one that was over before it was worth telling.
            Some(gap) => gap.from,
            None => since,
        };
        self.gap = Some(SessionGap { from, to: from, reason: why.into() });
    }

    fn end_gap(&mut self, gap: SessionGap, to: DateTime<Utc>) {
        if to - gap.from >= SHORTEST_GAP {
            self.session.gaps.push(SessionGap { to, ..gap });
            self.gap_ended = true;
        }
    }

    /// The session as far as it is known, with the gap under way. While the game is gone,
    /// the session ends where it was last seen, and so do the gaps.
    fn so_far(&self) -> PlaySession {
        let mut session = self.session.clone();
        let end = session.ended_at;
        session.gaps.extend(self.gap.clone().map(|gap| SessionGap { to: end, ..gap }));
        session.gaps.retain_mut(|gap| {
            gap.to = gap.to.min(end);
            gap.to - gap.from >= SHORTEST_GAP
        });
        session
    }
}

/// The tracker and where it writes. One for the whole program: the panel behind the light
/// asks for the session ([`current`]) and quitting ends it ([`finish`]).
struct Keeper {
    tracker: Tracker,
    db_file: PathBuf,
}

static KEEPER: Mutex<Option<Keeper>> = Mutex::new(None);

/// Starts the thread that looks at the recorder's status every few seconds and keeps the
/// session under way up to date in the catalogue.
pub(crate) fn spawn(
    recorder: Arc<RecorderHandle>,
    paths: &LumaClipPaths,
    ui_tx: Sender<DaemonUiEvent>,
    shutting_down: Arc<AtomicBool>,
) {
    let db_file = paths.db_file.clone();
    let _ = std::thread::Builder::new()
        .name("lumaclip-sessions".into())
        .spawn(move || {
            match ClipCatalog::open(&db_file).and_then(|cat| cat.tidy_sessions(Utc::now())) {
                Ok(0) => {}
                Ok(forgotten) => tracing::info!("Forgot {forgotten} old or very short play session(s)"),
                Err(e) => tracing::warn!("Could not tidy the play sessions: {e:#}"),
            }
            *KEEPER.lock() = Some(Keeper { tracker: Tracker { open: None }, db_file: db_file.clone() });
            let mut programs = Programs::default();
            let mut named = Vec::new();
            while !shutting_down.load(Ordering::Acquire) {
                let status = recorder.telemetry_snapshot();
                let game = KEEPER.lock().as_ref().and_then(|k| Some(k.tracker.open.as_ref()?.game.clone()));
                let seen = look(&status, || game.filter(|game| programs.is_running(&game.exe)));
                let game = seen.game().cloned();
                let changes = match KEEPER.lock().as_mut() {
                    Some(keeper) => keeper.tracker.observe(Utc::now(), seen),
                    // LumaClip is quitting.
                    None => return,
                };
                write(&db_file, &changes);
                if let Some(game) = game.filter(|game| !named.contains(game)) {
                    name_older_clips(&db_file, &game, &ui_tx);
                    named.push(game);
                }
                std::thread::sleep(LOOK_EVERY);
            }
            finish();
        });
}

/// The session under way, for the panel behind the light. A game that has just closed is
/// still in it: it may come back.
pub(crate) fn current() -> Option<PlaySession> {
    KEEPER.lock().as_ref()?.tracker.open.as_ref().map(Open::so_far)
}

/// LumaClip quits: writes down how far the session got. The second call does nothing.
pub(crate) fn finish() {
    let Some(keeper) = KEEPER.lock().take() else {
        return;
    };
    // Not `End`: the clip that makes a short session worth keeping may not be in the
    // catalogue yet. The next start decides that.
    let last = keeper.tracker.open.map(|open| Change::Write(open.so_far()));
    write(&keeper.db_file, last.as_slice());
}

fn write(db_file: &Path, changes: &[Change]) {
    if changes.is_empty() {
        return;
    }
    let written = ClipCatalog::open(db_file).and_then(|cat| {
        changes.iter().try_for_each(|change| match change {
            Change::Write(session) => cat.save_session(session),
            Change::End(session) => cat.end_session(session).map(drop),
        })
    });
    if let Err(e) = written {
        tracing::warn!("Could not write down the play session: {e:#}");
    }
}

/// Up to version 1.2.1 a game was called what its window was called. Where the files of its
/// store say its name now, its clips from then take that name: otherwise the Library would
/// have the game twice.
fn name_older_clips(db_file: &Path, game: &Game, ui_tx: &Sender<DaemonUiEvent>) {
    if !game.path.as_ref().is_some_and(|path| is_name_for_every_clip(&game.name, &game.exe, path)) {
        return;
    }
    match ClipCatalog::open(db_file).and_then(|cat| cat.name_older_clips(&game.exe, &game.name)) {
        Ok(0) => {}
        Ok(clips) => {
            tracing::info!("{clips} older clip(s) have got the name that a store gives their game");
            let _ = ui_tx.send(DaemonUiEvent::LibraryChanged { removed: 0 });
        }
        Err(e) => tracing::warn!("Could not give older clips the name of their game: {e:#}"),
    }
}

/// Which programs are running. Keeps the answer for a while.
#[derive(Default)]
struct Programs {
    asked: Option<(Instant, String, bool)>,
}

impl Programs {
    fn is_running(&mut self, exe: &str) -> bool {
        match &self.asked {
            Some((at, of, answer)) if of == exe && at.elapsed() < ASK_WINDOWS_EVERY => *answer,
            _ => {
                let running = lumaclip_audio::process_tree::snapshot_processes()
                    .is_ok_and(|all| all.values().any(|p| p.exe_name.eq_ignore_ascii_case(exe)));
                self.asked = Some((Instant::now(), exe.to_string(), running));
                running
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumaclip_daemon::health::{judge, problem, Facts};

    fn at(secs: i64) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-03-14T20:00:00Z").unwrap().to_utc() + TimeDelta::seconds(secs)
    }

    fn game(name: &str, path: &str) -> Game {
        Game {
            name: name.into(),
            exe: path.rsplit('\\').next().unwrap().into(),
            path: path.contains('\\').then(|| path.into()),
        }
    }

    fn hades() -> Game {
        game("Hades II", r"D:\Games\Hades II\Hades2.exe")
    }

    fn recorded() -> Seen {
        Seen::Recorded(hades())
    }

    fn but(why: &str) -> Seen {
        Seen::NotRecorded { game: Some(hades()), why: why.into() }
    }

    fn closed() -> Seen {
        Seen::NotRecorded { game: None, why: "The game was closed".into() }
    }

    /// Looks every 2 seconds, as the thread does. `what[n]` is seen from its second on.
    struct Evening {
        tracker: Tracker,
        now: i64,
        changes: Vec<(i64, Change)>,
    }

    impl Evening {
        fn new() -> Self {
            Self { tracker: Tracker { open: None }, now: 0, changes: Vec::new() }
        }

        fn see(mut self, seen: Seen, until: i64) -> Self {
            while self.now < until {
                self.look(seen.clone());
                self.now += 2;
            }
            self
        }

        fn look(&mut self, seen: Seen) {
            let changes = self.tracker.observe(at(self.now), seen);
            self.changes.extend(changes.into_iter().map(|c| (self.now, c)));
        }

        fn so_far(&self) -> PlaySession {
            self.tracker.open.as_ref().expect("a session is under way").so_far()
        }

        fn ended(&self) -> Vec<&PlaySession> {
            self.changes
                .iter()
                .filter_map(|(_, c)| match c {
                    Change::End(session) => Some(session),
                    Change::Write(_) => None,
                })
                .collect()
        }

        fn written_at(&self) -> Vec<i64> {
            self.changes.iter().map(|(now, _)| *now).collect()
        }
    }

    fn gaps(session: &PlaySession) -> Vec<(i64, i64, &str)> {
        let secs = |t: DateTime<Utc>| (t - at(0)).num_seconds();
        session.gaps.iter().map(|g| (secs(g.from), secs(g.to), g.reason.as_str())).collect()
    }

    #[test]
    fn a_session_begins_with_the_first_moment_that_is_recorded() {
        let e = Evening::new().see(closed(), 10).see(but("Paused"), 20);
        assert!(e.changes.is_empty() && e.tracker.open.is_none());
        let e = e.see(recorded(), 40);
        let s = e.so_far();
        assert_eq!((s.started_at, s.ended_at), (at(20), at(38)));
        assert_eq!((s.game_name.as_str(), s.game_exe.as_str()), ("Hades II", "Hades2.exe"));
        assert_eq!(e.written_at(), [20]);
    }

    #[test]
    fn a_game_that_comes_back_within_five_minutes_goes_on_with_its_session() {
        let e = Evening::new().see(recorded(), 100).see(closed(), 390).see(recorded(), 500);
        let s = e.so_far();
        assert!(e.ended().is_empty());
        assert_eq!((s.started_at, s.ended_at), (at(0), at(498)));
        assert_eq!(gaps(&s), [(98, 390, "The game was closed")]);
    }

    #[test]
    fn a_game_that_stays_away_ended_when_it_was_last_seen() {
        let e = Evening::new().see(recorded(), 100).see(closed(), 390);
        // Not yet over, and nothing behind its end is shown.
        assert_eq!((e.so_far().ended_at, e.so_far().gaps.len()), (at(98), 0));
        let e = e.see(closed(), 1000);
        assert!(e.tracker.open.is_none());
        let [s] = e.ended()[..] else { panic!("{:?}", e.changes) };
        assert_eq!((s.ended_at, gaps(s)), (at(98), vec![]));
        assert_eq!(*e.written_at().last().unwrap(), 398);
        // The same game an hour later is a session of its own.
        let e = e.see(closed(), 4000).see(recorded(), 4100);
        assert_eq!(e.so_far().started_at, at(4000));
        assert_ne!(e.so_far().id, e.ended()[0].id);
    }

    #[test]
    fn another_game_ends_the_session_and_begins_its_own() {
        let other = game("Factorio", r"D:\Games\Factorio\factorio.exe");
        let e = Evening::new()
            .see(recorded(), 100)
            .see(but("Paused"), 120)
            .see(Seen::Recorded(other), 200);
        let [first] = e.ended()[..] else { panic!("{:?}", e.changes) };
        assert_eq!((first.ended_at, gaps(first)), (at(118), vec![(98, 118, "Paused")]));
        assert_eq!((e.so_far().game_name.as_str(), e.so_far().started_at), ("Factorio", at(120)));
    }

    #[test]
    fn the_program_says_whether_it_is_the_same_game() {
        let retitled = game("Hades II - The Crossroads", r"d:\games\hades ii\hades2.exe");
        assert!(retitled.is(&hades()));
        // Without a path (a game that runs as administrator) its file name has to do.
        assert!(game("Hades II", "Hades2.exe").is(&hades()));
        // Many games name their program after the engine.
        let (a, b) = (r"D:\A\Client-Win64-Shipping.exe", r"D:\B\Client-Win64-Shipping.exe");
        assert!(!game("A", a).is(&game("B", b)));

        let e = Evening::new().see(recorded(), 100).see(Seen::Recorded(retitled), 200);
        assert!(e.ended().is_empty());
        assert_eq!(e.so_far().game_name, "Hades II");
    }

    #[test]
    fn five_seconds_without_pictures_are_a_gap_and_less_is_none() {
        let e = Evening::new().see(recorded(), 100).see(but("Paused"), 102).see(recorded(), 110);
        assert_eq!(gaps(&e.so_far()), []);
        let e = e.see(but("Paused"), 116).see(recorded(), 200);
        assert_eq!(gaps(&e.so_far()), [(108, 116, "Paused")]);
    }

    #[test]
    fn a_gap_with_two_reasons_is_two_gaps() {
        let e = Evening::new()
            .see(recorded(), 100)
            // Begins to stand still for a reason that is replaced at once.
            .see(but("The recorder had stopped"), 104)
            .see(but("Instant Replay was off"), 200)
            .see(but("Paused"), 300)
            .see(recorded(), 400);
        assert_eq!(
            gaps(&e.so_far()),
            [(98, 198, "Instant Replay was off"), (198, 300, "Paused")]
        );
    }

    #[test]
    fn it_is_written_when_it_begins_after_a_gap_and_once_a_minute() {
        let e = Evening::new()
            .see(recorded(), 130)
            .see(but("Paused"), 150)
            .see(recorded(), 200)
            .see(closed(), 600);
        assert_eq!(e.written_at(), [0, 60, 120, 150, 210, 270, 330, 390, 450, 498]);
    }

    #[test]
    fn a_crash_in_the_middle_of_a_gap_leaves_the_gap() {
        let e = Evening::new().see(recorded(), 30).see(but("1Password was on screen"), 62);
        let Some((60, Change::Write(written))) = e.changes.last() else { panic!("{:?}", e.changes) };
        assert_eq!((written.ended_at, gaps(written)), (at(60), vec![(28, 60, "1Password was on screen")]));
    }

    #[test]
    fn a_pc_that_slept_was_not_recording() {
        let mut e = Evening::new().see(recorded(), 100);
        e.now = 220;
        let e = e.see(recorded(), 300);
        assert_eq!(gaps(&e.so_far()), [(98, 220, "The PC was asleep")]);
        // Overnight: the evening is over and the morning is a new session.
        let mut e = e;
        e.now = 40_000;
        let e = e.see(recorded(), 40_010);
        assert_eq!(e.ended()[0].ended_at, at(298));
        assert_eq!((e.so_far().started_at, e.so_far().gaps.len()), (at(40_000), 0));
        // Paused all the while, and it slept in between.
        let mut e = Evening::new().see(recorded(), 100).see(but("Paused"), 150);
        e.now = 200;
        let e = e.see(but("Paused"), 250).see(recorded(), 260);
        assert_eq!(
            gaps(&e.so_far()),
            [(98, 148, "Paused"), (148, 200, "The PC was asleep"), (200, 250, "Paused")]
        );
    }

    #[test]
    fn a_clock_that_is_set_back_does_not_turn_a_session_around() {
        let mut e = Evening::new().see(recorded(), 100);
        e.now = 95;
        let e = e.see(recorded(), 97);
        assert_eq!((e.so_far().ended_at, e.ended().len()), (at(98), 0));
        let mut e = e;
        e.now = -3600;
        let e = e.see(recorded(), -3590);
        assert_eq!((e.ended()[0].started_at, e.ended()[0].ended_at), (at(0), at(98)));
        assert_eq!((e.so_far().started_at, e.so_far().ended_at), (at(-3600), at(-3592)));
    }

    /// The status of a recorder that has Hades II in front of it.
    fn status(facts: Facts) -> DaemonTelemetry {
        DaemonTelemetry {
            active_game: Some(hades().name),
            active_game_exe: Some(hades().exe),
            active_game_path: hades().path,
            health: judge(&Facts { enabled: true, target_secs: 120, ..facts }),
            ..Default::default()
        }
    }

    fn capturing() -> Facts {
        Facts {
            capturing_for: Some(Duration::from_secs(60)),
            since_frame: Some(Duration::from_millis(16)),
            since_piece: Some(Duration::from_secs(1)),
            ..Default::default()
        }
    }

    fn away() -> lumaclip_core::HealthProblem {
        problem("clips_folder_away", "", "Drive D: is not connected.", None)
    }

    #[test]
    fn the_recorders_state_in_the_words_of_a_gap() {
        let seen = |facts| look(&status(facts), || panic!("the recorder can say"));
        assert_eq!(seen(capturing()), recorded());
        assert_eq!(seen(Facts { paused: true, ..capturing() }), but("Paused"));
        assert_eq!(
            seen(Facts { private_window: Some("1Password".into()), ..capturing() }),
            but("1Password was on screen")
        );
        assert_eq!(
            seen(Facts { private_window: Some("a private window".into()), ..capturing() }),
            but("A private window was on screen")
        );
        for (hidden, why) in [
            (Facts { locked: true, ..capturing() }, "Windows was locked"),
            (Facts { in_background: true, ..capturing() }, "The game was in the background"),
            (Facts { in_a_window: true, ..capturing() }, "The game did not fill the screen"),
        ] {
            assert_eq!(seen(hidden), but(why));
        }
        for broken in [
            Facts { since_frame: Some(Duration::from_secs(4)), ..capturing() },
            Facts { since_piece: Some(Duration::from_secs(20)), ..capturing() },
            // The game is there and nothing has been started for it.
            Facts::default(),
        ] {
            assert_eq!(seen(broken), but("The recorder had stopped"));
        }
        let off = DaemonTelemetry { health: judge(&Facts::default()), ..status(capturing()) };
        assert_eq!(look(&off, || None), but("Instant Replay was off"));
    }

    #[test]
    fn a_clip_that_could_not_be_saved_is_recorded_all_the_same() {
        let seen = |facts| look(&status(facts), || None);
        assert_eq!(seen(Facts { failures: vec![away()], ..capturing() }), recorded());
        let silent = Facts { failures: vec![away()], since_frame: None, ..capturing() };
        assert_eq!(seen(silent), but("The recorder had stopped"));
    }

    #[test]
    fn the_desktop_is_no_game() {
        let desktop = DaemonTelemetry {
            active_game: Some("Desktop".into()),
            active_game_exe: Some("explorer.exe".into()),
            active_game_path: None,
            ..status(capturing())
        };
        assert_eq!(look(&desktop, || panic!("nothing is wrong")), closed());
        let unnamed = DaemonTelemetry { active_game: None, active_game_exe: None, ..desktop };
        assert_eq!(look(&unnamed, || panic!("nothing is wrong")), closed());
    }

    #[test]
    fn with_the_recorder_off_windows_says_whether_the_game_is_there() {
        let gone = |health| DaemonTelemetry { health, ..Default::default() };
        let off = gone(judge(&Facts::default()));
        assert_eq!(look(&off, || Some(hades())), but("Instant Replay was off"));
        assert_eq!(look(&off, || None), closed());
        let died = Facts {
            enabled: true,
            failures: vec![problem("recorder_died", "", "The recorder ended by itself.", None)],
            ..Default::default()
        };
        assert_eq!(look(&gone(judge(&died)), || Some(hades())), but("The recorder had stopped"));

        // An hour off in the middle of a game does not end its session.
        let e = Evening::new().see(recorded(), 100).see(but("Instant Replay was off"), 3700).see(recorded(), 3800);
        assert_eq!(gaps(&e.so_far()), [(98, 3700, "Instant Replay was off")]);
    }

    #[test]
    fn windows_knows_which_programs_run() {
        let own = std::env::current_exe().unwrap();
        let own = own.file_name().unwrap().to_string_lossy().to_uppercase();
        let mut programs = Programs::default();
        assert!(programs.is_running(&own));
        assert!(!programs.is_running("No Such Game.exe"));
    }

    #[test]
    fn older_clips_are_listed_under_the_name_that_the_game_has_now() {
        let dir = std::env::temp_dir().join(format!("lumaclip_older_clips_{}", Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("steamapps")).unwrap();
        std::fs::write(
            dir.join(r"steamapps\appmanifest_1.acf"),
            "\"AppState\"\n{\n\t\"name\"\t\"Hades II\"\n\t\"installdir\"\t\"Hades II\"\n}\n",
        )
        .unwrap();
        let db_file = dir.join("clips.db");
        let cat = ClipCatalog::open(&db_file).unwrap();
        cat.insert_clip(&ClipRecord {
            id: "a".into(),
            title: "Hades II - The Crossroads — Mar 14 20:11".into(),
            game_name: "Hades II - The Crossroads".into(),
            game_exe: "hades2.exe".into(),
            ..Default::default()
        })
        .unwrap();

        let path = dir.join(r"steamapps\common\Hades II\Hades2.exe");
        let hades = game("Hades II", &path.to_string_lossy());
        let (ui_tx, ui_rx) = std::sync::mpsc::channel();
        name_older_clips(&db_file, &hades, &ui_tx);
        let clip = cat.get_clip("a").unwrap().unwrap();
        assert_eq!((clip.game_name.as_str(), clip.title.as_str()), ("Hades II", "Hades II — Mar 14 20:11"));
        assert!(matches!(ui_rx.try_recv(), Ok(DaemonUiEvent::LibraryChanged { removed: 0 })));

        // Nothing left to do: the window is not bothered. Nor by a game without a path.
        name_older_clips(&db_file, &hades, &ui_tx);
        name_older_clips(&db_file, &Game { path: None, ..hades }, &ui_tx);
        assert!(ui_rx.try_recv().is_err());
        drop(cat);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn quitting_writes_down_the_session_under_way() {
        let dir = std::env::temp_dir().join(format!("lumaclip_sessions_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_file = dir.join("clips.db");
        assert_eq!(current(), None);
        let mut tracker = Tracker { open: None };
        write(&db_file, &tracker.observe(at(0), recorded()));
        assert!(tracker.observe(at(2), recorded()).is_empty());
        *KEEPER.lock() = Some(Keeper { tracker, db_file: db_file.clone() });

        let under_way = current().unwrap();
        assert_eq!(under_way.ended_at, at(2));
        finish();
        finish();
        assert_eq!(current(), None);
        let cat = ClipCatalog::open(&db_file).unwrap();
        // Short, and kept: its clip may still be on its way.
        assert_eq!(cat.sessions_since(at(0)).unwrap(), vec![under_way]);
        drop(cat);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
