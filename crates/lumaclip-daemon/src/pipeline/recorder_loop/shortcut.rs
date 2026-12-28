//! The way past the game's window.
//!
//! The game's window is what is recorded as a rule: nothing else is ever in that picture, and the
//! one of the monitor would cost the game as much or more. That is not so while the mouse pointer
//! can be seen over the game. As long as a window is captured, Windows draws the pointer into what
//! the monitor shows, instead of laying it on top, and for that it draws every picture of the game
//! once more. The monitor comes without that. But it shows whatever else there is on the screen.
//! So the monitor is recorded only while the pointer is there and nothing else but the game, and
//! the window as soon as that has changed.
//! Both go into the same recording: size, colours and encoder stay.
//!
//! It also means that the pointer is in the pictures of the monitor while a window is captured
//! beside it. Those are looked at and not recorded.

use super::*;
use crate::game_detect::pointer_is_in;

/// So long the mouse pointer has to be there before the monitor is tried, with nothing else beside
/// the game, and to be gone before the window is recorded again. Many games hide it now and then
/// for a moment, or show it for one.
const POINTER_STAYS_FOR: Duration = Duration::from_secs(10);
/// So long it is tried beside the window: whether the game can be seen there at all.
const TRIED_FOR: Duration = SECOND;
/// So long it is compared with the window, once it is recorded. Not during the trial: a busy
/// graphics card does not get both done in time, and the monitor misses half of the pictures.
const COMPARED_FOR: Duration = Duration::from_secs(3);
/// It can also have fewer pictures because the game has just begun to load something, and the
/// pointer in them for a moment only. So often in a row it is neither.
const TOO_OFTEN: u32 = 3;
/// Once no window is captured any more, Windows stops drawing the pointer into the pictures of the
/// monitor at once. When it has not done so by now, another program captures one, or the pointer
/// leaves a trail.
const POINTER_IS_OUT_WITHIN: Duration = Duration::from_millis(500);
/// What is needed to go on with the other one comes within this time, or not at all.
const PICTURE_WITHIN: Duration = SECOND;
/// Without a picture of the monitor for so long, the window is recorded again.
const SCREEN_ANSWERS_WITHIN: Duration = Duration::from_millis(250);
/// A window that Windows still hands out shows its first picture much sooner, also on a busy card.
/// While it is waited for, and the pointer shows, nothing new of the monitor is recorded. So the
/// wait ends here, and that has to be before the monitor is taken for one that does not answer.
const WINDOW_SHOWS_WITHIN: Duration = Duration::from_millis(150);
/// A monitor that does not show what the window shows will not do so in a minute either.
const NOT_AGAIN_WITHIN: Duration = Duration::from_secs(5 * 60);
/// While the game stands still or loads something, nobody can say whether both show the same.
const STILL_FOR: Duration = Duration::from_secs(10);
/// A notice of LumaClip's own is gone again by then.
const NOTICE_IS_OVER: Duration = Duration::from_secs(10);
/// Every change costs a moment, and is worth it only when the monitor can stay for longer.
const WORTH_IT_AFTER: Duration = Duration::from_secs(60);
const SHORTEST_WAIT: Duration = Duration::from_secs(2);
const LONGEST_WAIT: Duration = Duration::from_secs(120);

/// The monitor, while it is tried.
pub(super) trait Screen {
    /// Whether the game has shown something new on it since the last call.
    fn has_changed(&mut self) -> bool;
    /// Whether there is a picture to go on with.
    fn has_picture(&mut self) -> bool;
}

impl Screen for Capture {
    fn has_changed(&mut self) -> bool {
        match self {
            Self::Monitor(monitor) => monitor.has_changed().unwrap_or(false),
            Self::Window(_) => false,
        }
    }

    fn has_picture(&mut self) -> bool {
        matches!(self.newest_picture(), Ok(Some(picture)) if picture.texture().is_some())
    }
}

enum Stage<S> {
    /// The window is looked at: a game has to move before anything can be compared.
    Watching,
    /// Both are looked at.
    Trying(S),
    /// The monitor shows the game. With its next picture everything is known about it.
    Proven(S),
}

/// Finds out when the monitor can be recorded in place of the game's window.
pub(super) struct Shortcut<S> {
    stage: Stage<S>,
    /// When this stage began. `None`: the monitor is not to be recorded now.
    since: Option<Instant>,
    /// How many new pictures there were in this stage, of the window and of the monitor.
    of_window: u32,
    of_screen: u32,
    newest: u64,
    /// How many the window had in a second, until the monitor has been compared with it, and how
    /// often in a row the monitor was no match for it.
    usual: Option<f64>,
    fell_short: u32,
    not_before: Option<Instant>,
    /// How long to wait after the next time that it did not last.
    wait: Duration,
    taken_at: Option<Instant>,
    /// While the monitor is recorded: since when the mouse pointer cannot be seen, and since when
    /// it is in the pictures.
    no_pointer_since: Option<Instant>,
    in_it_since: Option<Instant>,
    pub(super) is_given_up: bool,
}

/// The game's window, about to take the place of the monitor again.
pub(super) struct WayBack {
    window: Capture,
    since: Instant,
    why: &'static str,
}

impl<S> Default for Shortcut<S> {
    fn default() -> Self {
        Self {
            stage: Stage::Watching,
            since: None,
            of_window: 0,
            of_screen: 0,
            newest: 0,
            usual: None,
            fell_short: 0,
            not_before: None,
            wait: SHORTEST_WAIT,
            taken_at: None,
            no_pointer_since: None,
            in_it_since: None,
            is_given_up: false,
        }
    }
}

