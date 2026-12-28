//! Which windows Privacy Guard hides, and which of them can be seen on the screen.

use super::{ex_style, intersection, is_cloaked, open_windows, program_of, window_title};
use lumaclip_core::{names_program, PrivacyGuardConfig};
use windows::Win32::Foundation::{COLORREF, HWND, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{GetWindowRgnBox, RGN_ERROR};
use windows::Win32::UI::WindowsAndMessaging::{
    GetLayeredWindowAttributes, GetWindowRect, LAYERED_WINDOW_ATTRIBUTES_FLAGS, LWA_ALPHA,
    WS_EX_LAYERED, WS_EX_TRANSPARENT,
};

pub fn is_privacy_blocked_window(
    privacy: &PrivacyGuardConfig,
    exe_name: &str,
    window_title: &str,
) -> bool {
    private_name(privacy, exe_name, window_title).is_some()
}

/// What to call a window that Privacy Guard hides ("Hidden while 1Password is on screen");
/// `None` for every other window. When it is the title that makes a window private, only
/// the words that matched are named: the rest can tell what someone was looking at.
pub fn private_name(
    privacy: &PrivacyGuardConfig,
    exe_name: &str,
    window_title: &str,
) -> Option<String> {
    if !privacy.enabled {
        return None;
    }
    if privacy.blocked_executables.iter().any(|entry| names_program(entry, exe_name)) {
        let has_ending = exe_name.to_ascii_lowercase().ends_with(".exe");
        let name = if has_ending { &exe_name[..exe_name.len() - 4] } else { exe_name };
        return Some(name.to_string());
    }
    let title = window_title.to_lowercase();
    privacy
        .blocked_title_substrings
        .iter()
        .map(|words| words.trim())
        .find(|words| !words.is_empty() && title.contains(&words.to_lowercase()))
        .map(str::to_string)
}

/// The name of a private window that can be seen inside `area` of the desktop: open, on
/// this virtual desktop, and not wholly behind other windows.
///
/// For the time a whole monitor is recorded, a few times a second. (The picture of a
/// game's own window never shows another one.) It goes through all open windows, so it is
/// not for the thread that captures.
pub fn private_window_in(area: RECT, privacy: &PrivacyGuardConfig) -> Option<String> {
    if !privacy.enabled {
        return None;
    }
    let windows = open_windows();
    windows.iter().enumerate().find_map(|(depth, &hwnd)| {
        let name = private_name(privacy, &program_of(hwnd)?.exe_name, &window_title(hwnd))?;
        if is_cloaked(hwnd) {
            return None;
        }
        let in_front: Vec<RECT> = windows[..depth]
            .iter()
            .filter(|above| hides_what_is_behind(**above))
            .map(|above| visible_frame(*above))
            .collect();
        (!is_covered(intersection(visible_frame(hwnd), area), &in_front)).then_some(name)
    })
}

/// A window's edges as they are drawn. `GetWindowRect` counts the invisible border for
/// resizing too, several pixels on three sides.
pub(super) fn visible_frame(hwnd: HWND) -> RECT {
    let mut frame = RECT::default();
    unsafe {
        let asked = DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut frame as *mut RECT).cast(),
            std::mem::size_of::<RECT>() as u32,
        );
        if asked.is_err() {
            let _ = GetWindowRect(hwnd, &mut frame);
        }
    }
    frame
}

/// Whether a window lets what is behind it show through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SeeThrough {
    No,
    /// Some of it does, or can.
    Partly,
    /// There is nothing to see of it.
    Wholly,
}

pub(super) fn see_through(hwnd: HWND) -> SeeThrough {
    let style = ex_style(hwnd);
    let is_clicked_through = style & WS_EX_TRANSPARENT.0 != 0;
    if style & WS_EX_LAYERED.0 == 0 {
        return if is_clicked_through { SeeThrough::Partly } else { SeeThrough::No };
    }
    let (mut key, mut alpha) = (COLORREF::default(), 0u8);
    let mut flags = LAYERED_WINDOW_ATTRIBUTES_FLAGS::default();
    // Fails for a window that draws its own transparency.
    let asked = unsafe {
        GetLayeredWindowAttributes(hwnd, Some(&mut key), Some(&mut alpha), Some(&mut flags))
    };
    match alpha {
        0 if asked.is_ok() && flags.contains(LWA_ALPHA) => SeeThrough::Wholly,
        255 if asked.is_ok() && flags == LWA_ALPHA && !is_clicked_through => SeeThrough::No,
        _ => SeeThrough::Partly,
    }
}

