//! The recorder's own thread: it finds out what there is to record, takes the pictures and
//! the sound, cuts them into pieces and sends those off.
//!
//! While it records, every turn takes one picture, so nothing in it may wait. The windows
//! and the drives are looked at by threads of their own ([`lookout`](super::lookout)), so
//! are the pieces written ([`footage`](super::footage)) and the sound tracks opened and
//! closed ([`sound`](super::sound)). What is only needed now and then is done once a
//! second.

use super::*;
use crate::game_detect::is_user_ignored_exe;
use crate::health::{clock, problem, why_not_recording};
use lumaclip_capture::{slept_us, NoPicture, Picture};
use lumaclip_core::{HealthFix, HealthProblem};
use std::collections::VecDeque;
use std::ops::Add;
use windows::Win32::Foundation::RECT;
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

mod report;
mod requests;
mod shortcut;
#[cfg(test)]
mod tests;

use report::Counted;
use requests::{Shots, Waiting};
use shortcut::{Shortcut, WayBack};

const SECOND: Duration = Duration::from_secs(1);
/// How often the recorder looks whether something has changed that nobody tells it about.
const LOOK_AGAIN_EVERY: Duration = Duration::from_millis(100);
/// Without a picture for so long the piece ends where they stopped.
const BLIND_AFTER: Duration = Duration::from_secs(1);
/// Without pictures there is no use in listening either.
const DEAF_AFTER: Duration = Duration::from_secs(2);
/// A window that hands out nothing for so long will not do so later either.
const WINDOW_ANSWERS_WITHIN: Duration = Duration::from_secs(5);
/// It is asked once more now and then: a window that was too small has grown by then.
const TRY_THE_WINDOW_EVERY: Duration = Duration::from_secs(60);
/// While nothing may be recorded for a moment, the camera is kept: going on is quick then.
const CAMERA_WAITS: Duration = Duration::from_secs(10);
/// A window that closes can still be seen after Windows has said that it is gone.
const AFTER_A_PRIVATE_WINDOW: Duration = Duration::from_millis(500);
/// The first pictures after a break can still show what was there before it.
const FIRST_PICTURES_US: i64 = 100_000;
/// Games start themselves again, or make a new window, when their settings are changed.
const SAME_GAME_WITHIN: Duration = Duration::from_secs(300);
const RECORDING_WAITS_FOR_THE_GAME: Duration = Duration::from_secs(3);
/// How long the footage of a closed game can still be saved.
const CLOSED_GAME_IS_KEPT: Duration = Duration::from_secs(30 * 60);
/// And before the desktop takes its place, for those who record that too.
const DESKTOP_WAITS: Duration = Duration::from_secs(60);
/// So many pieces wait only when the lookout hangs.
const MOST_PIECES_WAITING: usize = 4;

/// What the recorder's thread and its [`RecorderHandle`] share.
#[derive(Clone)]
pub(super) struct Shared {
    pub(super) paths: LumaClipPaths,
    pub(super) config: Arc<RwLock<AppConfig>>,
    pub(super) telemetry: Arc<RwLock<DaemonTelemetry>>,
    pub(super) vitals: Arc<Vitals>,
    pub(super) details: Arc<Mutex<RecorderDetails>>,
    pub(super) ui: UiNotifier,
    /// A save goes on when the recorder stops: only the end of LumaClip waits for it.
    pub(super) save_workers: Arc<Mutex<Vec<JoinHandle<()>>>>,
    /// See [`RecorderHandle::trial_recording`].
    pub(super) trial_until: Arc<Mutex<Option<Instant>>>,
}

/// Records until `stop` is set. An error: this PC cannot record, and trying again would
/// not change that. `before`: what has to be done before the first replay is kept.
pub(super) fn run_pipeline_thread(
    shared: Shared,
    commands: Receiver<PipelineCommand>,
    stop: Arc<AtomicBool>,
    before: Option<JoinHandle<()>>,
) -> Result<(), HealthProblem> {
    let card = match Card::open() {
        Ok(card) => Some(card),
        Err(NoCard::ForGood(why)) => return Err(why),
        Err(NoCard::Now(e)) => {
            tracing::error!("The graphics card cannot be used yet: {e:#}");
            None
        }
    };
    let mut recorder = Recorder::new(shared, commands, stop, card, before)
        .map_err(|e| why_not_recording(&e))?;
    while !recorder.is_over() {
        let turn = std::panic::AssertUnwindSafe(|| recorder.turn());
        if let Err(payload) = std::panic::catch_unwind(turn) {
            recorder.has_crashed(&panic_text(payload.as_ref()));
        }
    }
    recorder.finish()
}

/// Why nothing may be recorded now although there is something to record.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Obstacle {
    Paused,
    /// Windows is locked: nobody plays, and the microphone hears whoever is in the room.
    Locked,
    /// This private window can be seen.
    Private(String),
    InBackground,
    InAWindow,
}

impl Obstacle {
    /// Told afterwards, for the break it leaves in a clip.
    fn reason(&self) -> String {
        match self {
            Self::Paused => "Paused".into(),
            Self::Locked => "Windows was locked".into(),
            Self::Private(app) => format!("{app} was on screen"),
            Self::InBackground => "The game was in the background".into(),
            Self::InAWindow => "The game did not fill the screen".into(),
        }
    }
}

