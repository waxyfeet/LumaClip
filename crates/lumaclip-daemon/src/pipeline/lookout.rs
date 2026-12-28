//! What the recorder has looked up again and again: which game there is, whether a private
//! window can be seen, whether the folders are there. Windows can take its time to answer,
//! so this is done on threads of their own and never on the one that captures.

use super::*;
use crate::game_detect::{
    a_private_window_is_in_front, fills_its_screen, is_alone, monitor_area, pointer_is_in,
    private_name, private_window_in, window_title, ForegroundWindowInfo,
};
use lumaclip_core::PrivacyGuardConfig;
use parking_lot::Condvar;
use windows::core::PWSTR;
use windows::Win32::Foundation::RECT;
use windows::Win32::System::RemoteDesktop::{
    WTSFreeMemory, WTSQuerySessionInformationW, WTSSessionInfoEx, WTSINFOEXW,
    WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION, WTS_SESSIONSTATE_LOCK,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, IsIconic,
};

const LOOK_FOR_GAMES_EVERY: Duration = Duration::from_millis(250);
/// While a monitor is recorded because the game is alone on it. When that ends, the pictures
/// since the last look go, and the shorter that is, the less is missing in a clip.
const LOOK_WHETHER_ALONE_EVERY: Duration = Duration::from_millis(50);
const LOOK_AT_FOLDERS_EVERY: Duration = Duration::from_secs(15);
/// What a recording leaves free on its drive: Windows and the game need some too.
const KEEP_FREE_BYTES: u64 = 1 << 30;

/// A thread that looks at something every now and then, and at once when it is asked to. It
/// ends when this is dropped, and nobody waits for it.
pub(super) struct Watch<W, L> {
    shared: Arc<Shared<W>>,
    pub(super) looks: Receiver<L>,
}

struct Shared<W> {
    ask: Mutex<Ask<W>>,
    asked: Condvar,
}

struct Ask<W> {
    wishes: Arc<W>,
    now: bool,
    stop: bool,
}

impl<W> Shared<W> {
    fn change(&self, change: impl FnOnce(&mut Ask<W>)) {
        change(&mut self.ask.lock());
        self.asked.notify_one();
    }

    /// Waits until it is time to look. `None`: never again.
    fn next(&self, every: impl Fn(&W) -> Duration) -> Option<Arc<W>> {
        let mut ask = self.ask.lock();
        if !ask.now && !ask.stop {
            let every = every(&ask.wishes);
            self.asked.wait_for(&mut ask, every);
        }
        ask.now = false;
        (!ask.stop).then(|| Arc::clone(&ask.wishes))
    }
}

impl<W: Clone + Send + Sync + 'static, L: Send + 'static> Watch<W, L> {
    /// `look` hands out what is worth telling.
    fn start(
        name: &str,
        every: impl Fn(&W) -> Duration + Send + 'static,
        wishes: W,
        mut look: impl FnMut(&W) -> Option<L> + Send + 'static,
    ) -> Result<Self> {
        let ask = Ask { wishes: Arc::new(wishes), now: true, stop: false };
        let shared = Arc::new(Shared { ask: Mutex::new(ask), asked: Condvar::new() });
        let (tell, looks) = unbounded();
        let watched = Arc::clone(&shared);
        thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                while let Some(wishes) = watched.next(&every) {
                    // One look that goes wrong must not end the looking.
                    let look = std::panic::AssertUnwindSafe(|| look(&wishes));
                    let seen = std::panic::catch_unwind(look).unwrap_or_else(|payload| {
                        tracing::error!("Looking around failed: {}", panic_text(payload.as_ref()));
                        None
                    });
                    if seen.is_some_and(|seen| tell.send(seen).is_err()) {
                        return;
                    }
                }
            })
            .with_context(|| format!("Failed to start the thread {name}"))?;
        Ok(Self { shared, looks })
    }

    /// Changes what is looked for, and has it looked for now.
    pub(super) fn ask(&self, change: impl FnOnce(&mut W)) {
        self.shared.change(|ask| {
            change(Arc::make_mut(&mut ask.wishes));
            ask.now = true;
        });
    }

    pub(super) fn look_now(&self) {
        self.shared.change(|ask| ask.now = true);
    }
}