impl<S: Screen> Shortcut<S> {
    /// To be called on every tick while the window is recorded. `costs_less`: the monitor shows
    /// nothing but the game, and would cost it less. `newest`: the number of the window's newest
    /// picture. Hands out the monitor, once, when it can be recorded in place of the window.
    pub(super) fn find(
        &mut self,
        now: Instant,
        costs_less: bool,
        newest: u64,
        fps: u32,
        open: impl FnOnce() -> Result<S>,
    ) -> Option<S> {
        self.of_window += u32::from(std::mem::replace(&mut self.newest, newest) != newest);
        let is_too_early = self.not_before.is_some_and(|from| now < from);
        if !costs_less || is_too_early || self.is_given_up {
            self.end();
            return None;
        }
        let Some(since) = self.since else {
            self.enter(Stage::Watching, now);
            return None;
        };
        let took = now.duration_since(since);
        // A third of the recording's frame rate is enough to compare.
        let moves = f64::from(self.of_window) * 3.0 >= f64::from(fps) * took.as_secs_f64();
        match &mut self.stage {
            Stage::Watching if took < POINTER_STAYS_FOR => {}
            Stage::Watching if !moves => self.enter(Stage::Watching, now),
            Stage::Watching => {
                self.usual = Some(f64::from(self.of_window) / took.as_secs_f64());
                match open() {
                    Ok(screen) => self.enter(Stage::Trying(screen), now),
                    Err(e) => self.fails(now, &format!("{e:#}")),
                }
            }
            Stage::Trying(screen) => {
                self.of_screen += u32::from(screen.has_changed());
                if took < TRIED_FOR {
                    return None;
                }
                let shows_the_game = self.of_screen * 10 >= self.of_window;
                match std::mem::replace(&mut self.stage, Stage::Watching) {
                    _ if !moves => self.rest(now, STILL_FOR),
                    Stage::Trying(screen) if shows_the_game => self.enter(Stage::Proven(screen), now),
                    _ => {
                        let (screen, window) = (self.of_screen, self.of_window);
                        self.fails(now, &format!("it showed {screen} pictures of {window}"));
                    }
                }
            }
            Stage::Proven(screen) => {
                if screen.has_picture() {
                    let proven = std::mem::replace(&mut self.stage, Stage::Watching);
                    self.end();
                    (self.taken_at, self.no_pointer_since, self.in_it_since) = (Some(now), None, None);
                    return if let Stage::Proven(screen) = proven { Some(screen) } else { None };
                }
                if took >= PICTURE_WITHIN {
                    if moves { self.fails(now, "no picture came") } else { self.rest(now, STILL_FOR) }
                }
            }
        }
        None
    }

    fn enter(&mut self, stage: Stage<S>, now: Instant) {
        (self.stage, self.since) = (stage, Some(now));
        (self.of_window, self.of_screen) = (0, 0);
    }

    /// Lets go of the monitor: Windows gives a program each of them only once.
    pub(super) fn end(&mut self) {
        (self.stage, self.since) = (Stage::Watching, None);
    }

    /// The monitor cannot take the place of the window now.
    pub(super) fn fails(&mut self, now: Instant, why: &str) {
        tracing::info!("The game's window stays in the picture, and not the whole screen: {why}");
        self.rest(now, NOT_AGAIN_WITHIN);
    }

    /// Not again for so long.
    pub(super) fn rest(&mut self, now: Instant, wait: Duration) {
        self.end();
        self.not_before = self.not_before.max(Some(now + wait));
    }

    /// The monitor is no match for the window. That can be chance.
    fn falls_short(&mut self, now: Instant, why: &'static str) -> Option<&'static str> {
        self.rest(now, STILL_FOR);
        self.fell_short += 1;
        self.is_given_up |= self.fell_short >= TOO_OFTEN;
        Some(why)
    }

    /// To be called on every tick while the monitor is recorded. `has_pointer`: Windows draws the
    /// mouse pointer into its pictures. `newest`: the number of the newest one. Says why the window
    /// is the better one again. It says so once. That the pointer is gone it says again after a
    /// while if nothing came of it, and that it is in the pictures until it is given up.
    pub(super) fn is_over(
        &mut self,
        now: Instant,
        costs_less: bool,
        has_pointer: bool,
        newest: u64,
    ) -> Option<&'static str> {
        self.of_screen += u32::from(std::mem::replace(&mut self.newest, newest) != newest);
        let stayed = self.taken_at.map_or(Duration::ZERO, |at| now.duration_since(at));
        if let Some(usual) = self.usual.take_if(|_| stayed >= COMPARED_FOR) {
            // The game itself is not equally fast all the time.
            if f64::from(self.of_screen) < usual * stayed.as_secs_f64() * 0.75 {
                return self.falls_short(now, "the screen shows fewer pictures than the window did");
            }
            self.fell_short = 0;
        }
        // Once it is given up that has been said, and the window could not be had.
        let has_pointer = has_pointer && !self.is_given_up;
        let in_it_since = self.in_it_since.take().filter(|_| has_pointer).unwrap_or(now);
        if now.duration_since(in_it_since) >= POINTER_IS_OUT_WITHIN {
            return self.falls_short(now, "Windows draws the mouse pointer into what the screen shows");
        }
        self.in_it_since = has_pointer.then_some(in_it_since);
        if costs_less {
            self.no_pointer_since = None;
            return None;
        }
        let since = self.no_pointer_since.get_or_insert(now);
        if now.duration_since(*since) < POINTER_STAYS_FOR {
            return None;
        }
        *since = now;
        Some("the mouse pointer is gone")
    }