fn obstacle(source: Source, look: &Look, is_paused: bool) -> Option<Obstacle> {
    if is_paused {
        return Some(Obstacle::Paused);
    }
    if look.is_locked {
        return Some(Obstacle::Locked);
    }
    if let Some(app) = &look.private_window {
        return Some(Obstacle::Private(app.clone()));
    }
    match source {
        // Windows hands out no pictures of a minimised window. And when something else comes up
        // on the monitor that is recorded in its place, the window is recorded again.
        Source::Window(_) | Source::Screen(_) => {
            look.game_is_minimised.then_some(Obstacle::InBackground)
        }
        // The whole screen stands in for the game's window: only the game may be on it.
        Source::MonitorOf(_) if !look.game_is_in_front => Some(Obstacle::InBackground),
        Source::MonitorOf(_) => (!look.game_fills_its_screen).then_some(Obstacle::InAWindow),
        // The user wants the screen, whatever is on it.
        Source::ChosenMonitor | Source::MainMonitor => None,
    }
}

/// A window whose picture Windows does not hand out.
struct NoWindow {
    hwnd_raw: isize,
    since: Instant,
    tried_at: Instant,
    /// It could be asked for, but nothing ever came, or nothing more.
    is_blank: bool,
}

impl NoWindow {
    fn is_given_up(&self) -> bool {
        self.is_blank || self.since.elapsed() >= WINDOW_ANSWERS_WITHIN
    }
}

/// A recording that did not end because somebody wanted it to.
struct EndedByItself {
    /// "The recording stopped at 1:20, because drive D: is almost full."
    why: String,
    outcome: Arc<OnceLock<Outcome>>,
}

/// The last session whose footage is in the replay, after it is over.
struct Kept {
    session: Session,
    closed_at: Instant,
}

struct Recorder {
    shared: Shared,
    commands: Receiver<PipelineCommand>,
    stop: Arc<AtomicBool>,
    /// This PC cannot record.
    over: Option<HealthProblem>,

    /// The settings in use, and those that were saved: some wait for the next game.
    cfg: AppConfig,
    wanted: AppConfig,

    lookout: Lookout,
    look: Look,
    /// The part of the desktop that is recorded: private windows in it are looked for. And
    /// whether only the game may be seen on it.
    area: Option<RECT>,
    only_the_game: bool,
    /// The monitor may take the place of the game's window: see [`Shortcut`].
    if_alone: bool,
    private_seen_at: Option<Instant>,
    front_window: isize,
    folder_watch: FolderWatch,
    folders: Folders,

    session: Option<Session>,
    kept: Option<Kept>,
    /// Not before this the desktop is recorded.
    desktop_from: Option<Instant>,
    pause: Option<Pause>,
    /// As of the last [`Self::settle`].
    obstacle: Option<Obstacle>,

    card: Option<Card>,
    had_card: bool,
    camera: Option<Camera>,
    /// What the camera takes, or took last.
    source: Option<Source>,
    /// The camera is there, but nothing may be recorded.
    hidden_since: Option<Instant>,
    /// The camera is there, but has no pictures.
    is_blind: bool,
    is_locked: bool,
    /// Pictures from before this are not used.
    begin_at_us: i64,
    slept_us: i64,
    no_window: Option<NoWindow>,
    second_look: SecondLook,
    shortcut: Shortcut<Capture>,
    way_back: Option<WayBack>,
    retry: Retry,

    sound: Sound,
    reel: Reel,
    last_mark_us: i64,

    /// The recording is over, but its last piece still waits for a look at the windows.
    is_ending: bool,
    /// Its game has closed.
    recording_ends_at: Option<Instant>,
    recording_ended: Option<EndedByItself>,
    /// With the time each was asked for, oldest first.
    waiting: VecDeque<(Instant, Waiting)>,
    /// When the key was pressed last, for how much, and which save that became.
    last_save: Option<(Instant, u32, String)>,
    shots: Shots,

    counted: Counted,
    /// Of the pictures this camera has missed, those that are counted already.
    missed_before: u64,
    lateness: Lateness,
    is_late: bool,
    lanes: Vec<LaneStatus>,
    next_second: Instant,
    /// Something has changed: what is done and what is told may have to change too.
    has_news: bool,
    /// How long nothing will change by itself.
    patience: Duration,
}