/// Whether a window is a solid rectangle. In doubt it is not: then a private window behind
/// it counts as seen, and the recording stays hidden.
pub(super) fn hides_what_is_behind(hwnd: HWND) -> bool {
    if see_through(hwnd) != SeeThrough::No || is_cloaked(hwnd) {
        return false;
    }
    // A window with a shape of its own leaves something free.
    let mut shape = RECT::default();
    unsafe { GetWindowRgnBox(hwnd, &mut shape) == RGN_ERROR }
}

/// A strip narrower than this shows nothing anybody could read.
const READABLE: i32 = 8;

/// Whether nothing of `window` can be seen behind the windows `in_front` of it.
pub(super) fn is_covered(window: RECT, in_front: &[RECT]) -> bool {
    let can_be_read = |r: &RECT| r.right - r.left >= READABLE && r.bottom - r.top >= READABLE;
    let mut left_over = vec![window];
    left_over.retain(can_be_read);
    for &cover in in_front {
        if left_over.is_empty() {
            break;
        }
        left_over = left_over
            .into_iter()
            .flat_map(|part| without(part, cover))
            .filter(can_be_read)
            .collect();
    }
    left_over.is_empty()
}

/// What is left of `part` around `cover`: the strips above, below, left and right of it.
/// Some of them can be empty.
fn without(part: RECT, cover: RECT) -> [RECT; 4] {
    let hole = intersection(part, cover);
    if hole.left >= hole.right || hole.top >= hole.bottom {
        let nothing = RECT::default();
        return [part, nothing, nothing, nothing];
    }
    [
        RECT { bottom: hole.top, ..part },
        RECT { top: hole.bottom, ..part },
        RECT { top: hole.top, bottom: hole.bottom, right: hole.left, ..part },
        RECT { top: hole.top, bottom: hole.bottom, left: hole.right, ..part },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::{w, PCWSTR};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, SetLayeredWindowAttributes, LWA_COLORKEY, WINDOW_EX_STYLE,
        WS_POPUP,
    };

    /// With windows that never come up on the screen.
    #[test]
    fn a_window_that_lets_something_through_hides_nothing() {
        let (layered, clicked_through) = (WS_EX_LAYERED, WS_EX_TRANSPARENT);
        for (style, alpha, expected) in [
            (WINDOW_EX_STYLE(0), None, SeeThrough::No),
            (clicked_through, None, SeeThrough::Partly),
            // It draws its own transparency.
            (layered, None, SeeThrough::Partly),
            (layered, Some((255, LWA_ALPHA)), SeeThrough::No),
            (layered | clicked_through, Some((255, LWA_ALPHA)), SeeThrough::Partly),
            (layered, Some((128, LWA_ALPHA)), SeeThrough::Partly),
            (layered, Some((0, LWA_ALPHA)), SeeThrough::Wholly),
            (layered, Some((0, LWA_ALPHA | LWA_COLORKEY)), SeeThrough::Wholly),
            // One colour of it is missing.
            (layered, Some((255, LWA_COLORKEY)), SeeThrough::Partly),
            (layered, Some((0, LWA_COLORKEY)), SeeThrough::Partly),
        ] {
            let hwnd = unsafe {
                let none = PCWSTR::null();
                CreateWindowExW(style, w!("STATIC"), none, WS_POPUP, 0, 0, 100, 100, None, None, None, None)
            }
            .expect("a window");
            if let Some((alpha, flags)) = alpha {
                unsafe { SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, flags) }.unwrap();
            }
            let found = (see_through(hwnd), hides_what_is_behind(hwnd));
            unsafe { DestroyWindow(hwnd) }.unwrap();
            assert_eq!(found, (expected, expected == SeeThrough::No), "{style:?} {alpha:?}");
        }
    }

    fn guard(programs: &[&str], titles: &[&str]) -> PrivacyGuardConfig {
        let list = |entries: &[&str]| entries.iter().map(|e| e.to_string()).collect();
        PrivacyGuardConfig {
            enabled: true,
            blocked_executables: list(programs),
            blocked_title_substrings: list(titles),
        }
    }

    #[test]
    fn a_blocked_app_is_found_however_it_was_written() {
        for entry in [
            "1password",
            "1Password.exe",
            " 1PASSWORD.EXE ",
            r"C:\Program Files\1Password\1Password.exe",
            r#""C:\Program Files\1Password\1Password.exe""#,
        ] {
            let name = private_name(&guard(&[entry], &[]), "1Password.exe", "Vault");
            assert_eq!(name.as_deref(), Some("1Password"), "{entry}");
        }
        assert_eq!(private_name(&guard(&["", " "], &["", " "]), "game.exe", "A Game"), None);
    }

    #[test]
    fn a_private_page_is_named_by_the_words_that_matched() {
        let defaults = PrivacyGuardConfig::default();
        for (exe_name, title, name) in [
            ("msedge.exe", "My bank - [InPrivate] - Microsoft Edge", Some("InPrivate")),
            ("chrome.exe", "New Tab - Google Chrome (incognito)", Some("Incognito")),
            ("firefox.exe", "My Bitwarden Vault \u{2014} Mozilla Firefox", Some("Bitwarden")),
            ("eldenring.exe", "ELDEN RING", None),
        ] {
            assert_eq!(private_name(&defaults, exe_name, title).as_deref(), name, "{title}");
        }
        assert!(is_privacy_blocked_window(&guard(&[], &["\u{DC}bersicht"]), "a.exe", "\u{FC}BERSICHT"));
    }

    #[test]
    fn nothing_is_private_while_privacy_guard_is_off() {
        let off = PrivacyGuardConfig { enabled: false, ..PrivacyGuardConfig::default() };
        assert!(!is_privacy_blocked_window(&off, "1Password.exe", "InPrivate"));
        let everything = RECT { left: i32::MIN / 4, top: i32::MIN / 4, right: i32::MAX / 4, bottom: i32::MAX / 4 };
        assert_eq!(private_window_in(everything, &off), None);
    }

    #[test]
    fn a_window_is_covered_only_when_nothing_of_it_shows() {
        let rect = |left, top, right, bottom| RECT { left, top, right, bottom };
        let window = rect(100, 100, 900, 700);
        let left_half = rect(0, 0, 500, 1080);
        let right_half = rect(500, 0, 1920, 1080);
        for (what, in_front, covered) in [
            ("nothing in front", vec![], false),
            ("a window elsewhere", vec![rect(900, 100, 1800, 700)], false),
            ("a window over the middle", vec![rect(300, 300, 700, 500)], false),
            ("a window over one half", vec![left_half], false),
            ("a window over everything", vec![rect(0, 0, 1920, 1080)], true),
            ("exactly the same size", vec![window], true),
            ("two windows side by side", vec![left_half, right_half], true),
            ("two windows with a gap between them", vec![left_half, rect(540, 0, 1920, 1080)], false),
            ("a corner that looks out", vec![rect(100, 100, 900, 600), rect(100, 600, 800, 700)], false),
            ("a line as thin as a frame", vec![rect(102, 100, 900, 700)], true),
            (
                "four windows around an open middle",
                vec![
                    rect(100, 100, 900, 300),
                    rect(100, 500, 900, 700),
                    rect(100, 300, 300, 500),
                    rect(700, 300, 900, 500),
                ],
                false,
            ),
            (
                "the same four and one over the middle",
                vec![
                    rect(100, 100, 900, 300),
                    rect(100, 500, 900, 700),
                    rect(100, 300, 300, 500),
                    rect(700, 300, 900, 500),
                    rect(250, 250, 750, 550),
                ],
                true,
            ),
        ] {
            assert_eq!(is_covered(window, &in_front), covered, "{what}");
        }
        // Outside the recorded monitor there is nothing to see.
        let other_monitor = intersection(window, rect(1920, 0, 3840, 1080));
        assert!(is_covered(other_monitor, &[]));
    }
}