    /// The window is recorded again. The sooner that was, the longer until the next time.
    pub(super) fn did_not_last(&mut self, now: Instant) {
        let stayed = self.taken_at.take().map_or(Duration::ZERO, |at| now.duration_since(at));
        if stayed >= WORTH_IT_AFTER {
            self.wait = SHORTEST_WAIT;
        }
        self.rest(now, self.wait);
        self.wait = (self.wait * 2).min(LONGEST_WAIT);
    }

    /// It had stopped showing the game: not again for this one.
    pub(super) fn give_up(&mut self) {
        self.end();
        self.is_given_up = true;
    }
}

impl Recorder {
    /// To be called on every tick before its picture is taken: from then on it can be one of the
    /// monitor.
    pub(super) fn take_the_shortcut(&mut self, at_us: i64) {
        let (Some(camera), Some(card)) = (&self.camera, &self.card) else { return };
        let Source::Window(hwnd_raw) = camera.source else { return };
        let (now, video, screen) = (Instant::now(), &self.cfg.video, Source::Screen(hwnd_raw));
        // Not in the middle of a screenshot, nor before the window's own first picture.
        let may_change = !self.shots.is_busy() && self.reel.ended_us().is_some();
        let may_change = may_change && !self.second_look.is_looking();
        let costs_less = self.look.game_is_alone && self.screen_costs_less() && may_change;
        let open = || {
            let capture = Capture::start(card, screen, video)?;
            let fits = camera.can_go_on_with(&capture, video);
            fits.then_some(capture).context("its pictures would not be like those of the window")
        };
        let found = self.shortcut.find(now, costs_less, camera.newest, video.fps, open);
        let Some(capture) = found else { return };
        // Only a picture tells for certain how large they are.
        let area = capture.area().filter(|_| camera.can_go_on_with(&capture, video));
        if area.is_none() {
            return self.shortcut.fails(now, "its pictures are not like those of the window");
        }
        self.end_piece(Next::PictureAt(at_us));
        // From here on it has to be known what else can be seen.
        self.reel.watch_from(at_us);
        self.go_on_with(capture, screen, area);
        tracing::info!(
            "The mouse pointer shows, and only the game beside it: the picture is taken from the screen now"
        );
    }

    /// Whether the picture of the monitor costs the game less than the one of its window. With the
    /// pointer drawn into the recording it does not: the monitor's picture is copied for that.
    pub(super) fn screen_costs_less(&self) -> bool {
        self.look.pointer_is_seen && !self.cfg.video.capture_cursor
    }

    fn go_on_with(&mut self, capture: Capture, source: Source, area: Option<RECT>) {
        self.second_look.end();
        if let Some(camera) = &mut self.camera {
            camera.go_on_with(capture, source);
        }
        self.source = Some(source);
        self.watch(area);
        self.has_news = true;
    }

    /// The last look at the windows found something else on the monitor that is recorded in
    /// place of the game's window, or something else in front.
    pub(super) fn is_not_alone(&mut self, look: &Look) {
        if look.game.is_some() && self.is_rolling() {
            return self.back_to_the_window("the game is not in front any more, or not alone there");
        }
        self.note_break("The game was closed");
        let light = self.light();
        self.reel.keep_only_clean(light);
        self.stop_camera("The game was closed");
    }

    /// Records the game's window again. What was taken of the monitor since the last clean
    /// look goes, and the picture before it stands until the window's first one: a clip that
    /// goes across this stays in one piece, and so does its sound.
    pub(super) fn back_to_the_window(&mut self, why: &str) {
        let (Some(Source::Screen(hwnd_raw)), Some(card)) = (self.source, &self.card) else { return };
        let window = match self.way_back.take() {
            Some(way_back) => Ok(way_back.window),
            None => Capture::start(card, Source::Window(hwnd_raw), &self.cfg.video),
        };
        let light = self.light();
        self.shortcut.did_not_last(Instant::now());
        match window {
            Ok(window) => {
                self.reel.go_on_from_the_last_clean(light);
                self.record_the_window(window, hwnd_raw, why);
                // What passes until its first picture is not missed.
                if let Some(camera) = &mut self.camera {
                    camera.pacer.reset();
                }
            }
            Err(e) => {
                tracing::debug!("The game's window cannot be recorded: {e:#}");
                self.note_break("The recorder had stopped");
                self.reel.keep_only_clean(light);
                self.stop_camera("The recorder had stopped");
                self.has_news = true;
            }
        }
    }

    /// The open piece has ended, and nothing of the monitor waits for a look any more.
    fn record_the_window(&mut self, window: Capture, hwnd_raw: isize, why: &str) {
        tracing::info!("The picture is taken from the game's window again: {why}");
        self.take_the_picture_again();
        self.reel.is_watched = false;
        self.go_on_with(window, Source::Window(hwnd_raw), None);
    }

    /// LumaClip is about to put a notice on the screen.
    pub(super) fn make_way_for_a_notice(&mut self) {
        self.shortcut.rest(Instant::now(), NOTICE_IS_OVER);
        self.open_the_way_back("LumaClip has something to say");
    }

    /// Whether a window is captured beside the monitor that is recorded. The mouse pointer is in
    /// the pictures of the monitor then, if there is one to be seen.
    fn has_a_window_beside(&self) -> bool {
        let is_screen = matches!(self.source, Some(Source::Screen(_)));
        is_screen && (self.way_back.is_some() || self.second_look.is_looking())
    }

    /// Whether the mouse pointer can be seen on the monitor that is recorded, or could be when
    /// somebody looked last.
    fn shows_the_pointer(&self) -> bool {
        self.look.pointer_is_seen || self.area.is_some_and(pointer_is_in)
    }