impl Recorder {
    fn new(
        shared: Shared,
        commands: Receiver<PipelineCommand>,
        stop: Arc<AtomicBool>,
        card: Option<Card>,
        before: Option<JoinHandle<()>>,
    ) -> Result<Self> {
        let cfg = shared.config.read().clone();
        let mut recorder = Self {
            commands,
            stop,
            over: None,
            lookout: look_for_games(&cfg)?,
            look: Look::default(),
            area: None,
            only_the_game: false,
            if_alone: false,
            private_seen_at: None,
            front_window: 0,
            folder_watch: look_at_folders(&cfg, &shared.paths)?,
            folders: Folders::unknown(&shared.paths),
            session: None,
            kept: None,
            desktop_from: None,
            pause: None,
            obstacle: None,
            had_card: card.is_some(),
            card,
            camera: None,
            source: None,
            hidden_since: None,
            is_blind: false,
            is_locked: false,
            begin_at_us: 0,
            slept_us: 0,
            no_window: None,
            second_look: SecondLook::default(),
            shortcut: Shortcut::default(),
            way_back: None,
            retry: Retry::default(),
            sound: Sound::new(&cfg.audio),
            reel: Reel::new(Store::new(Arc::clone(&shared.vitals), before)),
            last_mark_us: 0,
            is_ending: false,
            recording_ends_at: None,
            recording_ended: None,
            waiting: VecDeque::new(),
            last_save: None,
            shots: Shots::default(),
            counted: Counted::default(),
            missed_before: 0,
            lateness: Lateness::default(),
            is_late: false,
            lanes: Vec::new(),
            next_second: Instant::now(),
            has_news: true,
            patience: SECOND,
            wanted: cfg.clone(),
            cfg,
            shared,
        };
        recorder.use_a_codec_the_card_has();
        recorder.cfg = recorder.wanted.clone();
        Ok(recorder)
    }

    fn is_over(&self) -> bool {
        self.over.is_some() || self.stop.load(Ordering::Relaxed)
    }

    /// Pictures are being taken.
    fn is_rolling(&self) -> bool {
        self.camera.is_some() && self.hidden_since.is_none() && !self.is_blind
    }

    fn turn(&mut self) {
        while let Ok(command) = self.commands.try_recv() {
            self.obey(command);
        }
        while let Ok(look) = self.lookout.looks.try_recv() {
            self.saw(look);
        }
        while let Ok(folders) = self.folder_watch.looks.try_recv() {
            self.folders = folders;
        }
        let now = Instant::now();
        if now >= self.next_second {
            self.next_second = now + SECOND;
            self.every_second(now);
        }
        self.look_after_requests(now);
        if self.has_news || !self.is_rolling() {
            self.settle(now);
        }
        if std::mem::take(&mut self.has_news) {
            self.tell();
        }
        if self.is_rolling() {
            if let Err(e) = self.take_picture() {
                self.failed(&e);
            }
        } else if !self.is_over() {
            self.wait_for_news();
        }
    }

    /// There is no picture to take.
    fn wait_for_news(&mut self) {
        enum News {
            Command(PipelineCommand),
            Look(Look),
            Folders(Folders),
        }
        let is_asked = !self.waiting.is_empty() || self.shots.is_busy();
        let is_waited_for = self.is_blind || self.reel.waits() || is_asked;
        let patience = if is_waited_for { LOOK_AGAIN_EVERY } else { self.patience };
        let at_most = patience.min(self.next_second.saturating_duration_since(Instant::now()));
        let news = crossbeam_channel::select! {
            recv(self.commands) -> command => command.map(News::Command),
            recv(self.lookout.looks) -> look => look.map(News::Look),
            recv(self.folder_watch.looks) -> folders => folders.map(News::Folders),
            default(at_most) => return,
        };
        match news {
            Ok(News::Command(command)) => self.obey(command),
            Ok(News::Look(look)) => self.saw(look),
            Ok(News::Folders(folders)) => self.folders = folders,
            // One of the threads is gone, which only happens when everything ends.
            Err(_) => thread::sleep(at_most),
        }
    }

    fn every_second(&mut self, now: Instant) {
        reap_finished_workers(&mut self.shared.save_workers.lock());
        self.reel.store.look_after();
        if self.reel.waiting_pieces() > MOST_PIECES_WAITING {
            self.replace_the_lookout();
        }
        self.count();
        self.look_after_recording();
        if self.session.is_some() && !self.reel.store.begins_anew() {
            self.kept = None;
        }
        let is_kept_too_long = |kept: &Kept| now.duration_since(kept.closed_at) >= CLOSED_GAME_IS_KEPT;
        if self.session.is_none() && self.kept.as_ref().is_some_and(is_kept_too_long) {
            self.forget(now);
        }
        self.follow_the_monitor();
        self.try_the_window_again(now);
        // The light shows how much is ready, and how long a recording runs.
        self.has_news = true;
    }

    /// It has not answered for so long that nobody can say what was on the screen.
    fn replace_the_lookout(&mut self) {
        tracing::error!("Windows does not tell which windows can be seen");
        self.break_off("The recorder had stopped");
        self.reel.drop_what_waits();
        match look_for_games(&self.cfg) {
            Ok(lookout) => self.lookout = lookout,
            Err(e) => tracing::error!("{e:#}"),
        }
        let (area, only_the_game, if_alone) = (self.area, self.only_the_game, self.if_alone);
        let keep_game = self.is_recording();
        self.lookout.ask(|wishes| {
            (wishes.area, wishes.only_the_game) = (area, only_the_game);
            (wishes.if_alone, wishes.keep_game) = (if_alone, keep_game);
        });
    }

