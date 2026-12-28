//! Whether a game has its monitor to itself, so that the picture of the monitor is the picture of
//! the game, and whether the mouse pointer can be seen there.

use super::private_windows::{
    hides_what_is_behind, is_covered, private_name, see_through, visible_frame, SeeThrough,
};
use super::{intersection, is_cloaked, is_open, program_of, window_title};
use lumaclip_core::PrivacyGuardConfig;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::PtInRect;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetCursorInfo, GetWindowThreadProcessId, CURSORINFO, CURSOR_SHOWING,
};

/// Nobody has so many windows. Their order can change while they are gone through, and that
/// must not go on for ever.
const MOST_WINDOWS: usize = 5000;

/// Whether nothing but this window can be seen in `area`, the monitor it is on: it covers all of
/// it, and no other program shows anything in front of it.
///
/// Meant to be asked a few times a second, by the thread that looks at the windows.
pub(crate) fn is_alone(hwnd: HWND, area: RECT, privacy: &PrivacyGuardConfig) -> bool {
    let look = || nothing_in_front(hwnd, |other| shows_something(other, hwnd, area, privacy));
    let covers_it = hides_what_is_behind(hwnd) && is_covered(area, &[visible_frame(hwnd)]);
    // Without an answer the order of the windows has just changed.
    covers_it && look().or_else(look).unwrap_or(false)
}

/// Goes through the windows in front of this one, hidden ones among them. `None`: it was not
/// among them any more.
///
/// Not [`open_windows`](super::open_windows): Windows leaves its own out there, and the messages
/// that pop up are among those.
fn nothing_in_front(hwnd: HWND, shows_something: impl Fn(HWND) -> bool) -> Option<bool> {
    let mut last = HWND::default();
    for _ in 0..MOST_WINDOWS {
        last = unsafe { FindWindowExW(None, last, PCWSTR::null(), PCWSTR::null()) }.ok()?;
        if last == hwnd {
            return Some(true);
        }
        if shows_something(last) {
            return Some(false);
        }
    }
    None
}

fn shows_something(other: HWND, game: HWND, area: RECT, privacy: &PrivacyGuardConfig) -> bool {
    if !is_open(other) || process_of(other) == process_of(game) || is_cloaked(other) {
        return false;
    }
    let is_private = || {
        let program = program_of(other);
        program.is_some_and(|p| private_name(privacy, &p.exe_name, &window_title(other)).is_some())
    };
    counts(visible_frame(other), area, see_through(other), is_private)
}

/// Whether a window in front of the game is something to see on the monitor.
///
/// One that lies over all of it and lets the game show through is not: the overlays of chat
/// programs and of the graphics driver do that all the time, mostly with nothing on them. A
/// message is small, whether it lets something through or not.
fn counts(
    frame: RECT,
    area: RECT,
    see_through: SeeThrough,
    is_private: impl FnOnce() -> bool,
) -> bool {
    let part = intersection(frame, area);
    let is_too_small_to_see = is_covered(part, &[]);
    if is_too_small_to_see || see_through == SeeThrough::Wholly {
        return false;
    }
    see_through == SeeThrough::No || !is_covered(area, &[part]) || is_private()
}

/// Whether the mouse pointer can be seen in this part of the desktop. Games hide it while they are
/// steered with the mouse, and show it in their menus or, some of them, all the time.
pub(crate) fn pointer_is_in(area: RECT) -> bool {
    let mut pointer =
        CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
    unsafe { GetCursorInfo(&mut pointer) }.is_ok() && can_be_seen(&pointer, area)
}

fn can_be_seen(pointer: &CURSORINFO, area: RECT) -> bool {
    // Neither hidden nor put away because somebody uses a pen or the touch screen. A game can also
    // hide it by leaving Windows nothing to draw.
    let is_drawn = pointer.flags == CURSOR_SHOWING && !pointer.hCursor.is_invalid();
    is_drawn && unsafe { PtInRect(&area, pointer.ptScreenPos) }.as_bool()
}

