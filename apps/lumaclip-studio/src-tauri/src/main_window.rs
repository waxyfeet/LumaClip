//! LumaClip's own window: where it opens, what it remembers of that, and its rest while a
//! game covers it.

use crate::startup::show_fatal_error;
use crate::state::StudioState;
use crate::{keys, tray};
use lumaclip_core::ClipHold;
use lumaclip_daemon::RecorderHandle;
use serde::{Deserialize, Serialize};
use std::cell::Cell;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Mutex, PoisonError};
use tauri::webview::Webview;
use tauri::{AppHandle, LogicalSize, Manager, WebviewWindow, WebviewWindowBuilder, Window, WindowEvent};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromRect, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowPlacement, GetWindowRect, GetWindowThreadProcessId, IsIconic,
    IsWindowVisible, SetWindowPos, EVENT_SYSTEM_FOREGROUND, SWP_NOACTIVATE, SWP_NOZORDER,
    SW_SHOWMAXIMIZED, WINDOWPLACEMENT, WINEVENT_OUTOFCONTEXT, WPF_RESTORETOMAXIMIZED,
};

const LABEL: &str = "main";

/// The window's handle, for the threads that must not wait for the window's own; 0 while
/// there is none.
static WINDOW: AtomicIsize = AtomicIsize::new(0);

fn handle() -> Option<HWND> {
    match WINDOW.load(Ordering::Acquire) {
        0 => None,
        window => Some(HWND(window as *mut _)),
    }
}

/// Brings the window to the front, or opens it.
pub(crate) fn open_or_focus(app: &AppHandle) {
    // Whoever opens the window may have come because a key does nothing.
    keys::try_again();
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(win) = handle.get_webview_window(LABEL) {
            let _ = win.unminimize();
            let _ = win.show();
            let _ = win.set_focus();
        } else if let Err(e) = open(&handle) {
            tracing::error!("The window could not be opened: {e}");
            say_that_it_did_not_open(e);
        }
    });
}

fn open(app: &AppHandle) -> tauri::Result<()> {
    let Some(settings) = app.config().app.windows.first() else {
        return Ok(());
    };
    // Hidden until it is in its place, so that it is not seen moving there.
    let win = WebviewWindowBuilder::from_config(app, settings)?.visible(false).build()?;
    let window = HWND(win.hwnd()?.0);
    RESTING.store(false, Ordering::Release);
    WINDOW.store(window.0 as isize, Ordering::Release);
    if let Err(e) = put_in_place(app, &win, window) {
        tracing::warn!("The window opens where Windows puts it: {e}");
    }
    win.show()?;
    win.set_focus()
}