    fn saw(&mut self, look: Look) {
        // One that was on its way when something else began to be recorded.
        if look.area != self.area {
            return;
        }
        let is_screen = matches!(self.source, Some(Source::Screen(_)));
        // Another game can have the monitor to itself, too. That says nothing about this one.
        let is_of = look.game.as_ref().map(|game| Source::Screen(game.hwnd_raw));
        let is_of_another = is_screen && self.source != is_of;
        if !is_of_another {
            self.reel.found_clean(look.clean_at_us);
        }
        let in_the_way = self.source.and_then(|source| obstacle(source, &look, false));
        if matches!(in_the_way, Some(Obstacle::Private(_))) {
            self.private_seen_at = Some(Instant::now());
        }
        // Its own window shows a game as it was. Everything else that was recorded since the
        // last good look can show what it must not.
        let is_never_kept = |why: &Obstacle| matches!(why, Obstacle::Private(_) | Obstacle::Locked);
        let has_to_go = |why: &Obstacle| self.reel.is_watched || is_never_kept(why);
        if let Some(why) = in_the_way.filter(has_to_go) {
            self.note_break(&why.reason());
            let light = self.light();
            self.reel.keep_only_clean(light);
        } else if is_of_another || (is_screen && !look.game_is_alone) {
            self.is_not_alone(&look);
        }
        // What only the choice between window and monitor goes by is nothing to tell anybody.
        let told = Look {
            clean_at_us: look.clean_at_us,
            game_is_alone: look.game_is_alone,
            pointer_is_seen: look.pointer_is_seen,
            ..self.look.clone()
        };
        self.has_news |= told != look;
        self.look = look;
    }

    /// What there is to record now.
    fn subject(&self, now: Instant) -> Option<Subject> {
        if let Some(game) = &self.look.game {
            return Some(Subject::Game(Arc::clone(game)));
        }
        // What there is of a closed game can still be saved, and is not given up for a trial.
        let has_room = self.session.as_ref().is_some_and(Session::is_trial) || !self.has_footage();
        if has_room && self.shared.trial_until.lock().is_some_and(|until| now < until) {
            return Some(Subject::Trial);
        }
        let is_due = self.desktop_from.map_or(true, |from| now >= from);
        (self.cfg.video.allow_desktop_recording && is_due).then_some(Subject::Desktop)
    }

    fn source_of(&self, subject: &Subject) -> Source {
        match subject {
            Subject::Trial => Source::MainMonitor,
            Subject::Game(game) if self.cfg.video.capture_mode == CaptureMode::WgcGameWindow => {
                let is_this = |no: &&NoWindow| no.hwnd_raw == game.hwnd_raw;
                let screen = Source::Screen(game.hwnd_raw);
                if self.camera.as_ref().is_some_and(|camera| camera.source == screen) {
                    screen
                } else if self.no_window.as_ref().filter(is_this).is_some_and(NoWindow::is_given_up) {
                    Source::MonitorOf(game.hwnd_raw)
                } else {
                    Source::Window(game.hwnd_raw)
                }
            }
            Subject::Game(_) | Subject::Desktop => Source::ChosenMonitor,
        }
    }

    /// Brings what is done in line with what there is to record.
    fn settle(&mut self, now: Instant) {
        self.patience = SECOND;
        if self.is_blind {
            self.look_again();
        }
        if self.pause.is_some_and(|pause| pause.is_over(self.look.game.as_deref())) {
            self.pause = None;
        }
        if self.look.game.is_some() {
            // A game is a better proof than the trial, and is recorded in its place.
            *self.shared.trial_until.lock() = None;
        }
        let subject = self.subject(now);
        let goes_on = |session: &Session| subject.as_ref().is_some_and(|now| now.is_still(&session.subject));
        if self.session.as_ref().is_some_and(|session| !goes_on(session)) {
            self.end_session(subject.as_ref(), now);
        }
        let Some(subject) = subject else {
            self.obstacle = None;
            if !self.reel.waits() {
                self.watch(None);
            }
            return;
        };
        if let Some(session) = &mut self.session {
            session.subject = subject.clone();
        }
        let source = self.source_of(&subject);
        self.obstacle = obstacle(source, &self.look, self.pause.is_some());
        match self.obstacle.clone() {
            None => self.go_on(subject, source, now),
            Some(Obstacle::Paused) => {
                self.stop_camera("Paused");
                if !self.reel.waits() {
                    self.watch(None);
                }
            }
            Some(why) => {
                self.hide(&why, now);
                // It begins with the window again, and until then nobody has to know what else
                // can be seen on the monitor.
                let was_screen = matches!(self.source, Some(Source::Screen(_)));
                if was_screen && self.camera.is_none() && !self.reel.waits() {
                    self.watch(None);
                }
            }
        }
    }

    /// Nothing may be recorded for a while, maybe only for a moment.
    fn hide(&mut self, why: &Obstacle, now: Instant) {
        let Some(camera) = &self.camera else {
            return self.be_quiet();
        };
        let is_done = match camera.source {
            // It shows what is private itself.
            Source::Window(_) => matches!(why, Obstacle::Private(_)),
            // Recording begins with the window every time.
            source => matches!(source, Source::Screen(_)),
        };
        if self.hidden_since.is_none() {
            self.break_off(&why.reason());
            self.be_quiet();
            (self.hidden_since, self.is_blind) = (Some(now), false);
        }
        let waited = self.hidden_since.map_or(Duration::ZERO, |since| now.duration_since(since));
        if is_done || waited >= CAMERA_WAITS {
            self.close_camera();
        }
    }

