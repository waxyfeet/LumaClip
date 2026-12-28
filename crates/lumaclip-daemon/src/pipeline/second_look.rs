//! Whether a window that shows nothing new is only standing still.
//!
//! Windows can stop handing out the pictures of a window although the game in it goes on,
//! above all when the game takes the screen for itself. The recorder then repeats the last
//! picture, just as it does for a game that is paused. Which of the two it is only the
//! monitor knows, and it is looked at for a moment. No longer than that, because it also
//! shows what is beside the game.
//!
//! While the monitor is recorded in place of the window it is the other way round: then the
//! window is looked at. When the mouse pointer can be seen, that alone puts it into what the
//! monitor shows. With something new there the look is over: the monitor had only stood still.

use super::*;

/// A window that has shown the same for so long is doubted.
const DOUBTED_AFTER: Duration = Duration::from_secs(5);
/// The monitor is looked at so many times, two seconds in all.
const STEPS: u32 = 20;
const STEP: Duration = Duration::from_millis(100);
/// A game that goes on shows something new nearly every time.
const MOVES_IN: u32 = 16;
/// Every look costs the game a little.
const NOT_AGAIN_WITHIN: Duration = Duration::from_secs(30);

/// What there was to see on the monitor since the last time it was asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Beside {
    /// Nothing, or something small beside the game.
    Nothing,
    SomethingNew,
    /// Windows takes the monitor away from everyone who looks at it.
    Taken,
}

pub(super) type Monitor = Box<dyn FnMut() -> Beside>;

#[derive(Default)]
pub(super) struct SecondLook {
    monitor: Option<Monitor>,
    began: Option<Instant>,
    steps: u32,
    moved_in: u32,
    is_shut_out: bool,
}

impl SecondLook {
    /// To be called on every turn. `same_for`: how long the window has shown the same picture;
    /// zero when there is no reason to doubt it. `true`, once: the game goes on, and Windows
    /// does not hand out its window any more.
    pub(super) fn finds_it_stuck(
        &mut self,
        same_for: Duration,
        now: Instant,
        open: impl FnOnce() -> Result<Monitor>,
    ) -> bool {
        if same_for < DOUBTED_AFTER {
            self.end();
            return false;
        }
        let since_the_last = self.began.map(|began| now.duration_since(began));
        let Some(ask) = &mut self.monitor else {
            if since_the_last.map_or(true, |since| since >= NOT_AGAIN_WITHIN) {
                (self.began, self.steps, self.moved_in) = (Some(now), 0, 0);
                match open() {
                    Ok(monitor) => self.monitor = Some(monitor),
                    Err(e) => tracing::debug!("The monitor cannot be looked at: {e:#}"),
                }
            }
            return false;
        };
        if since_the_last.is_some_and(|since| since < STEP * (self.steps + 1)) {
            return false;
        }
        let beside = ask();
        self.steps += 1;
        self.moved_in += u32::from(beside == Beside::SomethingNew);
        if self.steps < STEPS {
            return false;
        }
        self.monitor = None;
        self.is_shut_out = beside == Beside::Taken;
        self.moved_in >= MOVES_IN
    }

    /// The window shows nothing new, and Windows does not let anyone look at the monitor
    /// either: a game in exclusive full screen. Nobody knows whether it stands still, so its
    /// window is recorded as before, and the user is told.
    pub(super) fn is_shut_out(&self) -> bool {
        self.is_shut_out
    }

    /// It has the monitor, and nobody else in this program can have it. Or the window, while the
    /// monitor is recorded.
    pub(super) fn is_looking(&self) -> bool {
        self.monitor.is_some()
    }