impl<W, L> Drop for Watch<W, L> {
    fn drop(&mut self) {
        self.shared.change(|ask| ask.stop = true);
    }
}

pub(super) type Lookout = Watch<Wishes, Look>;

/// What is looked for among the windows.
#[derive(Debug, Clone)]
pub(super) struct Wishes {
    privacy: PrivacyGuardConfig,
    ignored: Vec<String>,
    forced: Vec<String>,
    /// The part of the desktop that is recorded, while a whole monitor is. The picture of a
    /// game's own window never shows another one.
    pub(super) area: Option<RECT>,
    /// The monitor stands in for the game's window: nothing else may be kept of it.
    pub(super) only_the_game: bool,
    /// The monitor can be recorded in place of the game's window: while the mouse pointer can be
    /// seen, but nothing else at all. See [`Look::game_is_alone`] and [`Look::pointer_is_seen`].
    pub(super) if_alone: bool,
    /// A recording is under way: no other game takes the place of this one while it runs.
    pub(super) keep_game: bool,
}

impl Wishes {
    pub(super) fn of(cfg: &AppConfig) -> Self {
        Self {
            privacy: cfg.privacy.clone(),
            ignored: cfg.video.ignored_game_executables.clone(),
            forced: cfg.video.forced_game_executables.clone(),
            area: None,
            only_the_game: false,
            if_alone: false,
            keep_game: false,
        }
    }

    pub(super) fn follow(&mut self, cfg: &AppConfig) {
        let Self { area, only_the_game, if_alone, keep_game, .. } = *self;
        *self = Self { area, only_the_game, if_alone, keep_game, ..Self::of(cfg) };
    }

    /// The monitor that is recorded because the game is alone on it.
    fn alone_on(&self) -> Option<RECT> {
        self.area.filter(|_| self.if_alone)
    }

    /// Where a private window that is seen pauses the recording. Where nothing else may be seen at
    /// all it does not: the game's own window is recorded again.
    fn private_in(&self) -> Option<RECT> {
        self.area.filter(|_| !self.if_alone)
    }

    fn look_every(&self) -> Duration {
        self.alone_on().map_or(LOOK_FOR_GAMES_EVERY, |_| LOOK_WHETHER_ALONE_EVERY)
    }
}

/// The game, with the window that shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Game {
    pub(super) hwnd_raw: isize,
    pub(super) pid: u32,
    pub(super) name: String,
    pub(super) exe: String,
    pub(super) path: Option<String>,
}

/// What there was to see.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Look {
    pub(super) game: Option<Arc<Game>>,
    pub(super) game_is_in_front: bool,
    pub(super) game_fills_its_screen: bool,
    pub(super) game_is_minimised: bool,
    /// The game is in front, fills its monitor, and no other program shows anything there.
    /// Only looked for when it is wished ([`Wishes::if_alone`]) and makes a difference: while the
    /// monitor is recorded, or could be because the pointer is there.
    pub(super) game_is_alone: bool,
    /// The game is in front, and the mouse pointer can be seen on its monitor. Only looked for
    /// when it is wished, too.
    pub(super) pointer_is_seen: bool,
    /// The private window that can be seen in the recording. The game's own can be one, by
    /// its title.
    pub(super) private_window: Option<String>,
    /// One is in front, also when it cannot be seen in the recording. It may be heard.
    pub(super) private_window_is_in_front: bool,
    /// Windows is locked. The game goes on behind the lock screen, and its own window can be
    /// recorded there too.
    pub(super) is_locked: bool,
    /// The part of the desktop this is about: see [`Wishes::area`].
    pub(super) area: Option<RECT>,
    /// When the last look that found nothing in the way began, on the clock of the pictures.
    /// What was recorded up to then may be kept.
    pub(super) clean_at_us: i64,
}

pub(super) fn look_for_games(cfg: &AppConfig) -> Result<Lookout> {
    let mut finder = Finder::default();
    Watch::start("lumaclip-lookout", Wishes::look_every, Wishes::of(cfg), move |wishes| {
        finder.look(wishes, session_flags() == Some(WTS_SESSIONSTATE_LOCK))
    })
}