    /// To be called for every new picture. `true`: it has the mouse pointer in it and is left out.
    /// The one before it stands for another moment.
    pub(super) fn leaves_it_out(&mut self) -> bool {
        let is_left_out = self.has_a_window_beside() && self.shows_the_pointer();
        if is_left_out {
            // The monitor has shown something new. With that the second look is over.
            self.doubt_the_window();
            if let Some(camera) = &mut self.camera {
                camera.forget_what_was();
            }
        }
        is_left_out
    }

    /// There is time to have the window ready before the monitor is let go of: nothing has to be
    /// taken out of the recording for it.
    fn open_the_way_back(&mut self, why: &'static str) {
        let (Some(Source::Screen(hwnd_raw)), Some(card)) = (self.source, &self.card) else { return };
        if !self.is_rolling() || self.way_back.is_some() {
            return;
        }
        match Capture::start(card, Source::Window(hwnd_raw), &self.cfg.video) {
            Ok(window) => self.way_back = Some(WayBack { window, since: Instant::now(), why }),
            Err(e) => tracing::debug!("The game's window cannot be recorded: {e:#}"),
        }
    }

    /// To be called on every tick after its picture was taken. To open the window takes a while,
    /// and a picture that is taken after that shows more than was there at its time.
    pub(super) fn look_for_the_way_back(&mut self) {
        let is_screen = |camera: &&Camera| matches!(camera.source, Source::Screen(_));
        let Some(camera) = self.camera.as_ref().filter(is_screen) else { return };
        let (newest, costs_less) = (camera.newest, self.screen_costs_less());
        let has_pointer = self.look.pointer_is_seen && !camera.pointer_is_apart();
        if let Some(why) = self.shortcut.is_over(Instant::now(), costs_less, has_pointer, newest) {
            self.open_the_way_back(why);
        }
    }

    /// To be called on every tick before its picture is taken. The window takes over as soon as
    /// it has a picture and everything before that is known to be clean.
    pub(super) fn take_the_way_back(&mut self, at_us: i64) {
        let Some(WayBack { window, since, .. }) = &mut self.way_back else { return };
        let (is_there, since) = (matches!(window.newest_picture(), Ok(Some(_))), *since);
        if !is_there || !self.reel.is_all_clean() {
            let has_pointer = self.shows_the_pointer();
            let is_urgent = has_pointer && !is_there;
            let may_take = if is_urgent { WINDOW_SHOWS_WITHIN } else { PICTURE_WITHIN };
            if since.elapsed() >= may_take {
                self.way_back = None;
                if let Some(camera) = self.camera.as_mut().filter(|_| has_pointer) {
                    camera.count_from_now();
                }
            }
            return self.lookout.look_now();
        }
        let (Some(way_back), Some(Source::Screen(hwnd_raw))) = (self.way_back.take(), self.source)
        else {
            return;
        };
        self.end_piece(Next::PictureAt(at_us));
        self.shortcut.did_not_last(Instant::now());
        self.record_the_window(way_back.window, hwnd_raw, way_back.why);
    }