    /// Lets go of the monitor: Windows gives a program each of them only once.
    pub(super) fn end(&mut self) {
        (self.monitor, self.is_shut_out) = (None, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;
    use Beside::*;

    /// A window that shows the same from `still_from` on, at 60 turns a second, and what the
    /// monitor beside it does.
    struct Scene {
        look: SecondLook,
        start: Instant,
        turn: u64,
        opened: Rc<Cell<u32>>,
        is_open: Rc<Cell<bool>>,
    }

    struct Open(Rc<Cell<bool>>);

    impl Drop for Open {
        fn drop(&mut self) {
            self.0.set(false);
        }
    }

    impl Scene {
        fn new() -> Self {
            Self {
                look: SecondLook::default(),
                start: Instant::now(),
                turn: 0,
                opened: Rc::default(),
                is_open: Rc::default(),
            }
        }

        /// For so long. `beside`: what the monitor shows, by the number of the step. Returns
        /// after how many seconds the window was found stuck.
        fn play(&mut self, secs: u64, still_from: f32, beside: fn(u32) -> Beside) -> Option<f32> {
            for _ in 0..secs * 60 {
                self.turn += 1;
                let at = self.turn as f32 / 60.0;
                let same_for = Duration::from_secs_f32((at - still_from).max(0.0));
                let now = self.start + Duration::from_secs_f32(at);
                let (opened, is_open) = (&self.opened, &self.is_open);
                let is_stuck = self.look.finds_it_stuck(same_for, now, || {
                    assert!(!is_open.replace(true), "opened twice at the same time");
                    opened.set(opened.get() + 1);
                    let (open, mut step) = (Open(Rc::clone(is_open)), 0);
                    Ok(Box::new(move || {
                        let _held = &open;
                        step += 1;
                        beside(step)
                    }))
                });
                if is_stuck {
                    assert!(!self.is_open.get(), "the recorder wants the monitor itself now");
                    return Some(at);
                }
            }
            None
        }
    }

    fn new_if(is_new: bool) -> Beside {
        if is_new { SomethingNew } else { Nothing }
    }

    #[test]
    fn a_game_that_goes_on_without_its_window_is_found_within_seconds() {
        let mut scene = Scene::new();
        assert_eq!(scene.play(10, 100.0, |_| SomethingNew), None, "the window shows new pictures");
        assert_eq!(scene.opened.get(), 0);
        let found = scene.play(20, 10.0, |_| SomethingNew).expect("found");
        assert!((17.0..17.2).contains(&found), "{found} s");
        assert_eq!(scene.opened.get(), 1);
        // Not every single step has to have something new, as at the start of a level.
        let mut scene = Scene::new();
        assert!(scene.play(8, 0.0, |step| new_if(step % 6 != 0)).is_some());
    }

    /// The whole screen shows more than the game: nobody goes over to it without need.
    #[test]
    fn a_game_that_stands_still_stays_with_its_window() {
        // A menu, with nothing else on the screen; a notification that comes in; a clock.
        for beside in
            [|step| new_if(step == 1), |step| new_if(step < 12), |step| new_if(step % 5 == 0)]
        {
            let mut scene = Scene::new();
            assert_eq!(scene.play(100, 0.0, beside), None);
            // After 5 seconds, and then once in half a minute.
            assert_eq!(scene.opened.get(), 4);
            assert!(!scene.is_open.get() && !scene.look.is_shut_out());
        }
    }

    #[test]
    fn the_look_ends_when_the_window_shows_something_or_the_recording_breaks_off() {
        let mut scene = Scene::new();
        assert_eq!(scene.play(6, 0.0, |_| SomethingNew), None);
        assert!(scene.is_open.get() && scene.look.is_looking());
        // The next picture comes: a loading screen is over.
        assert_eq!(scene.play(1, 6.0, |_| SomethingNew), None);
        assert!(!scene.is_open.get());
        // Still again: the half minute counts from the last look.
        assert_eq!(scene.play(26, 7.0, |_| SomethingNew), None);
        assert_eq!(scene.opened.get(), 1);
        let found = scene.play(10, 7.0, |_| SomethingNew).expect("found");
        assert!((37.0..37.2).contains(&found), "{found} s");

        let mut scene = Scene::new();
        scene.play(6, 0.0, |_| SomethingNew);
        scene.look.end();
        assert!(!scene.is_open.get() && !scene.look.is_looking());
        assert_eq!(scene.play(20, 0.0, |_| SomethingNew), None, "and does not begin again at once");
    }

    /// It can be a menu, whose window goes on being the only picture there is.
    #[test]
    fn a_screen_that_nobody_may_look_at_is_told_and_the_window_stays() {
        let mut scene = Scene::new();
        // Each time Windows grants it there is one picture.
        assert_eq!(scene.play(6, 0.0, |step| if step < 4 { SomethingNew } else { Taken }), None);
        assert!(!scene.look.is_shut_out(), "not before it is certain");
        assert_eq!(scene.play(40, 0.0, |_| Taken), None);
        assert!(scene.look.is_shut_out(), "told all the while, not only during a look");
        assert_eq!(scene.opened.get(), 2);
        // The game gets a window, or the menu is closed.
        assert_eq!(scene.play(1, 46.0, |_| Taken), None);
        assert!(!scene.look.is_shut_out());
    }

    #[test]
    fn a_monitor_that_cannot_be_looked_at_changes_nothing() {
        let (mut look, start, mut tried) = (SecondLook::default(), Instant::now(), 0);
        for turn in 0..60 * 60 {
            let same_for = Duration::from_millis(turn * 1000 / 60);
            assert!(!look.finds_it_stuck(same_for, start + same_for, || {
                tried += 1;
                Err(anyhow!("too many programs record the screen"))
            }));
        }
        assert_eq!(tried, 2);
        assert!(!look.is_shut_out());
    }
}