#[derive(Default)]
struct Finder {
    qualifier: GameQualifier,
    current: Option<Current>,
    clean_at_us: i64,
    /// What was told last, without its time.
    told: Option<Look>,
}

struct Current {
    game: Arc<Game>,
    /// See [`ForegroundWindowInfo::is_known_game`].
    is_known: bool,
    /// The user had its program on the list of games.
    was_listed: bool,
}

impl Current {
    fn is_over(&self, wishes: &Wishes) -> bool {
        let Game { hwnd_raw, pid, exe, path, .. } = &*self.game;
        process_of(window(*hwnd_raw)) != *pid
            || is_user_ignored_exe(exe, path.as_deref(), &wishes.ignored)
            || (self.was_listed && !is_user_forced_exe(exe, path.as_deref(), &wishes.forced))
    }
}

impl Finder {
    /// `None` when there is nothing new. While a monitor is recorded every look is told: it
    /// says how far the recording may be kept.
    fn look(&mut self, wishes: &Wishes, is_locked: bool) -> Option<Look> {
        let began_us = qpc_now_us();
        if self.told.as_ref().is_some_and(|told| told.area != wishes.area) {
            // What was clean until now says nothing about this picture.
            self.clean_at_us = 0;
        }
        self.find_game(wishes);
        let game = self.current.as_ref().map(|current| Arc::clone(&current.game));
        let shows = game.as_deref().map(|game| window(game.hwnd_raw));
        let private_window = game
            .as_deref()
            .zip(shows)
            .and_then(|(game, hwnd)| private_name(&wishes.privacy, &game.exe, &window_title(hwnd)))
            .or_else(|| private_window_in(wishes.private_in()?, &wishes.privacy));
        let in_front = process_of(unsafe { GetForegroundWindow() });
        let game_is_in_front = game.as_ref().is_some_and(|game| game.pid == in_front);
        let game_fills_its_screen = shows.is_some_and(fills_its_screen);
        let (game_is_alone, pointer_is_seen) = self.what_is_on_its_screen(wishes);
        let may_be_kept = if wishes.alone_on().is_some() {
            game_is_alone
        } else {
            !wishes.only_the_game || (game_is_in_front && game_fills_its_screen)
        };
        if private_window.is_none() && !is_locked && may_be_kept {
            self.clean_at_us = began_us;
        }
        let seen = Look {
            game_is_in_front,
            game_fills_its_screen,
            game_is_minimised: shows.is_some_and(|hwnd| unsafe { IsIconic(hwnd) }.as_bool()),
            game_is_alone,
            pointer_is_seen,
            game,
            private_window,
            private_window_is_in_front: a_private_window_is_in_front(&wishes.privacy),
            is_locked,
            area: wishes.area,
            clean_at_us: 0,
        };
        if seen.area.is_none() && self.told.as_ref() == Some(&seen) {
            return None;
        }
        self.told = Some(seen.clone());
        Some(Look { clean_at_us: self.clean_at_us, ..seen })
    }

    /// See [`Look::game_is_alone`] and [`Look::pointer_is_seen`].
    fn what_is_on_its_screen(&self, wishes: &Wishes) -> (bool, bool) {
        let is_in_front = |game: &&Arc<Game>| process_of(unsafe { GetForegroundWindow() }) == game.pid;
        let current = self.current.as_ref().filter(|_| wishes.if_alone).map(|current| &current.game);
        let Some(hwnd) = current.filter(is_in_front).map(|game| window(game.hwnd_raw)) else {
            return (false, false);
        };
        let Some(area) = wishes.area.or_else(|| monitor_area(hwnd)) else { return (false, false) };
        let pointer_is_seen = pointer_is_in(area);
        let makes_a_difference = pointer_is_seen || wishes.area.is_some();
        (makes_a_difference && is_alone(hwnd, area, &wishes.privacy), pointer_is_seen)
    }