/// A message box on a thread of its own: the window's thread has other things to answer.
fn say_that_it_did_not_open(error: tauri::Error) {
    static OPEN: AtomicBool = AtomicBool::new(false);
    if OPEN.swap(true, Ordering::AcqRel) {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("lumaclip-window-error".into())
        .spawn(move || {
            show_fatal_error(&format!(
                "LumaClip's window could not be opened.\n\n\
                 Recording goes on: the light and its menu next to the clock still work.\n\n\
                 The window is drawn by Microsoft Edge WebView2, a part of Windows. Restart the PC \
                 first. If that does not help, open Settings, Apps, Installed apps, find \
                 \"Microsoft Edge WebView2 Runtime\", choose Modify and then Repair.\n\n({error})"
            ));
            OPEN.store(false, Ordering::Release);
        });
}

pub(crate) fn on_event(window: &Window, event: &WindowEvent) {
    if window.label() != LABEL {
        return;
    }
    let state = window.state::<StudioState>();
    match event {
        WindowEvent::CloseRequested { .. } => remember(&state.paths.config_dir),
        WindowEvent::Destroyed => {
            WINDOW.store(0, Ordering::Release);
            take_back_what_the_page_said(&state.recorder, &state.open_clip);
        }
        _ => {}
    }
}

/// What the page has said about itself ends with it. It cannot take it back: closing the
/// window ends it in the middle of whatever it does.
fn take_back_what_the_page_said(recorder: &RecorderHandle, open_clip: &Mutex<Option<ClipHold>>) {
    // The clip in the editor may be deleted and tidied away again.
    *open_clip.lock().unwrap_or_else(PoisonError::into_inner) = None;
    recorder.thumbnails.set_library_visible(false);
    // Settings was listening for a new key.
    if keys::are_let_go() {
        recorder.set_hotkeys_suspended(false);
    }
}

/// A rectangle on the desktop, in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Area {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

impl Area {
    fn from(r: RECT) -> Self {
        Self { x: r.left, y: r.top, width: r.right - r.left, height: r.bottom - r.top }
    }

    /// The pixels both have.
    fn shared(&self, other: &Area) -> i64 {
        let along = |a: i32, a_len: i32, b: i32, b_len: i32| {
            let end = (a as i64 + a_len as i64).min(b as i64 + b_len as i64);
            (end - a.max(b) as i64).max(0)
        };
        along(self.x, self.width, other.x, other.width) * along(self.y, self.height, other.y, other.height)
    }

    fn holds(&self, other: &Area) -> bool {
        self.shared(other) == other.width as i64 * other.height as i64
    }
}

/// Where the window was when it was closed (`window.json`): its place while it is not
/// maximised, and the scaling of its screen (1.25 is 125 %).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
struct Place {
    #[serde(flatten)]
    area: Area,
    scale: f64,
    maximised: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Screen {
    /// Without the taskbar.
    area: Area,
    scale: f64,
}

/// At 100 %, as in `tauri.conf.json`.
const FIRST_SIZE: (i32, i32) = (1440, 900);
/// Left, right and below, a window has an edge that is part of it and cannot be seen.
const UNSEEN_EDGE: f64 = 7.0;

/// Where the window opens, and on which screen: where it was, as far as that fits the
/// screens there are today; the first time in the middle of the screen the user is at.
fn place(saved: Option<Place>, screens: &[Screen], user_at: Screen) -> (Place, Screen) {
    let most_of_it = |p: Place| {
        let best = screens.iter().max_by_key(|s| s.area.shared(&p.area))?;
        (best.area.shared(&p.area) > 0).then_some(*best)
    };
    let was_on = saved.and_then(most_of_it);
    let screen = was_on.unwrap_or(user_at);
    let edge = (UNSEEN_EDGE * screen.scale) as i32;

    let (width, height, scale) = match saved {
        Some(p) => (p.area.width, p.area.height, p.scale),
        None => (FIRST_SIZE.0, FIRST_SIZE.1, 1.0),
    };
    let fit = |size: i32, room: i32| ((size as f64 * screen.scale / scale).round() as i32).min(room);
    let room = screen.area;
    let width = fit(width, room.width + 2 * edge);
    let height = fit(height, room.height + edge);
    let (x, y) = match saved.filter(|_| was_on.is_some()) {
        Some(p) => (
            p.area.x.clamp(room.x - edge, room.x + room.width + edge - width),
            p.area.y.clamp(room.y, room.y + room.height + edge - height),
        ),
        None => (room.x + (room.width - width) / 2, room.y + ((room.height - height) / 2).max(0)),
    };
    let place = Place {
        area: Area { x, y, width, height },
        scale: screen.scale,
        maximised: saved.is_some_and(|p| p.maximised),
    };
    (place, screen)
}

/// The height the window has to have at least, without its frame, at 100 %. On a very
/// small screen less than the usual minimum, so that its lower end can be reached.
fn least_height(usual: f64, screen: Screen) -> f64 {
    const TITLE_BAR: f64 = 32.0;
    usual.min(screen.area.height as f64 / screen.scale - TITLE_BAR)
}

fn put_in_place(app: &AppHandle, win: &WebviewWindow, window: HWND) -> tauri::Result<()> {
    let as_screen = |m: &tauri::Monitor| {
        let (at, size) = (m.work_area().position, m.work_area().size);
        Screen {
            area: Area { x: at.x, y: at.y, width: size.width as i32, height: size.height as i32 },
            scale: m.scale_factor(),
        }
    };
    let screens: Vec<Screen> = app.available_monitors()?.iter().map(as_screen).collect();
    let mouse = app.cursor_position()?;
    let user_at = match app.monitor_from_point(mouse.x, mouse.y)? {
        Some(monitor) => as_screen(&monitor),
        None => match screens.first() {
            Some(first) => *first,
            None => return Ok(()),
        },
    };
    let saved = read(&app.state::<StudioState>().paths.config_dir);
    let (place, screen) = place(saved, &screens, user_at);

    if let Some(settings) = app.config().app.windows.first() {
        let usual = (settings.min_width.unwrap_or(0.0), settings.min_height.unwrap_or(0.0));
        let least = least_height(usual.1, screen);
        if least < usual.1 {
            win.set_min_size(Some(LogicalSize::new(usual.0, least)))?;
        }
    }
    let Area { x, y, width, height } = place.area;
    // Twice: on arrival at a screen with another scaling the window changes its size by
    // itself, and the second call puts that right.
    for _ in 0..2 {
        unsafe {
            let _ = SetWindowPos(window, None, x, y, width, height, SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }
    if place.maximised {
        win.maximize()?;
    }
    Ok(())
}

const FILE_NAME: &str = "window.json";

fn read(config_dir: &Path) -> Option<Place> {
    let place: Place = serde_json::from_slice(&std::fs::read(config_dir.join(FILE_NAME)).ok()?).ok()?;
    let sensible = (100..=20_000).contains(&place.area.width)
        && (100..=20_000).contains(&place.area.height)
        && (0.5..=8.0).contains(&place.scale);
    sensible.then_some(place)
}

/// Writes down where the window is, for the next time. Called while it still exists: when
/// it is closed, and when LumaClip quits with it open.
pub(crate) fn remember(config_dir: &Path) {
    let Some(place) = handle().and_then(place_of) else {
        return;
    };
    let written = serde_json::to_vec_pretty(&place)
        .map_err(std::io::Error::from)
        .and_then(|json| std::fs::write(config_dir.join(FILE_NAME), json));
    if let Err(e) = written {
        tracing::warn!("The window's place was not kept: {e}");
    }
}

fn place_of(window: HWND) -> Option<Place> {
    unsafe {
        let mut at = WINDOWPLACEMENT {
            length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        GetWindowPlacement(window, &mut at).ok()?;
        // Windows counts this place from the corner of the free area, not of the screen: a
        // difference where something else has the upper or left end of it.
        let monitor = MonitorFromRect(&at.rcNormalPosition, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(monitor, &mut info);
        let mut area = Area::from(at.rcNormalPosition);
        area.x += info.rcWork.left - info.rcMonitor.left;
        area.y += info.rcWork.top - info.rcMonitor.top;
        Some(Place {
            area,
            scale: GetDpiForWindow(window).max(96) as f64 / 96.0,
            maximised: at.showCmd == SW_SHOWMAXIMIZED.0 as u32
                || at.flags.contains(WPF_RESTORETOMAXIMIZED),
        })
    }
}

/// The content is switched off, so that it takes neither processor time nor video memory
/// from the game that is being played.
static RESTING: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// Tells when another window comes to the front. Only while the window rests, and only
    /// on the tray's thread, which gets the message.
    static FRONT: Cell<Option<HWINEVENTHOOK>> = const { Cell::new(None) };
}

/// Switches the window's content off while nothing of it can be seen in a game, and on
/// again. Called on the tray's thread at each look, and at once when another window comes
/// to the front: the content is told nothing while it is off, not even that the user has
/// come back to the window.
pub(crate) fn rest_behind_a_game(app: &AppHandle, playing: bool) {
    let rest = handle().is_some_and(|window| playing && unsafe { out_of_sight(window) });
    if RESTING.swap(rest, Ordering::AcqRel) == rest {
        return;
    }
    let hook = FRONT.take();
    if let Some(win) = app.get_webview_window(LABEL) {
        let content: &Webview = win.as_ref();
        if rest {
            FRONT.set(hook.or_else(watch_the_front));
            let _ = content.hide();
            return;
        }
        let _ = content.show();
        // The keyboard could not go to content that was off.
        if handle() == Some(unsafe { GetForegroundWindow() }) {
            let _ = content.set_focus();
        }
    }
    if let Some(hook) = hook {
        unsafe {
            let _ = UnhookWinEvent(hook);
        }
    }
}

fn watch_the_front() -> Option<HWINEVENTHOOK> {
    unsafe extern "system" fn changed(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
        tray::front_window_changed();
    }
    let hook = unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(changed),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        )
    };
    (!hook.is_invalid()).then_some(hook)
}

/// Minimised, or wholly covered by the window of another program that is in front.
unsafe fn out_of_sight(window: HWND) -> bool {
    if !IsWindowVisible(window).as_bool() {
        return false;
    }
    if IsIconic(window).as_bool() {
        return true;
    }
    let front = GetForegroundWindow();
    let mut process = 0;
    GetWindowThreadProcessId(front, Some(&mut process));
    if front.is_invalid() || process == GetCurrentProcessId() || IsIconic(front).as_bool() {
        return false;
    }
    let (mut ours, mut theirs) = (RECT::default(), RECT::default());
    if GetWindowRect(window, &mut ours).is_err() || GetWindowRect(front, &mut theirs).is_err() {
        return false;
    }
    // One more than the unseen edge: that far a maximised window reaches past its screen.
    let edge = ((UNSEEN_EDGE + 1.0) * GetDpiForWindow(window).max(96) as f64 / 96.0) as i32;
    covered(Area::from(ours), Area::from(theirs), edge)
}

/// Whether `front` leaves nothing of `ours` to see, its unseen edge left out.
fn covered(ours: Area, front: Area, edge: i32) -> bool {
    let seen = Area {
        x: ours.x + edge,
        y: ours.y + edge,
        width: (ours.width - 2 * edge).max(1),
        height: (ours.height - 2 * edge).max(1),
    };
    front.holds(&seen)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumaclip_core::{AppConfig, LumaClipPaths};
    use lumaclip_daemon::DaemonUiEvent;

    #[test]
    fn a_window_that_is_gone_holds_neither_a_clip_nor_the_keys() {
        let dir = std::env::temp_dir().join(format!("lumaclip_page_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = LumaClipPaths {
            config_dir: dir.clone(),
            data_dir: dir.clone(),
            cache_dir: dir.join("cache"),
            default_clips_dir: dir.join("Clips"),
            config_file: dir.join("config.toml"),
            db_file: dir.join("clips.db"),
            ring_file: dir.join("ring.luma"),
            thumbnails_dir: dir.join("thumbnails"),
            previews_dir: dir.join("previews"),
        };
        let mut settings = AppConfig::default_with_clips_dir(paths.default_clips_dir.clone());
        settings.replay_enabled = false;
        let (events, heard) = std::sync::mpsc::channel();
        let recorder = RecorderHandle::start(paths, settings, Some(events)).unwrap();
        let keys_came_back = || {
            heard.try_iter().any(|event| matches!(event, DaemonUiEvent::HotkeysSuspended { suspended: false }))
        };

        // The editor is open. No key field listens: the keys are left as they are.
        let open_clip = Mutex::new(Some(recorder.clips_in_use.hold("clip-1")));
        assert!(recorder.clips_in_use.contains("clip-1"));
        take_back_what_the_page_said(&recorder, &open_clip);
        assert!(!recorder.clips_in_use.contains("clip-1"), "it could never be deleted");
        assert!(!keys_came_back());

        // Settings is open, and one does.
        keys::let_go();
        take_back_what_the_page_said(&recorder, &open_clip);
        assert!(keys_came_back(), "the key for saving would do nothing for half a minute");
        keys::reload();

        drop(recorder);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn area(x: i32, y: i32, width: i32, height: i32) -> Area {
        Area { x, y, width, height }
    }

    /// A screen of this size at 0, 0 with a taskbar of 48 points below.
    fn screen(width: i32, height: i32, scale: f64) -> Screen {
        Screen { area: area(0, 0, width, height - (48.0 * scale) as i32), scale }
    }

    fn at(area: Area, scale: f64) -> Option<Place> {
        Some(Place { area, scale, maximised: false })
    }

    /// Everything of the window that can be seen is on the free part of the screen.
    fn fits(place: Place, screen: Screen) {
        let edge = (UNSEEN_EDGE * screen.scale) as i32;
        let a = place.area;
        let seen = area(a.x + edge, a.y, a.width - 2 * edge, a.height - edge);
        assert!(screen.area.holds(&seen), "{a:?} on {screen:?}");
    }

    fn place(saved: Option<Place>, screens: &[Screen], user_at: Screen) -> Place {
        super::place(saved, screens, user_at).0
    }

    #[test]
    fn the_first_window_fits_the_screen_it_opens_on() {
        for (width, height, scale) in [
            (1920, 1080, 1.0),
            (1920, 1080, 1.25),
            (1920, 1080, 1.5),
            (1920, 1080, 1.75),
            (2560, 1440, 1.0),
            (3840, 2160, 1.5),
            (3440, 1440, 1.0),
        ] {
            let screen = screen(width, height, scale);
            let place = place(None, &[screen], screen);
            fits(place, screen);
            assert!(!place.maximised);
        }
        let wide = screen(3840, 2160, 1.5);
        let first = place(None, &[wide], wide).area;
        assert_eq!((first.width, first.height), (2160, 1350), "1440 by 900 at 150 %");
        assert_eq!(first.x, (3840 - 2160) / 2);
    }

    #[test]
    fn the_usual_minimum_fits_a_full_hd_screen_at_150_percent_and_gives_way_below() {
        assert_eq!(least_height(600.0, screen(1920, 1080, 1.25)), 600.0);
        assert_eq!(least_height(600.0, screen(1920, 1080, 1.5)), 600.0);
        assert!(least_height(600.0, screen(1920, 1080, 1.75)) < 600.0);
    }

    #[test]
    fn the_window_opens_where_it_was() {
        let main = screen(2560, 1440, 1.0);
        let second = Screen { area: area(2560, 0, 1920, 1032), scale: 1.0 };
        let mut before = at(area(2700, 100, 1300, 800), 1.0);
        assert_eq!(place(before, &[main, second], main), before.unwrap());
        before.as_mut().unwrap().maximised = true;
        assert_eq!(place(before, &[main, second], main), before.unwrap());
        // Pushed against the left end, the unseen edge is outside the screen.
        let left = at(area(-7, 0, 1287, 1399), 1.0);
        assert_eq!(place(left, &[main, second], main), left.unwrap());
    }

    #[test]
    fn a_window_whose_screen_is_gone_comes_to_the_user() {
        let laptop = screen(1920, 1080, 1.5);
        let gone = Some(Place { area: area(3000, 200, 1600, 1000), scale: 1.0, maximised: true });
        let now = place(gone, &[laptop], laptop);
        fits(now, laptop);
        assert!(now.maximised);
        assert_eq!(now.scale, 1.5);
    }

    #[test]
    fn a_window_that_no_longer_fits_is_made_smaller_and_moved_in() {
        // The same screen, now at 150 % instead of 100 %.
        let now = screen(2560, 1440, 1.5);
        let smaller = place(at(area(1000, 300, 1440, 900), 1.0), &[now], now);
        fits(smaller, now);
        assert_eq!(smaller.area.width, 2160);
        // Half of it was off the screen.
        let main = screen(1920, 1080, 1.0);
        fits(place(at(area(1500, 700, 1000, 700), 1.0), &[main], main), main);
    }

    #[test]
    fn what_was_kept_is_read_again_and_nonsense_is_not() {
        let dir = std::env::temp_dir().join(format!("lumaclip_window_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(read(&dir), None, "the first start");
        let place = Place { area: area(-1900, 20, 1200, 800), scale: 1.25, maximised: true };
        std::fs::write(dir.join(FILE_NAME), serde_json::to_vec_pretty(&place).unwrap()).unwrap();
        assert_eq!(read(&dir), Some(place));
        for nonsense in [
            "",
            "{}",
            r#"{"x":0,"y":0,"width":0,"height":800,"scale":1.0,"maximised":false}"#,
            r#"{"x":0,"y":0,"width":900,"height":800,"scale":0.0,"maximised":false}"#,
        ] {
            std::fs::write(dir.join(FILE_NAME), nonsense).unwrap();
            assert_eq!(read(&dir), None, "{nonsense}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_window_rests_only_when_nothing_of_it_can_be_seen() {
        let game = area(0, 0, 1920, 1080);
        assert!(covered(area(200, 100, 1200, 800), game, 8));
        assert!(covered(area(-8, -8, 1936, 1048), game, 8), "maximised behind a full-screen game");
        assert!(!covered(area(1500, 100, 1200, 800), game, 8), "half of it is on the next screen");
        assert!(!covered(area(1920, 0, 1920, 1032), game, 8), "on another screen");
        assert!(!covered(area(0, 0, 1400, 900), area(100, 100, 1280, 720), 8), "a game in a window");
    }
}