/// 0 when there is no such window.
fn process_of(hwnd: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game_detect::{ex_style, monitor_area, open_windows};
    use std::time::Instant;
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetShellWindow, CURSORINFO_FLAGS, CURSOR_SUPPRESSED, HCURSOR, WS_EX_TOPMOST,
    };

    const SCREEN: RECT = RECT { left: 0, top: 0, right: 3840, bottom: 2160 };

    fn rect(left: i32, top: i32, width: i32, height: i32) -> RECT {
        RECT { left, top, right: left + width, bottom: top + height }
    }

    #[test]
    fn a_message_in_front_of_the_game_counts_and_an_overlay_with_nothing_on_it_does_not() {
        use SeeThrough::*;
        let message = rect(3246, 1840, 594, 248);
        for (what, frame, see_through, expected) in [
            ("a message from Windows", message, No, true),
            ("a message with a shadow around it", message, Partly, true),
            ("a program that was opened", rect(-8, 0, 3000, 2160), No, true),
            ("another game", SCREEN, No, true),
            ("the overlay of a chat program", SCREEN, Partly, false),
            ("one that is a line short", rect(0, 0, 3840, 2159), Partly, false),
            ("a helper that nobody can see", message, Wholly, false),
            ("the taskbar while it hides", rect(0, 2158, 3840, 72), No, false),
            ("a window on the monitor beside it", rect(3840, 0, 1920, 1080), No, false),
            ("one that reaches over", rect(3800, 0, 1920, 1080), No, true),
            ("nothing", RECT::default(), No, false),
        ] {
            assert_eq!(counts(frame, SCREEN, see_through, || false), expected, "{what}");
        }
        assert!(counts(SCREEN, SCREEN, Partly, || true), "a private window counts in any case");
    }

    #[test]
    fn the_pointer_counts_only_where_the_game_is_and_only_while_it_shows() {
        let arrow = HCURSOR(0x10003 as _);
        let at = |flags, x, y| CURSORINFO {
            flags,
            hCursor: arrow,
            ptScreenPos: POINT { x, y },
            ..Default::default()
        };
        let nothing = CURSORINFO { hCursor: HCURSOR::default(), ..at(CURSOR_SHOWING, 1920, 1080) };
        for (what, pointer, expected) in [
            ("over the game", at(CURSOR_SHOWING, 1920, 1080), true),
            ("in its first corner", at(CURSOR_SHOWING, 0, 0), true),
            ("in its last corner", at(CURSOR_SHOWING, 3839, 2159), true),
            ("on the monitor beside it", at(CURSOR_SHOWING, 3840, 1080), false),
            ("on the one above it", at(CURSOR_SHOWING, 1920, -1), false),
            ("hidden by the game", at(CURSORINFO_FLAGS(0), 1920, 1080), false),
            ("with nothing to draw", nothing, false),
            ("put away for a pen", at(CURSOR_SUPPRESSED, 1920, 1080), false),
        ] {
            assert_eq!(can_be_seen(&pointer, SCREEN), expected, "{what}");
        }
    }

    /// The desktop is behind every other window: nothing is in front of it only while nothing
    /// is open. What this PC shows does not matter, but the way through its windows has to lead
    /// to the desktop, and must not take long.
    #[test]
    fn the_way_through_all_windows_ends_at_the_one_asked_for() {
        let desktop = unsafe { GetShellWindow() };
        if desktop.0.is_null() {
            return eprintln!("skipped: there is no desktop");
        }
        let started = Instant::now();
        let mut seen = 0;
        let count = std::cell::Cell::new(0);
        while seen == 0 && started.elapsed().as_secs() < 5 {
            count.set(0);
            let is_found = nothing_in_front(desktop, |_| {
                count.set(count.get() + 1);
                false
            });
            seen = if is_found == Some(true) { count.get() } else { 0 };
        }
        assert!(seen > 0, "the desktop was not found behind the other windows");
        assert_eq!(nothing_in_front(HWND::default(), |_| false), None, "no such window");

        let area = monitor_area(desktop).expect("the monitor of the desktop");
        let privacy = PrivacyGuardConfig::default();
        let started = Instant::now();
        for _ in 0..20 {
            nothing_in_front(desktop, |other| {
                shows_something(other, desktop, area, &privacy);
                false
            });
        }
        eprintln!(
            "{seen} windows in front of the desktop, {} of them open; to look at all takes {:?}",
            open_windows().len(),
            started.elapsed() / 20
        );
    }

    /// What would keep a game on the main monitor from being alone, if it was in front now:
    /// `cargo test -p lumaclip-daemon what_is_always_on_top -- --ignored --nocapture`
    #[test]
    #[ignore = "looks at the windows that are open on this computer"]
    fn what_is_always_on_top_right_now() {
        let desktop = unsafe { GetShellWindow() };
        let area = monitor_area(desktop).expect("the monitor of the desktop");
        let privacy = PrivacyGuardConfig::default();
        nothing_in_front(desktop, |other| {
            let is_on_top = ex_style(other) & WS_EX_TOPMOST.0 != 0;
            if is_on_top && is_open(other) {
                let (frame, exe) = (visible_frame(other), program_of(other).map(|p| p.exe_name.clone()));
                eprintln!(
                    "{:8} {exe:?} {}x{} at {},{} {:?}, cloaked: {}",
                    if shows_something(other, desktop, area, &privacy) { "IN VIEW" } else { "-" },
                    frame.right - frame.left,
                    frame.bottom - frame.top,
                    frame.left,
                    frame.top,
                    see_through(other),
                    is_cloaked(other)
                );
            }
            false
        });
    }
}