    /// For how long there may be no picture before something is done about it.
    pub(super) fn has_no_picture(&mut self) -> bool {
        let gone_for = self.camera.as_ref().map_or(Duration::ZERO, |camera| camera.saw_at.elapsed());
        if matches!(self.source, Some(Source::Screen(_))) && gone_for >= SCREEN_ANSWERS_WITHIN {
            self.back_to_the_window("the screen shows nothing");
            return false;
        }
        gone_for >= BLIND_AFTER
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::Stage as Studio;
    use super::*;
    use crate::pipeline::tests::{a_private_window_can_be_seen, the_monitor};
    use std::cell::Cell;
    use std::rc::Rc;
    use windows::Win32::UI::WindowsAndMessaging::GetShellWindow;

    /// A monitor that shows a new picture on so many of 60 ticks.
    struct Fake {
        shows: u32,
        tick: u32,
        has_picture: bool,
        is_open: Rc<Cell<bool>>,
    }

    impl Screen for Fake {
        fn has_changed(&mut self) -> bool {
            self.tick += 1;
            is_new(self.tick, self.shows)
        }

        fn has_picture(&mut self) -> bool {
            self.has_picture
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            self.is_open.set(false);
        }
    }

    /// Spreads `shows` new pictures over 60 ticks.
    fn is_new(tick: u32, shows: u32) -> bool {
        tick * shows / 60 != (tick - 1) * shows / 60
    }

    /// The pointer has to be there for ten seconds, and the trial takes one.
    const TAKES: f64 = 11.0;

    /// Recorded at 60 frames a second, of which the game shows a new picture on `game`, and the
    /// monitor on `screen`.
    struct Scene {
        shortcut: Shortcut<Fake>,
        start: Instant,
        tick: u32,
        number: u64,
        game: u32,
        screen: Result<u32, ()>,
        has_picture: bool,
        /// Windows draws the mouse pointer into the pictures of the monitor.
        has_pointer: bool,
        opened: u32,
        is_open: Rc<Cell<bool>>,
    }

    impl Scene {
        fn new(game: u32, screen: u32) -> Self {
            Self {
                shortcut: Shortcut::default(),
                start: Instant::now(),
                tick: 0,
                number: 0,
                game,
                screen: Ok(screen),
                has_picture: true,
                has_pointer: false,
                opened: 0,
                is_open: Rc::default(),
            }
        }

        fn now(&self) -> Instant {
            self.start + Duration::from_secs_f64(f64::from(self.tick) / 60.0)
        }

        /// For so long, or until the monitor is recorded: then after how many seconds.
        fn play(&mut self, secs: impl Into<f64>, costs_less: bool) -> Option<f64> {
            for n in 1..=(secs.into() * 60.0) as u32 {
                self.tick += 1;
                self.number += u64::from(is_new(self.tick, self.game));
                let (now, screen, has_picture) = (self.now(), self.screen, self.has_picture);
                let (opened, is_open) = (&mut self.opened, &self.is_open);
                let found = self.shortcut.find(now, costs_less, self.number, 60, || {
                    *opened += 1;
                    let shows = screen.map_err(|()| anyhow!("too many programs record the screen"))?;
                    assert!(!is_open.replace(true), "opened twice at the same time");
                    Ok(Fake { shows, tick: 0, has_picture, is_open: Rc::clone(is_open) })
                });
                if found.is_some() {
                    return Some(f64::from(n) / 60.0);
                }
            }
            None
        }

        /// The monitor is recorded and shows so many pictures a second, for so long or until that
        /// is over: then after how many seconds, and why.
        fn stay(
            &mut self,
            secs: impl Into<f64>,
            shows: u32,
            costs_less: bool,
        ) -> Option<(f64, &'static str)> {
            for n in 1..=(secs.into() * 60.0) as u32 {
                self.tick += 1;
                self.number += u64::from(is_new(self.tick, shows));
                let (now, has_pointer) = (self.now(), self.has_pointer);
                if let Some(why) = self.shortcut.is_over(now, costs_less, has_pointer, self.number) {
                    return Some((f64::from(n) / 60.0, why));
                }
            }
            None
        }

        fn go_back(&mut self) {
            self.shortcut.did_not_last(self.now());
        }
    }

    #[track_caller]
    fn found_after(found: Option<f64>, secs: f64) {
        let found = found.expect("the monitor is recorded");
        assert!((secs..secs + 0.2).contains(&found), "after {found} s");
    }

    #[test]
    fn a_game_that_shows_the_pointer_is_taken_from_the_screen_after_a_while() {
        // As fast as the recording, a little slower, and much slower.
        for fps in [60, 55, 21] {
            let mut scene = Scene::new(fps, fps);
            assert_eq!(scene.play(60, false), None);
            assert_eq!(scene.opened, 0, "not looked at while the window costs no more");
            found_after(scene.play(20, true), TAKES);
            assert_eq!(scene.opened, 1);
        }
    }

    #[test]
    fn a_pointer_that_goes_or_a_message_that_comes_begins_the_wait_anew() {
        let mut scene = Scene::new(60, 60);
        for _ in 0..5 {
            assert_eq!(scene.play(9, true), None);
            assert_eq!(scene.play(0.25, false), None);
        }
        assert_eq!(scene.opened, 0);
        // In the middle of the trial.
        assert_eq!(scene.play(10.5, true), None);
        assert!(scene.is_open.get());
        assert_eq!(scene.play(0.25, false), None);
        assert!(!scene.is_open.get(), "the monitor is let go of");
        found_after(scene.play(20, true), TAKES);
    }

    #[test]
    fn the_window_comes_back_when_the_pointer_has_been_gone_for_a_while() {
        let mut scene = Scene::new(60, 60);
        found_after(scene.play(20, true), TAKES);
        assert_eq!(scene.stay(60, 60, true), None);
        // Gone for a moment, as while the view is turned with the mouse.
        for _ in 0..5 {
            assert_eq!(scene.stay(9, 60, false), None);
            assert_eq!(scene.stay(1, 60, true), None);
        }
        let (after, why) = scene.stay(20, 60, false).expect("it is over");
        assert!((10.0..10.2).contains(&after) && why.contains("pointer"), "{why} after {after} s");
        // The window could not be had: that is not tried on every tick.
        let (after, _) = scene.stay(20, 60, false).expect("it is still over");
        assert!((10.0..10.2).contains(&after), "again after {after} s");

        // That time does not count when the monitor is taken the next time.
        assert_eq!(scene.stay(9, 60, false), None);
        scene.go_back();
        found_after(scene.play(20, true), 2.0 + TAKES);
        assert_eq!(scene.stay(9, 60, false), None);
    }

    #[test]
    fn a_screen_that_shows_fewer_pictures_than_the_window_did_is_left_again() {
        for (window, in_the_trial, screen, is_left) in [
            (60, 60, 60, false),
            // A busy graphics card, which does not get both done at once.
            (54, 31, 54, false),
            (60, 10, 60, false),
            // The game is a little slower by now.
            (54, 54, 45, false),
            (21, 21, 21, false),
            (54, 31, 31, true),
            (60, 60, 0, true),
        ] {
            let mut scene = Scene::new(window, in_the_trial);
            found_after(scene.play(20, true), TAKES);
            let left = scene.stay(60, screen, true);
            assert_eq!(left.is_some(), is_left, "{screen} pictures after {window}");
            let Some((after, why)) = left else { continue };
            assert!((3.0..3.2).contains(&after) && why.contains("fewer"), "{why} after {after} s");
            // The game can have begun to load something just then. Three times in a row it was
            // not that.
            for again in 2..=3 {
                scene.go_back();
                found_after(scene.play(60, true), 10.0 + TAKES);
                assert_eq!(scene.opened, again);
                assert!(scene.stay(60, screen, true).is_some());
            }
            scene.go_back();
            assert_eq!(scene.play(1000, true), None);
        }

        // Now and then it is the game.
        let mut scene = Scene::new(60, 60);
        for shows in [10, 60, 10, 10, 60, 10] {
            assert!(scene.play(60, true).is_some());
            assert_eq!(scene.stay(4, shows, true).is_some(), shows == 10);
            scene.go_back();
        }
    }

    #[test]
    fn a_screen_that_does_not_show_the_game_is_not_recorded() {
        for shows in [0, 1, 5] {
            let mut scene = Scene::new(60, shows);
            assert_eq!(scene.play(200, true), None, "{shows} pictures of 60");
            assert_eq!(scene.opened, 1);
            assert!(!scene.is_open.get());
            // It is tried again after five minutes.
            scene.screen = Ok(60);
            found_after(scene.play(200, true), 100.0 + 2.0 * TAKES);
        }
        // It cannot be had at all, or it stops just when it is to be recorded.
        let mut scene = Scene::new(60, 60);
        scene.screen = Err(());
        assert_eq!(scene.play(290, true), None);
        assert_eq!(scene.opened, 1);
        let mut scene = Scene::new(60, 60);
        scene.has_picture = false;
        assert_eq!(scene.play(290, true), None);
        assert_eq!((scene.opened, scene.is_open.get()), (1, false));
    }

    /// The pointer leaves a trail, or another program captures a window.
    #[test]
    fn a_screen_with_the_pointer_drawn_into_it_is_left_again() {
        let mut scene = Scene::new(60, 60);
        for again in 1..=3 {
            let wait = if again == 1 { 0.0 } else { 10.0 };
            found_after(scene.play(60, true), wait + TAKES);
            // Windows takes a moment to take it out, and can put it back for one.
            for _ in 0..3 {
                scene.has_pointer = true;
                assert_eq!(scene.stay(0.5, 60, true), None);
                scene.has_pointer = false;
                assert_eq!(scene.stay(0.02, 60, true), None);
            }
            scene.has_pointer = true;
            let (after, why) = scene.stay(60, 60, true).expect("the window is better");
            assert!((0.5..0.6).contains(&after) && why.contains("pointer"), "{why} after {after} s");
            scene.has_pointer = false;
            scene.go_back();
        }
        assert_eq!(scene.play(1000, true), None, "three times in a row");

        // Something else came first. The next time it begins anew.
        let mut scene = Scene::new(60, 60);
        scene.has_pointer = true;
        for wait in [0.0, 2.0] {
            found_after(scene.play(20, true), wait + TAKES);
            assert_eq!(scene.stay(0.4, 60, true), None);
            scene.go_back();
        }

        // The window could not be had, and it is said again. Then it was over after all.
        let mut scene = Scene::new(60, 60);
        found_after(scene.play(20, true), TAKES);
        scene.has_pointer = true;
        assert!(scene.stay(1, 60, true).is_some() && scene.stay(1, 60, true).is_some());
        assert_eq!(scene.shortcut.fell_short, 2);
        scene.has_pointer = false;
        assert_eq!(scene.stay(60, 60, true), None);
        assert_eq!(scene.shortcut.fell_short, 0);

        // Or it was not. The third time is the last, whatever comes after that.
        let mut scene = Scene::new(60, 60);
        found_after(scene.play(20, true), TAKES);
        scene.has_pointer = true;
        assert!([(); 3].iter().all(|()| scene.stay(1, 60, true).is_some()));
        assert_eq!(scene.stay(60, 60, true), None);
        assert!(scene.stay(20, 60, false).is_some_and(|(_, why)| why.contains("gone")));
        scene.go_back();
        assert_eq!(scene.play(1000, true), None);
    }

    /// Without a new picture for longer the monitor would be taken for one that does not answer.
    #[test]
    fn a_window_that_does_not_answer_is_let_go_of_before_the_monitor_is() {
        let a_few_pictures = SECOND / 60 * 4;
        assert!(WINDOW_SHOWS_WITHIN + a_few_pictures < SCREEN_ANSWERS_WITHIN);
    }

    #[test]
    fn a_menu_that_stands_still_waits_for_the_game_to_move() {
        let mut scene = Scene::new(3, 3);
        assert_eq!(scene.play(60, true), None);
        assert_eq!(scene.opened, 0, "it would not say anything");
        scene.game = 60;
        scene.screen = Ok(60);
        assert!(scene.play(22, true).is_some());

        // It stops during the trial.
        let mut scene = Scene::new(60, 0);
        assert_eq!(scene.play(10.1, true), None);
        scene.game = 0;
        assert_eq!(scene.play(5, true), None);
        assert_eq!((scene.opened, scene.is_open.get()), (1, false));
        (scene.game, scene.screen) = (60, Ok(60));
        assert!(scene.play(20, true).is_some(), "that says nothing against the monitor");

        // Or right after it, when the next picture is waited for.
        let mut scene = Scene::new(60, 60);
        scene.has_picture = false;
        assert_eq!(scene.play(11.1, true), None);
        assert!(scene.is_open.get());
        scene.game = 0;
        assert_eq!(scene.play(5, true), None);
        assert_eq!((scene.opened, scene.is_open.get()), (1, false));
        (scene.game, scene.has_picture) = (60, true);
        assert!(scene.play(20, true).is_some(), "nor does that");
    }

    #[test]
    fn a_screen_that_is_never_free_for_long_is_tried_less_and_less_often() {
        let mut scene = Scene::new(60, 60);
        found_after(scene.play(20, true), TAKES);
        for wait in [2.0, 4.0, 8.0, 16.0, 32.0, 64.0, 120.0, 120.0] {
            // Not even a minute.
            scene.tick += 60 * 50;
            scene.go_back();
            found_after(scene.play(200, true), wait + TAKES);
        }
        // This time it stays for a while.
        scene.tick += 60 * 61;
        scene.go_back();
        found_after(scene.play(200, true), 2.0 + TAKES);

        scene.shortcut.give_up();
        assert_eq!(scene.play(400, true), None);
    }

    /// A message can still be on its way when the window is already recorded again.
    #[test]
    fn a_rest_is_never_cut_short_by_a_shorter_one() {
        let mut scene = Scene::new(60, 60);
        scene.shortcut.rest(scene.now(), Duration::from_secs(10));
        scene.shortcut.rest(scene.now(), Duration::from_secs(1));
        found_after(scene.play(30, true), 10.0 + TAKES);
    }

    /// How many of the pictures that were recorded are no repeats.
    fn new_ones(recorder: &Recorder) -> u64 {
        recorder.counted.pictures - recorder.camera.as_ref().unwrap().repeated
    }

    /// Takes a picture. The mouse pointer is not in it.
    #[track_caller]
    fn film(recorder: &mut Recorder) {
        let is_seen = |recorder: &Recorder| recorder.area.is_some_and(pointer_is_in);
        let (before, was_seen) = (new_ones(recorder), is_seen(recorder));
        recorder.take_picture().expect("a picture");
        if new_ones(recorder) > before && was_seen && is_seen(recorder) {
            let is_apart = recorder.camera.as_ref().unwrap().pointer_is_apart();
            assert!(is_apart, "the pointer is in the recording");
        }
    }

    /// Takes pictures until something is so.
    #[track_caller]
    fn film_until(recorder: &mut Recorder, mut is_so: impl FnMut(&mut Recorder) -> bool) {
        let started = Instant::now();
        while !is_so(recorder) {
            assert!(started.elapsed() < Duration::from_secs(3), "it never was so");
            film(recorder);
        }
    }

    /// Whether the mouse pointer comes out of the pictures of the monitor. `None`: it cannot be seen
    /// there at all. `is_apart` takes the next picture.
    fn comes_out(area: RECT, mut is_apart: impl FnMut() -> bool) -> Option<bool> {
        let (was_there, started) = (pointer_is_in(area), Instant::now());
        while started.elapsed() < POINTER_IS_OUT_WITHIN / 2 {
            if is_apart() {
                return Some(true);
            }
        }
        (was_there && pointer_is_in(area)).then_some(false)
    }

    /// Live GPU test (skipped where that is not available), with the real captures and the real
    /// encoder. The window of the desktop is as large as the monitor and stands in for the one of
    /// a game. Nothing of this can be seen, and nothing of it is kept.
    #[test]
    fn a_recording_goes_to_the_screen_and_back_in_one_piece() {
        let _turn = the_monitor();
        let desktop = unsafe { GetShellWindow() }.0 as isize;
        let (window, screen) = (Source::Window(desktop), Source::Screen(desktop));
        let mut studio = Studio::new(|_| {});
        let recorder = &mut studio.recorder;
        let video = recorder.cfg.video.clone();
        let card = Card::open().ok().filter(|_| !a_private_window_can_be_seen(&recorder.cfg));
        let start = |card: &Card, source| Capture::start(card, source, &video);
        let monitor = card.as_ref().and_then(|card| start(card, screen).ok());
        let Some((card, Capture::Monitor(mut monitor))) = card.zip(monitor) else {
            eprintln!("skipping: the desktop cannot be recorded in this session");
            return studio.end();
        };
        let area = monitor.area().expect("where it is");
        let is_out = comes_out(area, || {
            thread::sleep(Duration::from_millis(5));
            drop(monitor.acquire_latest_picture());
            monitor.pointer_is_apart()
        });
        if is_out != Some(true) {
            eprintln!("skipping: no pointer can be seen, or another program captures a window");
            return studio.end();
        }
        let capture = start(&card, window).expect("the window of the desktop");
        let camera = Camera::new(&card, capture, window, &video).expect("camera");
        if !camera.can_go_on_with(&Capture::Monitor(monitor), &video) {
            // That window covers all monitors. And one that is turned is not taken.
            eprintln!("skipping: the desktop is not what a single monitor shows");
            return studio.end();
        }
        let (name, exe) = ("Desktop".to_string(), "explorer.exe".to_string());
        let game = Arc::new(Game { hwnd_raw: desktop, pid: 1, name, exe, path: None });
        recorder.begin_session(Subject::Game(Arc::clone(&game)), window);
        (recorder.card, recorder.camera, recorder.source) = (Some(card), Some(camera), Some(window));
        recorder.look =
            Look { game: Some(game), game_is_alone: true, pointer_is_seen: true, ..Look::default() };
        film_until(recorder, |recorder| recorder.reel.pictures() >= 10);

        // As long as the second look lasts it has the monitor to itself.
        let is_looked_for = |recorder: &mut Recorder| {
            recorder.shortcut.enter(Stage::Watching, Instant::now());
            recorder.take_the_shortcut(0);
            recorder.shortcut.since.is_some()
        };
        let beside = || Ok(Box::new(|| Beside::Nothing) as Monitor);
        recorder.second_look.finds_it_stuck(Duration::from_secs(60), Instant::now(), beside);
        assert!(!is_looked_for(recorder));
        recorder.second_look.end();
        assert!(is_looked_for(recorder));

        let is_from = |recorder: &Recorder, source| {
            let camera = recorder.camera.as_ref().expect("the camera stays");
            assert_eq!(recorder.source, Some(camera.source));
            assert_eq!(recorder.reel.is_watched, camera.source.is_monitor());
            assert_eq!(recorder.area.is_some(), camera.source.is_monitor());
            camera.source == source
        };
        let next_is_without_pointer = |recorder: &mut Recorder| {
            film(recorder);
            recorder.camera.as_ref().unwrap().pointer_is_apart()
        };
        let (mut of_the_other, mut came_at_once) = (None, 0);
        for ends_with in ["a message", "a notice", "the pointer gone", "another program"] {
            let monitor = start(recorder.card.as_ref().unwrap(), screen).expect("the monitor is free");
            recorder.shortcut = Shortcut::default();
            recorder.shortcut.enter(Stage::Proven(monitor), Instant::now());
            film_until(recorder, |recorder| is_from(recorder, screen));
            let came_out = comes_out(area, || next_is_without_pointer(recorder));
            assert_ne!(came_out, Some(false), "the pointer is in the recording");
            film_until(recorder, |recorder| recorder.reel.pictures() > 0);
            // The second look at the window, because the monitor has shown the same for a while.
            let before = new_ones(recorder);
            let beside = || window_beside(recorder.card.as_ref().unwrap(), desktop, &video);
            recorder.second_look = SecondLook::default();
            recorder.second_look.finds_it_stuck(Duration::from_secs(60), Instant::now(), beside);
            assert!(recorder.second_look.is_looking());
            film_until(recorder, |recorder| !recorder.second_look.is_looking());
            assert_eq!(new_ones(recorder), before, "the pointer is in the recording");
            let camera = recorder.camera.as_mut().unwrap();
            let left_out = camera.newest;
            let next = camera.look().expect("a monitor");
            assert!(next.is_none() || camera.newest > left_out, "it can be recorded after all");
            drop(next);
            // Nor is what came beside a window that was waited for in vain.
            recorder.open_the_way_back("it is only tried");
            recorder.way_back.as_mut().unwrap().since = Instant::now().checked_sub(SECOND).unwrap();
            thread::sleep(Duration::from_millis(10));
            film(recorder);
            assert!(recorder.way_back.is_none() && is_from(recorder, screen));
            came_at_once += new_ones(recorder) - before;
            film_until(recorder, |recorder| recorder.reel.pictures() >= 10);
            let clean_at_us = qpc_now_us();
            let clean = Look { area: recorder.area, clean_at_us, ..recorder.look.clone() };
            recorder.saw(clean.clone());
            assert!(recorder.reel.is_all_clean() && is_from(recorder, screen));
            film_until(recorder, |recorder| recorder.reel.pictures() >= 20);
            match ends_with {
                "a message" => recorder.saw(Look { game_is_alone: false, ..clean.clone() }),
                "a notice" => recorder.make_way_for_a_notice(),
                // It captures a window for as long as it likes, and with that the pointer is in the
                // pictures of the monitor.
                "another program" => {
                    of_the_other = start(recorder.card.as_ref().unwrap(), window).ok();
                    let started = Instant::now();
                    while recorder.way_back.is_none() {
                        assert!(started.elapsed() < SECOND, "that does not matter");
                        recorder.take_picture().expect("a picture");
                    }
                    assert_eq!(recorder.shortcut.fell_short, 1);
                }
                _ => {
                    // As long as the pointer is not in the pictures the monitor stays.
                    let started = Instant::now();
                    film_until(recorder, |_| started.elapsed() > POINTER_IS_OUT_WITHIN * 3 / 2);
                    let is_left = recorder.way_back.is_some() && pointer_is_in(area);
                    assert!(!is_left, "it is left again at once");
                    recorder.look.pointer_is_seen = false;
                    let long_ago = Instant::now().checked_sub(POINTER_STAYS_FOR);
                    recorder.shortcut.no_pointer_since = long_ago;
                }
            }
            if ends_with == "the pointer gone" {
                film_until(recorder, |recorder| recorder.way_back.is_some());
            }
            // Also when it was hidden at the last look, and is there again.
            if ends_with != "a message" && pointer_is_in(area) {
                let before = new_ones(recorder);
                let is_out = [(); 4].map(|()| next_is_without_pointer(recorder));
                eprintln!("a window is captured beside it, the pointer is not in it: {is_out:?}");
                assert_eq!(new_ones(recorder), before, "the pointer is in the recording");
            }
            if ends_with != "a message" {
                assert!(recorder.way_back.is_some(), "{ends_with}");
                assert!(is_from(recorder, screen), "nobody knows yet whether all of that is clean");
                film_until(recorder, |recorder| {
                    recorder.saw(Look { clean_at_us: qpc_now_us(), ..clean.clone() });
                    is_from(recorder, window)
                });
            }
            assert!(is_from(recorder, window), "{ends_with}");
            film_until(recorder, |recorder| recorder.reel.pictures() >= 10);
            recorder.look = clean;
        }
        drop(of_the_other);
        assert!(came_at_once < 4, "that is recorded: the one without the pointer takes longer");

        recorder.end_piece(Next::Nothing);
        assert!(!recorder.reel.waits());
        let gaps = recorder.session.as_ref().unwrap().footage(Vec::new()).gaps;
        assert!(gaps.is_empty(), "{gaps:?}");
        studio.wait_until_written();
        let snapshot = studio.recorder.reel.store.order(60).unwrap().wait(Duration::from_secs(5));
        let pieces: Vec<_> = snapshot.read().map(|piece| piece.expect("a piece")).collect();
        let pictures: Vec<usize> = pieces.iter().map(|piece| piece.video_packets.len()).collect();
        eprintln!("pictures in each piece: {pictures:?}");
        assert_eq!(pieces.len(), 9, "{pictures:?}");
        for (nth, pair) in pieces.windows(2).enumerate() {
            let [before, after] = pair else { unreachable!() };
            assert!(after.video_packets[0].is_keyframe);
            assert_eq!(before.sequence_header, after.sequence_header);
            let last_us = before.video_packets.last().unwrap().pts_us;
            let stood_ms = (after.video_packets[0].pts_us - last_us) / 1000;
            eprintln!("change {}: the picture stood for {stood_ms} ms", nth + 1);
            assert!((0..1000).contains(&stood_ms), "{stood_ms} ms");
        }
        studio.end();
    }
}