    /// Nothing stands in the way of recording.
    fn go_on(&mut self, subject: Subject, source: Source, now: Instant) {
        if self.private_seen_at.is_some_and(|seen| now < seen.add(AFTER_A_PRIVATE_WINDOW)) {
            self.patience = LOOK_AGAIN_EVERY;
            return;
        }
        match &mut self.camera {
            Some(camera) if camera.source == source => {
                if self.hidden_since.take().is_some() {
                    camera.rest();
                    self.begin_at_us = qpc_now_us() + FIRST_PICTURES_US;
                    self.listen();
                    self.has_news = true;
                }
            }
            _ => self.start(subject, source, now),
        }
    }

    fn start(&mut self, subject: Subject, source: Source, now: Instant) {
        self.stop_camera("The recorder had stopped");
        // What was recorded until now has to be in its place before anything else comes.
        let wait = self.retry.wait(now);
        if self.reel.waits() || !wait.is_zero() {
            self.patience = wait.clamp(LOOK_AGAIN_EVERY, SECOND);
            return;
        }
        if self.session.is_none() {
            self.begin_session(subject, source);
        }
        // Should one of the many steps to a picture hang, it shows.
        self.shared.vitals.set_capturing(true);
        match self.open_camera(source, now) {
            Ok(Some(camera)) => {
                tracing::info!("Recording: {}", camera.describe());
                self.camera = Some(camera);
                (self.is_blind, self.is_locked, self.begin_at_us) = (false, false, 0);
                (self.missed_before, self.slept_us) = (0, slept_us());
                self.listen();
            }
            Ok(None) => {
                self.is_locked = false;
                self.be_quiet();
                self.patience = LOOK_AGAIN_EVERY;
            }
            Err(e) => self.failed(&e),
        }
        self.has_news = true;
    }

    /// `None`: the window cannot be had yet, or this PC cannot record at all.
    fn open_camera(&mut self, source: Source, now: Instant) -> Result<Option<Camera>> {
        if self.card.is_none() {
            match Card::open() {
                Ok(card) => (self.card, self.had_card) = (Some(card), true),
                Err(NoCard::ForGood(why)) if !self.had_card => {
                    self.over = Some(why);
                    return Ok(None);
                }
                // It was there before: it is only gone for a moment.
                Err(NoCard::ForGood(why)) => return Err(anyhow!(why.text)),
                Err(NoCard::Now(e)) => return Err(e),
            }
            self.use_a_codec_the_card_has();
        }
        let card = self.card.as_ref().context("there is no graphics card")?;
        let capture = match Capture::start(card, source, &self.cfg.video) {
            Ok(capture) => capture,
            Err(e) => match source {
                Source::Window(hwnd_raw) if !card.gpu.is_lost_by(&e) => {
                    tracing::debug!("The game's window cannot be recorded: {e:#}");
                    let new = NoWindow { hwnd_raw, since: now, tried_at: now, is_blank: false };
                    let before = self.no_window.take().filter(|no| no.hwnd_raw == hwnd_raw);
                    self.no_window = Some(NoWindow { tried_at: now, ..before.unwrap_or(new) });
                    return Ok(None);
                }
                _ => return Err(e),
            },
        };
        let area = capture.area();
        if source.is_monitor() && area.is_none() {
            return Err(anyhow!("Windows does not tell where the monitor is"));
        }
        // From the first picture on it has to be known what else can be seen on it.
        (self.source, self.reel.is_watched) = (Some(source), source.is_monitor());
        self.watch(area);
        let card = self.card.as_ref().context("there is no graphics card")?;
        Camera::new(card, capture, source, &self.cfg.video).map(Some)
    }

    /// Has the lookout look for windows that must not be seen here.
    fn watch(&mut self, area: Option<RECT>) {
        let only_the_game = area.is_some() && matches!(self.source, Some(Source::MonitorOf(_)));
        let if_alone = !self.cfg.video.always_the_window
            && matches!(self.source, Some(Source::Window(_) | Source::Screen(_)));
        let wished = (area, only_the_game, if_alone);
        if (self.area, self.only_the_game, self.if_alone) != wished {
            (self.area, self.only_the_game, self.if_alone) = wished;
            self.lookout.ask(|wishes| {
                (wishes.area, wishes.only_the_game, wishes.if_alone) = wished;
            });
        }
    }

    /// Something that a new try can put right has gone wrong.
    fn failed(&mut self, error: &anyhow::Error) {
        let no_picture = error.downcast_ref::<NoPicture>();
        if no_picture.is_none() {
            tracing::error!("The recording broke off: {error:#}");
        }
        let is_lost = self.card.as_ref().is_some_and(|card| card.gpu.is_lost_by(error));
        self.stop_camera("The recorder had stopped");
        if is_lost {
            self.card = None;
        }
        let now = Instant::now();
        self.is_locked = no_picture == Some(&NoPicture::LockScreen);
        if self.is_locked {
            self.retry.not_yet(DEAF_AFTER, now);
        } else {
            let mut why = why_not_recording(error);
            if self.card.is_none() && why.code == "capture_failed" {
                let text = "The graphics card does not answer. LumaClip tries again by itself.";
                why = problem("card_lost", "", text, Some(HealthFix::RestartRecorder));
            }
            self.retry.failed(why, now);
            // A device can be of no use without saying so, for example after the driver was
            // updated. When it fails again, the next try gets a fresh one.
            if no_picture.is_none() && self.retry.trouble().is_some() {
                self.card = None;
            }
        }
        self.be_quiet();
        self.has_news = true;
    }