    fn find_game(&mut self, wishes: &Wishes) {
        let now = Instant::now();
        self.current.take_if(|current| current.is_over(wishes));
        if let Some(current) = &self.current {
            self.qualifier.note_active_game(current.game.pid, now);
        }
        let lists = GameLists { ignored: &wishes.ignored, forced: &wishes.forced };
        let found = find_active_game_window(&wishes.privacy, lists).filter(|w| w.is_likely_game);
        let is_listed = found.as_ref().is_some_and(|w| {
            is_user_forced_exe(&w.exe_name, w.full_path.as_deref(), &wishes.forced)
        });
        let is_current = found.as_ref().is_some_and(|w| {
            self.current.as_ref().is_some_and(|current| current.game.hwnd_raw == w.hwnd_raw)
        });
        // A window new to us has to look like a game for a moment before it is taken for one.
        // What is asked afresh then is whether its program is a desktop program built on a
        // UI framework: the detector remembers that for some seconds.
        let is_admitted = self.qualifier.admit_confirmed(
            found.as_ref().map(|w| (w.hwnd_raw, w.pid)),
            is_listed || is_current,
            now,
            || found.as_ref().is_some_and(still_looks_like_a_game),
        );
        let current = self.current.as_ref().map(|c| (c.game.pid, c.is_known));
        let Some(found) = found.filter(|w| is_admitted && takes_over(w, current, wishes.keep_game))
        else {
            return;
        };
        let game = Game {
            hwnd_raw: found.hwnd_raw,
            pid: found.pid,
            name: resolve_game_name(
                found.pid,
                &found.exe_name,
                found.full_path.as_deref(),
                &found.window_title,
            ),
            exe: found.exe_name,
            path: found.full_path,
        };
        if self.current.as_ref().map(|current| &*current.game) != Some(&game) {
            tracing::info!("The game is '{}' ('{}', PID {})", game.name, game.exe, game.pid);
            self.current = Some(Current {
                game: Arc::new(game),
                is_known: found.is_known_game,
                was_listed: is_listed,
            });
        }
    }
}

/// Whether a window that looks like a game takes the place of the game there is (its process
/// and whether that is a known game).
fn takes_over(
    found: &ForegroundWindowInfo,
    current: Option<(u32, bool)>,
    keep_game: bool,
) -> bool {
    let Some((pid, is_known)) = current else { return true };
    // Games make a new window when the display mode changes. And a known game does not lose
    // its place to a window that only fills the screen.
    found.pid == pid || (!keep_game && (found.is_known_game || !is_known))
}

pub(super) fn window(hwnd_raw: isize) -> HWND {
    HWND(hwnd_raw as *mut _)
}

/// 0 when there is no such window.
fn process_of(hwnd: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

/// Whether the session is locked, as Windows puts it. `None`: it does not answer. Takes a
/// tenth of a millisecond.
fn session_flags() -> Option<u32> {
    let (mut told, mut bytes) = (PWSTR::null(), 0);
    unsafe {
        WTSQuerySessionInformationW(
            WTS_CURRENT_SERVER_HANDLE,
            WTS_CURRENT_SESSION,
            WTSSessionInfoEx,
            &mut told,
            &mut bytes,
        )
        .ok()?;
        let is_whole = bytes as usize >= std::mem::size_of::<WTSINFOEXW>();
        let session = is_whole.then(|| told.0.cast::<WTSINFOEXW>().read_unaligned());
        WTSFreeMemory(told.0.cast());
        let session = session.filter(|session| session.Level == 1)?;
        Some(session.Data.WTSInfoExLevel1.SessionFlags as u32)
    }
}

pub(super) type FolderWatch = Watch<FolderWishes, Folders>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FolderWishes {
    clips: PathBuf,
    /// The folder for temporary files that the user chose, and the one LumaClip has.
    chosen: Option<PathBuf>,
    cache: PathBuf,
}

impl FolderWishes {
    pub(super) fn of(cfg: &AppConfig, paths: &LumaClipPaths) -> Self {
        Self {
            clips: cfg.buffer.clips_dir.clone(),
            chosen: cfg.buffer.ring_dir.clone(),
            cache: paths.cache_dir.clone(),
        }
    }
}

/// What is known about the folders LumaClip writes to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Folders {
    /// Why no clip can be saved: "Drive D: is not connected."
    pub(super) clips_away: Option<String>,
    /// Where a recording is kept until it is saved.
    pub(super) recordings: PathBuf,
    pub(super) free_bytes: Option<u64>,
    /// The finished clip has to fit on the drive of the recording too.
    clips_on_same_drive: bool,
}

impl Folders {
    /// Before the first look.
    pub(super) fn unknown(paths: &LumaClipPaths) -> Self {
        Self { recordings: paths.cache_dir.clone(), ..Self::default() }
    }

    fn look(wishes: &FolderWishes) -> Self {
        let FolderWishes { clips, chosen, cache } = wishes;
        // The user's folder for temporary files keeps large ones off a small system drive.
        let recordings = chosen.as_ref().filter(|dir| dir.is_dir()).unwrap_or(cache).clone();
        let is_away = ClipCatalog::offline_drive(clips).is_some();
        Self {
            clips_away: is_away.then(|| format!("{} is not connected.", drive_name(clips))),
            free_bytes: free_space_bytes(&recordings),
            clips_on_same_drive: drive_name(clips) == drive_name(&recordings),
            recordings,
        }
    }

    /// Whether a recording of so many bytes can go on. Where it ends for want of room there
    /// must be enough left to save it, which takes as much again.
    pub(super) fn have_room_for(&self, recorded_bytes: u64) -> bool {
        let clip = if self.clips_on_same_drive { recorded_bytes } else { 0 };
        self.free_bytes.map_or(true, |free| free >= clip + KEEP_FREE_BYTES)
    }
}

pub(super) fn look_at_folders(cfg: &AppConfig, paths: &LumaClipPaths) -> Result<FolderWatch> {
    let wishes = FolderWishes::of(cfg, paths);
    Watch::start("lumaclip-folders", |_| LOOK_AT_FOLDERS_EVERY, wishes, |wishes| {
        Some(Folders::look(wishes))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_watch_looks_at_once_and_whenever_it_is_asked() {
        let (tell, told) = unbounded();
        let watch = Watch::start("test", |_| Duration::from_secs(600), 1, move |wish| {
            if *wish == 3 {
                panic!("a look that goes wrong");
            }
            let _ = tell.send(*wish);
            (*wish != 2).then_some(*wish)
        })
        .unwrap();
        let next = || told.recv_timeout(Duration::from_secs(20)).unwrap();
        assert_eq!(next(), 1);
        watch.look_now();
        assert_eq!(next(), 1);
        // Nothing worth telling, and then a look that fails: the next one comes all the same.
        watch.ask(|wish| *wish = 2);
        assert_eq!(next(), 2);
        watch.ask(|wish| *wish = 3);
        watch.ask(|wish| *wish = 4);
        assert_eq!(next(), 4);
        let looks: Vec<i32> = (0..3)
            .map(|_| watch.looks.recv_timeout(Duration::from_secs(20)).unwrap())
            .collect();
        assert_eq!(looks, [1, 1, 4]);

        drop(watch);
        assert!(told.recv_timeout(Duration::from_secs(20)).is_err(), "the thread ends");
    }

    /// What the windows of this PC are like does not matter here.
    #[test]
    fn nothing_that_was_seen_while_windows_is_locked_may_be_kept() {
        let (mut finder, wishes) = (Finder::default(), Wishes::of(&AppConfig::default()));
        let locked = finder.look(&wishes, true).unwrap();
        assert!(locked.is_locked && locked.clean_at_us == 0);
        let open = finder.look(&wishes, false).unwrap();
        assert!(!open.is_locked && open.clean_at_us > 0);
        let locked = finder.look(&wishes, true).unwrap();
        assert_eq!((locked.is_locked, locked.clean_at_us), (true, open.clean_at_us));
    }

    /// There is no game here, so nothing is alone, whatever this PC shows.
    #[test]
    fn a_monitor_in_place_of_a_window_is_clean_only_while_the_game_is_alone_on_it() {
        let (mut finder, mut wishes) = (Finder::default(), Wishes::of(&AppConfig::default()));
        wishes.ignored = vec!["*".into()];
        wishes.if_alone = true;
        // The window is recorded: nothing else gets into the picture.
        let window = finder.look(&wishes, false).unwrap();
        assert!(!window.game_is_alone && window.clean_at_us > 0);
        // That was about the window.
        wishes.area = Some(RECT { left: 0, top: 0, right: 1920, bottom: 1080 });
        for _ in 0..2 {
            let screen = finder.look(&wishes, false).unwrap();
            assert_eq!((screen.game_is_alone, screen.clean_at_us), (false, 0));
            assert_eq!(screen.private_window, None);
        }
        wishes.area = None;
        assert!(finder.look(&wishes, false).unwrap().clean_at_us > window.clean_at_us);
    }

    #[test]
    fn a_monitor_that_only_the_game_may_be_on_is_looked_at_more_often() {
        let mut wishes = Wishes::of(&AppConfig::default());
        let area = Some(RECT { left: 0, top: 0, right: 1920, bottom: 1080 });
        for (area, if_alone, every, private_in) in [
            (None, false, LOOK_FOR_GAMES_EVERY, None),
            // The window is recorded, and the monitor could be.
            (None, true, LOOK_FOR_GAMES_EVERY, None),
            (area, false, LOOK_FOR_GAMES_EVERY, area),
            (area, true, LOOK_WHETHER_ALONE_EVERY, None),
        ] {
            (wishes.area, wishes.if_alone) = (area, if_alone);
            assert_eq!(wishes.look_every(), every);
            assert_eq!(wishes.private_in(), private_in);
            // New settings do not change what is recorded.
            wishes.follow(&AppConfig::default());
            assert_eq!(wishes.look_every(), every);
        }
    }

    #[test]
    fn windows_says_whether_it_is_locked() {
        let started = Instant::now();
        let flags = session_flags().expect("an answer");
        eprintln!("the session: {flags}, asked for {:?}", started.elapsed());
        // Locked, open, or not known. The PC that runs this can be either.
        assert!([0, 1, u32::MAX].contains(&flags));
    }

    #[test]
    fn a_full_screen_window_does_not_take_the_place_of_a_known_game() {
        let found = |pid, is_known_game| ForegroundWindowInfo {
            hwnd_raw: 1,
            pid,
            exe_name: "a.exe".into(),
            full_path: None,
            window_title: "A".into(),
            is_likely_game: true,
            is_known_game,
            is_privacy_blocked: false,
        };
        let (known, guessed) = (Some((7, true)), Some((7, false)));
        assert!(takes_over(&found(8, false), None, true));
        assert!(!takes_over(&found(8, false), known, false));
        assert!(takes_over(&found(8, true), known, false));
        assert!(takes_over(&found(8, false), guessed, false));
        // A recording under way stays with its game, whatever comes up.
        assert!(!takes_over(&found(8, true), guessed, true));
        // The same game with a new window.
        assert!(takes_over(&found(7, false), known, true));
    }

    #[test]
    fn a_recording_ends_while_there_is_room_to_save_it() {
        const GB: u64 = 1 << 30;
        let folders = Folders { free_bytes: Some(10 * GB), ..Default::default() };
        assert!(folders.have_room_for(50 * GB));
        let same_drive = Folders { clips_on_same_drive: true, ..folders.clone() };
        assert!(same_drive.have_room_for(9 * GB));
        assert!(!same_drive.have_room_for(9 * GB + 1));
        assert!(!Folders { free_bytes: Some(GB - 1), ..folders.clone() }.have_room_for(0));
        // Not known is not full.
        assert!(Folders { free_bytes: None, ..folders }.have_room_for(50 * GB));
    }

    #[test]
    fn the_folders_are_told_as_they_are() {
        let root = std::env::temp_dir().join(format!("lumaclip_folders_{}", Uuid::new_v4()));
        std::fs::create_dir_all(root.join("buffer")).unwrap();
        let wishes = FolderWishes {
            clips: root.join("not there yet"),
            chosen: Some(root.join("buffer")),
            cache: root.clone(),
        };
        let folders = Folders::look(&wishes);
        assert_eq!((&folders.recordings, &folders.clips_away), (&root.join("buffer"), &None));
        assert!(folders.free_bytes.is_some() && folders.clips_on_same_drive);

        let gone = Folders::look(&FolderWishes {
            clips: r"\\?\Volume{00000000-0000-0000-0000-000000000000}\clips".into(),
            chosen: Some(root.join("gone")),
            cache: root.clone(),
        });
        assert_eq!(gone.recordings, root);
        assert!(gone.clips_away.is_some_and(|why| why.ends_with("is not connected.")));
        assert!(!gone.clips_on_same_drive);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