    /// An error in LumaClip itself. What is stored is not touched by it.
    fn has_crashed(&mut self, why: &str) {
        tracing::error!("The recorder crashed and begins again: {why}");
        self.close_camera();
        self.stop_camera("The recorder had stopped");
        let text = "The recorder stopped because of an error in LumaClip. It tries again by itself.";
        let restart = Some(HealthFix::RestartRecorder);
        self.retry.failed(problem("recorder_crashed", "", text, restart), Instant::now());
        self.has_news = true;
        // Should it happen at every turn, it does not happen a thousand times a second.
        thread::sleep(LOOK_AGAIN_EVERY);
    }

    /// Ends the piece and lets go of the camera, for a reason that may last.
    fn stop_camera(&mut self, why: &str) {
        self.break_off(why);
        self.close_camera();
        self.be_quiet();
    }

    fn close_camera(&mut self) {
        (self.hidden_since, self.is_blind) = (None, false);
        let Some(camera) = self.camera.take() else { return };
        drop(camera);
        if let Some(card) = &self.card {
            card.give_memory_back();
        }
    }

    /// There are no more pictures for a while, because of `why`.
    fn break_off(&mut self, why: &str) {
        self.second_look.end();
        self.shortcut.end();
        self.way_back = None;
        self.note_break(why);
        self.end_piece(Next::Nothing);
    }

    fn note_break(&mut self, why: &str) {
        if let (Some(session), Some(ended_us)) = (&mut self.session, self.reel.ended_us()) {
            let ago = chrono::Duration::microseconds((qpc_now_us() - ended_us).max(0));
            session.breaks_off(Utc::now() - ago, why);
        }
    }

    fn end_piece(&mut self, next: Next) {
        let light = self.light();
        self.reel.end_piece(light, next);
    }

    /// How bright the open piece was.
    fn light(&mut self) -> HdrLightStats {
        match &mut self.camera {
            Some(camera) if self.reel.pictures() > 0 => camera.take_light(),
            _ => HdrLightStats::default(),
        }
    }

    fn listen(&mut self) {
        let game = self.session.as_ref().and_then(|session| session.subject.game());
        self.sound.listen_to(game.map_or(0, |game| game.pid));
        self.sound.record(true);
        self.shared.vitals.set_capturing(true);
    }

    /// The microphone is let go of whenever nothing is recorded.
    fn be_quiet(&mut self) {
        self.sound.record(false);
        self.shared.vitals.set_capturing(false);
    }

    fn begin_session(&mut self, subject: Subject, source: Source) {
        let goes_on = |kept: &mut Kept| {
            kept.closed_at.elapsed() < SAME_GAME_WITHIN && kept.session.goes_on_with(&subject)
        };
        let waits = waits_for_next_game(&self.cfg, &self.wanted);
        if let Some(kept) = self.kept.take_if(|kept| !waits && goes_on(kept)) {
            tracing::info!("'{}' is back", subject.name());
            let mut session = kept.session;
            // It can be another process by now.
            session.subject = subject;
            (self.session, self.recording_ends_at) = (Some(session), None);
            return;
        }
        if self.recording_ends_at.is_some() {
            // It was of the game before.
            self.end_recording();
        }
        self.use_settings(self.wanted.clone());
        let height = source.monitor_height(self.card.as_ref(), &self.cfg.video).unwrap_or(2160);
        self.reel.store.begin(RingPlan::of(&self.cfg, &self.shared.paths, height));
        self.session = Some(Session::new(subject));
        (self.counted, self.lateness, self.is_late) = (Counted::default(), Lateness::default(), false);
    }

    /// `next`: what there is to record now.
    fn end_session(&mut self, next: Option<&Subject>, now: Instant) {
        self.stop_camera("The game was closed");
        let Some(session) = self.session.take() else { return };
        (self.retry, self.no_window, self.is_locked) = (Retry::default(), None, false);
        (self.recording_ended, self.has_news) = (None, true);
        self.shortcut = Shortcut::default();
        let next_is_a_game = next.is_some_and(|next| next.game().is_some());
        let is_wanted = match &session.subject {
            Subject::Game(game) => {
                tracing::info!("'{}' has closed", game.name);
                self.desktop_from = Some(now + DESKTOP_WAITS);
                if self.is_recording() {
                    self.recording_ends_at = Some(now + RECORDING_WAITS_FOR_THE_GAME);
                }
                let ignored = &self.cfg.video.ignored_game_executables;
                !is_user_ignored_exe(&game.exe, game.path.as_deref(), ignored)
            }
            // A recording goes on from the desktop into a game.
            Subject::Desktop | Subject::Trial => {
                if !next_is_a_game {
                    self.recording_ends_at = Some(now);
                }
                self.cfg.video.allow_desktop_recording && !session.is_trial()
            }
        };
        let has_footage = !self.reel.store.begins_anew() || self.reel.waits();
        if has_footage {
            self.kept = Some(Kept { session, closed_at: now });
        } else {
            self.reel.store.do_not_begin();
        }
        if has_footage && !is_wanted {
            self.forget(now);
        }
    }

    /// Lets go of the replay.
    fn forget(&mut self, now: Instant) {
        // Whoever has asked for some of it still gets it.
        self.reel.keep_only_clean(HdrLightStats::default());
        if self.is_ending || self.recording_ends_at.is_some() {
            self.end_recording();
        }
        self.serve_waiting(now);
        self.reel.store.forget();
        self.kept = None;
        if waits_for_next_game(&self.cfg, &self.wanted) {
            self.use_settings(self.wanted.clone());
        }
        self.has_news = true;
    }

    /// Takes the newest picture on the next beat.
    fn take_picture(&mut self) -> Result<()> {
        let Some(camera) = &mut self.camera else { return Ok(()) };
        let at_us = camera.pacer.wait_next_frame();
        // A private window would be seen where the whole monitor is recorded, and heard anywhere.
        let front = unsafe { GetForegroundWindow() }.0 as isize;
        if std::mem::replace(&mut self.front_window, front) != front {
            self.lookout.look_now();
        }
        self.take_the_shortcut(at_us);
        self.take_the_way_back(at_us);
        let Some(camera) = &mut self.camera else { return Ok(()) };
        let before = camera.newest;
        let Some(picture) = camera.look()? else {
            if self.has_no_picture() {
                let why = self.camera.as_ref().and_then(Camera::why_blind);
                let is_locked = matches!(why, Some(NoPicture::LockScreen));
                (self.is_blind, self.has_news) = (true, true);
                self.break_off(if is_locked { "Windows was locked" } else { "The screen showed nothing" });
            }
            return Ok(());
        };
        let is_new = camera.newest != before;
        if at_us < self.begin_at_us || (is_new && self.leaves_it_out()) {
            return Ok(());
        }
        self.photograph(&picture, at_us);
        self.make_room_for(at_us)?;
        self.record(picture, at_us)?;
        self.look_for_the_way_back();
        self.doubt_the_window();
        Ok(())
    }

    /// A window that shows nothing new can be a game that is paused, or one whose pictures
    /// Windows does not hand out any more. Then the monitor is recorded in its place, as it is
    /// for a window that has never shown anything. And the other way round.
    fn doubt_the_window(&mut self) {
        let (Some(camera), Some(card)) = (&self.camera, &self.card) else { return };
        let (Source::Window(hwnd_raw) | Source::Screen(hwnd_raw)) = camera.source else { return };
        // Only then the monitor shows what the window should.
        let is_alone = self.look.game_is_in_front && self.look.game_fills_its_screen;
        let same_for = if is_alone { camera.same_since.elapsed() } else { Duration::ZERO };
        let (now, video) = (Instant::now(), &self.cfg.video);
        let is_window = matches!(camera.source, Source::Window(_));
        let beside = if is_window { monitor_beside } else { window_beside };
        let is_stuck = self.second_look.finds_it_stuck(same_for, now, || beside(card, hwnd_raw, video));
        if is_stuck && is_window {
            self.window_is_stuck(hwnd_raw);
        } else if is_stuck {
            self.back_to_the_window("the game goes on, but the screen shows nothing new");
            self.shortcut.give_up();
        }
    }

    fn window_is_stuck(&mut self, hwnd_raw: isize) {
        tracing::warn!("The game goes on, but Windows hands out no more pictures of its window");
        let now = Instant::now();
        self.no_window = Some(NoWindow { hwnd_raw, since: now, tried_at: now, is_blank: true });
        self.has_news = true;
    }

    /// Ends the piece when it is full, or when what comes now does not fit to it.
    fn make_room_for(&mut self, at_us: i64) -> Result<()> {
        if self.reel.ended_us().is_some_and(|ended| at_us - ended > CAPTURE_GAP_SEAL_US) {
            let slept = slept_us();
            let has_slept = slept - std::mem::replace(&mut self.slept_us, slept) > 1_000_000;
            self.break_off(if has_slept { "The PC was asleep" } else { "The recorder had stopped" });
        }
        let Some(camera) = &mut self.camera else { return Ok(()) };
        let is_full = self.reel.pictures() >= camera.pictures_in_a_piece();
        let fit = camera.fit(&self.cfg.video, Instant::now());
        if fit != Fit::Fits {
            // The monitor has another size. From the first such picture on it has to be known
            // what else can be seen there.
            let area = camera.area();
            self.watch(area.or(self.area));
        }
        if is_full || fit == Fit::No {
            self.end_piece(Next::PictureAt(at_us));
        }
        if fit == Fit::No {
            if let (Some(camera), Some(card)) = (&mut self.camera, &self.card) {
                camera.change_encoder(card, &self.cfg.video)?;
            }
            self.has_news = true;
        }
        Ok(())
    }

    fn record(&mut self, picture: Picture, at_us: i64) -> Result<()> {
        let (Some(camera), Some(card)) = (&mut self.camera, &self.card) else { return Ok(()) };
        let nth = self.reel.pictures();
        let Some(encoded) = camera.encode(card, picture, at_us, nth)? else { return Ok(()) };
        let is_first = self.reel.ended_us().is_none();
        self.reel.add(encoded, || camera.new_piece(at_us));
        self.shared.vitals.frame_encoded();
        self.counted.pictures += 1;
        if is_first {
            self.retry.goes_well();
            if let Some(session) = &mut self.session {
                session.goes_on();
            }
            if matches!(self.source, Some(Source::Window(_))) {
                self.no_window = None;
            }
            self.has_news = true;
        }
        self.record_sound();
        Ok(())
    }

    fn record_sound(&mut self) {
        let marks_itself = self.cfg.audio.auto_highlight_audio_spikes;
        let is_loud_from = loud_from(self.cfg.audio.spike_threshold_db);
        // What a private window plays, and what is said meanwhile, is not for a clip either.
        for packet in self.sound.packets(self.look.private_window_is_in_front) {
            let is_time = packet.pts_us - self.last_mark_us >= requests::MARKS_APART_US;
            if marks_itself && packet.rms_db >= is_loud_from && is_time {
                self.last_mark_us = packet.pts_us;
                self.reel.mark(HighlightMarker {
                    id: Uuid::new_v4().to_string(),
                    timestamp_ms: (packet.pts_us / 1000).max(0) as u64,
                    kind: MarkerKind::AutoAudioSpike,
                    label: Some(format!("{} Spike", packet.track_name)),
                });
            }
            self.reel.add_sound(packet);
        }
    }

    /// Whether the pictures are back.
    fn look_again(&mut self) {
        let Some(camera) = &mut self.camera else { return };
        match camera.look() {
            Ok(Some(_)) => {
                camera.rest();
                (self.is_blind, self.is_locked, self.has_news) = (false, false, true);
                self.listen();
            }
            Ok(None) => {
                let since = camera.saw_at.elapsed();
                let is_locked = matches!(camera.why_blind(), Some(NoPicture::LockScreen));
                self.has_news |= is_locked != self.is_locked;
                self.is_locked = is_locked;
                if let (Source::Window(hwnd_raw), false) = (camera.source, camera.has_seen) {
                    if since >= WINDOW_ANSWERS_WITHIN {
                        let now = Instant::now();
                        self.no_window =
                            Some(NoWindow { hwnd_raw, since: now, tried_at: now, is_blank: true });
                    }
                }
                self.shared.vitals.set_capturing(!self.is_locked);
                if since >= DEAF_AFTER {
                    self.sound.record(false);
                }
            }
            Err(e) => self.failed(&e),
        }
    }

    /// The monitor can be given another place among the others, and a game for which the
    /// whole screen stands in can be moved to another one.
    fn follow_the_monitor(&mut self) {
        let Some(camera) = &self.camera else { return };
        if let Source::MonitorOf(hwnd_raw) = camera.source {
            if monitor_of(hwnd_raw).is_some_and(|monitor| Some(monitor) != camera.area()) {
                return self.stop_camera("The recorder had stopped");
            }
        }
        if let Some(area) = camera.area() {
            self.watch(Some(area));
        }
    }

    /// While the whole screen stands in for the game's window: whether that is still needed.
    fn try_the_window_again(&mut self, now: Instant) {
        let (Some(no_window), Some(card)) = (&mut self.no_window, &self.card) else { return };
        let is_idle = self.camera.is_none();
        let is_cheap = is_idle && !no_window.is_blank;
        let every = if is_cheap { WINDOW_ANSWERS_WITHIN } else { TRY_THE_WINDOW_EVERY };
        if !no_window.is_given_up() || now.duration_since(no_window.tried_at) < every {
            return;
        }
        no_window.tried_at = now;
        let can_be_had = if no_window.is_blank {
            // Only time can tell whether pictures come now, and that is not taken from a
            // recording that works.
            is_idle
        } else {
            Capture::start(card, Source::Window(no_window.hwnd_raw), &self.cfg.video).is_ok()
        };
        if can_be_had {
            self.no_window = None;
        }
    }

    /// Hands over what is there, and lets go of everything.
    fn finish(mut self) -> Result<(), HealthProblem> {
        // The next recorder can be at work already: what this one still does is not for the
        // light.
        self.shared.vitals = Arc::default();
        self.stop_camera("The recorder had stopped");
        if self.reel.waits() {
            self.lookout.look_now();
            let deadline = Instant::now() + Duration::from_millis(300);
            while self.reel.waits() {
                let Ok(look) = self.lookout.looks.recv_deadline(deadline) else { break };
                self.saw(look);
            }
            self.reel.keep_only_clean(HdrLightStats::default());
        }
        self.end_recording();
        self.serve_waiting(Instant::now());
        self.refuse_what_waits();
        let Self { reel, over, .. } = self;
        reel.store.close();
        over.map_or(Ok(()), Err)
    }
}

/// How loud a moment has to be to be marked by itself, as the mean of a short stretch. The
/// settings file can still hold the peak levels of earlier versions, which hardly any sound
/// reaches with its mean.
fn loud_from(setting_db: f32) -> f32 {
    if setting_db >= -9.0 {
        -6.0
    } else if setting_db >= -15.0 {
        -12.0
    } else {
        -18.0
    }
}
