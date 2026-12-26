use lumaclip_core::HotkeyConfig;
use std::cell::RefCell;
use windows::Win32::Foundation::ERROR_HOTKEY_ALREADY_REGISTERED;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT, MOD_WIN, VIRTUAL_KEY, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_F10, VK_F11,
    VK_F12,
    VK_F2, VK_F3, VK_F4, VK_F5, VK_F6, VK_F7, VK_F8, VK_F9, VK_HOME, VK_INSERT, VK_LEFT, VK_NEXT,
    VK_NUMPAD0, VK_NUMPAD1, VK_NUMPAD2, VK_NUMPAD3, VK_NUMPAD4, VK_NUMPAD5, VK_NUMPAD6,
    VK_NUMPAD7, VK_NUMPAD8, VK_NUMPAD9, VK_PAUSE, VK_PRIOR, VK_RIGHT, VK_SNAPSHOT, VK_SPACE,
    VK_TAB, VK_UP,
};

pub const HK_SAVE_REPLAY: i32 = 1;
pub const HK_DROP_MARKER: i32 = 2;
pub const HK_MANUAL_REC: i32 = 3;
pub const HK_TOGGLE_REPLAY: i32 = 4;
pub const HK_TAKE_SCREENSHOT: i32 = 5;
pub const HK_SAVE_LAST_30: i32 = 6;

/// One combination as Windows knows it.
///
/// Windows sends a hotkey only for exactly the keys it was registered with: `Alt+F10` does
/// nothing while a player holds Shift to sprint. So every combination is registered with
/// the other keys held down as well, under an id that leads back to the same action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Key {
    id: i32,
    mods: HOT_KEY_MODIFIERS,
    vk: u32,
}

impl Key {
    fn is_same_combination(&self, other: &Key) -> bool {
        (self.mods, self.vk) == (other.mods, other.vk)
    }

    /// This combination while `held` is held down too.
    fn while_holding(&self, held: HOT_KEY_MODIFIERS) -> Key {
        // Alt, Ctrl and Shift are the three lowest bits; the action keeps the four below.
        Key { id: self.id | (held.0 as i32) << 4, mods: self.mods | held, vk: self.vk }
    }
}

/// Which action (`HK_...`) the id of a `WM_HOTKEY` message stands for: one action holds
/// several registrations.
pub fn action_of(hotkey_id: i32) -> i32 {
    hotkey_id & 0xF
}

/// A combination the user chose, with the name the window has for its action.
struct Chosen<'a> {
    key: Key,
    action_name: &'static str,
    combo: &'a str,
}

#[derive(Default)]
struct Plan<'a> {
    chosen: Vec<Chosen<'a>>,
    /// The same combinations with other keys held down.
    extras: Vec<Key>,
    /// About keys that cannot work whatever Windows says.
    warnings: Vec<String>,
}

/// What to register for these settings.
fn plan(cfg: &HotkeyConfig) -> Plan<'_> {
    fn given(combo: &Option<String>) -> Option<&str> {
        combo.as_deref().filter(|c| !c.trim().is_empty())
    }
    let mut plan = Plan::default();
    for (action, action_name, combo) in [
        (HK_SAVE_REPLAY, "Save clip", Some(cfg.save_replay.as_str())),
        (HK_DROP_MARKER, "Mark this moment", Some(cfg.drop_marker.as_str())),
        (HK_MANUAL_REC, "Record until I stop", Some(cfg.toggle_manual_record.as_str())),
        (HK_TOGGLE_REPLAY, "Instant Replay on or off", given(&cfg.toggle_replay)),
        (HK_TAKE_SCREENSHOT, "Take a screenshot", given(&cfg.take_screenshot)),
        (HK_SAVE_LAST_30, "Save the last 30 seconds", given(&cfg.save_last_30)),
    ] {
        let Some(combo) = combo.map(str::trim) else {
            continue;
        };
        let Some((mods, vk)) = parse_hotkey(combo) else {
            plan.warnings.push(if combo.is_empty() {
                format!("{action_name}: no key is set. Choose one.")
            } else {
                format!("{action_name}: LumaClip does not know the key {combo}. Choose another key.")
            });
            continue;
        };
        let key = Key { id: action, mods, vk };
        if let Some(other) = plan.chosen.iter().find(|c| c.key.is_same_combination(&key)) {
            plan.warnings.push(format!(
                "{action_name}: {combo} is already the key for \"{}\". Choose another key.",
                other.action_name
            ));
            continue;
        }
        plan.chosen.push(Chosen { key, action_name, combo });
    }

    // One key more before two: when two actions could have the same combination, it goes to
    // the one the player is more likely to have meant.
    for held in [
        MOD_SHIFT,
        MOD_CONTROL,
        MOD_ALT,
        MOD_CONTROL | MOD_SHIFT,
        MOD_ALT | MOD_SHIFT,
        MOD_ALT | MOD_CONTROL,
    ] {
        for Chosen { key: chosen, .. } in &plan.chosen {
            let is_bare = chosen.mods.0 == 0;
            // With a key chosen alone, Alt makes a shortcut of its own, often one of
            // another program: Alt+F9 and Alt+F10 are NVIDIA's.
            if chosen.mods.0 & held.0 != 0 || (is_bare && held.contains(MOD_ALT)) {
                continue;
            }
            let extra = chosen.while_holding(held);
            let is_free = !belongs_to_everyone(&extra, is_bare)
                && !plan.chosen.iter().any(|c| c.key.is_same_combination(&extra))
                && !plan.extras.iter().any(|e| e.is_same_combination(&extra));
            if is_free {
                plan.extras.push(extra);
            }
        }
    }
    plan
}

/// Combinations that Windows or practically every program uses already. They are never
/// taken along with a key the user chose: copying, or closing a window, would stop working
/// everywhere. (A user can still choose most of them.)
///
/// `is_bare`: the user chose the key alone, without Ctrl, Alt or Shift.
fn belongs_to_everyone(key: &Key, is_bare: bool) -> bool {
    let holds = |m: HOT_KEY_MODIFIERS| key.mods.contains(m);
    let (alt, ctrl, shift) = (holds(MOD_ALT), holds(MOD_CONTROL), holds(MOD_SHIFT));
    if holds(MOD_WIN) {
        return true;
    }
    match VIRTUAL_KEY(key.vk as u16) {
        // Switching windows and tabs, the Start menu, Task Manager, pictures of the screen.
        VK_TAB | VK_ESCAPE | VK_SNAPSHOT => true,
        // Closing a window or a tab.
        VK_F4 => alt || ctrl,
        // The menu of the right mouse button.
        VK_F10 => shift && !alt && !ctrl,
        // Windows keeps this one for itself.
        VK_F12 => !alt && !ctrl,
        // Cut, copy and paste the old way; deleting for good; Ctrl+Alt+Del.
        VK_INSERT => !alt,
        VK_DELETE => !alt || ctrl,
        // "Break".
        VK_PAUSE => ctrl && !alt,
        // Moving around in a text and selecting it. Whoever gave this key to LumaClip has
        // given it away in every text, so there the other keys may as well be held.
        VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_HOME | VK_END | VK_PRIOR | VK_NEXT => {
            !alt && !is_bare
        }
        // Capital letters and signs, and the shortcuts of every program. Ctrl+Alt is the
        // AltGr key: on many keyboards it types a sign.
        VK_SPACE | VIRTUAL_KEY(0x30..=0x39 | 0x41..=0x5A) => ctrl || !alt,
        _ => false,
    }
}

/// Registers what is missing and gives back what is no longer wanted. Returns what does
/// not work, for the user. An extra that another program has is not worth a word: the key
/// the user chose works.
///
/// `register` answers with Windows' error number.
fn settle(
    held: &mut Vec<Key>,
    plan: Plan<'_>,
    mut register: impl FnMut(&Key) -> Result<(), u32>,
    mut release: impl FnMut(&Key),
) -> Vec<String> {
    held.retain(|key| {
        let is_wanted = plan.chosen.iter().any(|c| c.key == *key) || plan.extras.contains(key);
        if !is_wanted {
            release(key);
        }
        is_wanted
    });
    let mut warnings = plan.warnings;
    for Chosen { key, action_name, combo } in &plan.chosen {
        if held.contains(key) {
            continue;
        }
        match register(key) {
            Ok(()) => {
                tracing::info!("{combo} is the key for \"{action_name}\"");
                held.push(*key);
            }
            Err(code) => warnings.push(format!("{action_name}: {}", refusal(key, combo, code))),
        }
    }
    for extra in &plan.extras {
        let has_its_key = held.iter().any(|key| key.id == action_of(extra.id));
        if has_its_key && !held.contains(extra) && register(extra).is_ok() {
            held.push(*extra);
        }
    }
    warnings
}

/// Why Windows did not give a key, and what to do about it.
fn refusal(key: &Key, combo: &str, code: u32) -> String {
    let vk = VIRTUAL_KEY(key.vk as u16);
    if vk == VK_F12 && !key.mods.contains(MOD_ALT) && !key.mods.contains(MOD_CONTROL) {
        return format!("Windows keeps {combo} for itself. Choose another key.");
    }
    if code != ERROR_HOTKEY_ALREADY_REGISTERED.0 {
        return format!("Windows does not accept {combo} (error {code}). Choose another key.");
    }
    let is_one_of_nvidias =
        key.mods == MOD_ALT && matches!(vk, VK_F1 | VK_F8 | VK_F9 | VK_F10);
    let by_whom = if is_one_of_nvidias { ", probably the NVIDIA overlay" } else { "" };
    format!("{combo} is taken by another program{by_whom}. Close it or choose another key.")
}

thread_local! {
    /// What this thread has registered. Windows ties a hotkey to the thread that asked for
    /// it: that thread gets the messages, and only that thread can give the key back.
    static HELD: RefCell<Vec<Key>> = const { RefCell::new(Vec::new()) };
}

/// Registers the user's keys for the calling thread, which then gets a `WM_HOTKEY` message
/// for every press ([`action_of`]). Returns what does not work, in words for the user, for
/// `DaemonTelemetry.hotkey_warnings`.
///
/// All functions here that register or give back are for one and the same thread.
pub fn register_hotkeys(cfg: &HotkeyConfig) -> Vec<String> {
    let warnings = retry_hotkeys(cfg);
    for warning in &warnings {
        tracing::warn!("{warning}");
    }
    warnings
}

/// Unregisters all existing LumaClip hotkeys and re-registers the updated configuration.
pub fn re_register_hotkeys(cfg: &HotkeyConfig) -> Vec<String> {
    unregister_hotkeys();
    register_hotkeys(cfg)
}

/// Tries again to claim the keys that another program had, and leaves the ones that work
/// alone. Returns the warnings that are left. Costs next to nothing when all keys work.
pub fn retry_hotkeys(cfg: &HotkeyConfig) -> Vec<String> {
    HELD.with_borrow_mut(|held| {
        settle(
            held,
            plan(cfg),
            |key| {
                unsafe { RegisterHotKey(None, key.id, key.mods | MOD_NOREPEAT, key.vk) }
                    .map_err(|e| e.code().0 as u32 & 0xFFFF)
            },
            unregister,
        )
    })
}

pub fn unregister_hotkeys() {
    HELD.with_borrow_mut(|held| held.drain(..).for_each(|key| unregister(&key)));
}

fn unregister(key: &Key) {
    unsafe {
        let _ = UnregisterHotKey(None, key.id);
    }
}

/// Whether the key the user chose for an action (`HK_...`) works at this moment. Like the
/// others, for the thread that registers the keys.
pub fn is_registered(action: i32) -> bool {
    HELD.with_borrow(|held| held.iter().any(|key| key.id == action))
}

pub fn parse_hotkey(combo: &str) -> Option<(HOT_KEY_MODIFIERS, u32)> {
    let trimmed = combo.trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut mods = HOT_KEY_MODIFIERS(0);
    let mut vk: Option<u32> = None;

    for raw_part in trimmed.split('+') {
        let part = raw_part.trim().to_ascii_uppercase();
        if part.is_empty() {
            return None;
        }
        match part.as_str() {
            "ALT" => mods |= MOD_ALT,
            "CTRL" | "CONTROL" => mods |= MOD_CONTROL,
            "SHIFT" => mods |= MOD_SHIFT,
            "WIN" | "SUPER" | "META" => mods |= MOD_WIN,
            _ => {
                // Only one primary key token allowed
                if vk.is_some() {
                    return None;
                }
                vk = parse_virtual_key(&part);
                vk?;
            }
        }
    }

    vk.map(|k| (mods, k))
}

fn parse_virtual_key(key: &str) -> Option<u32> {
    match key {
        "F1" => Some(VK_F1.0 as u32),
        "F2" => Some(VK_F2.0 as u32),
        "F3" => Some(VK_F3.0 as u32),
        "F4" => Some(VK_F4.0 as u32),
        "F5" => Some(VK_F5.0 as u32),
        "F6" => Some(VK_F6.0 as u32),
        "F7" => Some(VK_F7.0 as u32),
        "F8" => Some(VK_F8.0 as u32),
        "F9" => Some(VK_F9.0 as u32),
        "F10" => Some(VK_F10.0 as u32),
        "F11" => Some(VK_F11.0 as u32),
        "F12" => Some(VK_F12.0 as u32),
        "SPACE" => Some(VK_SPACE.0 as u32),
        "INSERT" | "INS" => Some(VK_INSERT.0 as u32),
        "DELETE" | "DEL" => Some(VK_DELETE.0 as u32),
        "PAUSE" => Some(VK_PAUSE.0 as u32),
        "PRINTSCREEN" | "PRTSCR" | "PRTSC" | "SNAPSHOT" => Some(VK_SNAPSHOT.0 as u32),
        "HOME" => Some(VK_HOME.0 as u32),
        "END" => Some(VK_END.0 as u32),
        "PAGEUP" | "PGUP" => Some(VK_PRIOR.0 as u32),
        "PAGEDOWN" | "PGDN" => Some(VK_NEXT.0 as u32),
        "NUMPAD0" | "NUM0" => Some(VK_NUMPAD0.0 as u32),
        "NUMPAD1" | "NUM1" => Some(VK_NUMPAD1.0 as u32),
        "NUMPAD2" | "NUM2" => Some(VK_NUMPAD2.0 as u32),
        "NUMPAD3" | "NUM3" => Some(VK_NUMPAD3.0 as u32),
        "NUMPAD4" | "NUM4" => Some(VK_NUMPAD4.0 as u32),
        "NUMPAD5" | "NUM5" => Some(VK_NUMPAD5.0 as u32),
        "NUMPAD6" | "NUM6" => Some(VK_NUMPAD6.0 as u32),
        "NUMPAD7" | "NUM7" => Some(VK_NUMPAD7.0 as u32),
        "NUMPAD8" | "NUM8" => Some(VK_NUMPAD8.0 as u32),
        "NUMPAD9" | "NUM9" => Some(VK_NUMPAD9.0 as u32),
        "TAB" => Some(VK_TAB.0 as u32),
        "ESC" | "ESCAPE" => Some(VK_ESCAPE.0 as u32),
        "UP" => Some(VK_UP.0 as u32),
        "DOWN" => Some(VK_DOWN.0 as u32),
        "LEFT" => Some(VK_LEFT.0 as u32),
        "RIGHT" => Some(VK_RIGHT.0 as u32),
        single if single.len() == 1 => {
            let b = single.as_bytes()[0];
            if b.is_ascii_alphanumeric() {
                Some(b as u32)
            } else {
                None
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Settings with a key for "Save clip" and, if given, one for "Mark this moment".
    fn keys(save: &str, mark: &str) -> HotkeyConfig {
        HotkeyConfig {
            save_replay: save.into(),
            drop_marker: mark.into(),
            toggle_manual_record: "Ctrl+Alt+Shift+F11".into(),
            toggle_replay: None,
            take_screenshot: None,
            save_last_30: None,
        }
    }

    /// `Ctrl+Alt+Shift+F10`, as the settings write it.
    fn written(key: &Key) -> String {
        let mut text = String::new();
        for (held, name) in
            [(MOD_WIN, "Win+"), (MOD_CONTROL, "Ctrl+"), (MOD_ALT, "Alt+"), (MOD_SHIFT, "Shift+")]
        {
            if key.mods.contains(held) {
                text.push_str(name);
            }
        }
        let name = EVERY_KEY.iter().find(|name| parse_virtual_key(name) == Some(key.vk));
        text + name.expect("a key with a name")
    }

    const EVERY_KEY: &[&str] = &[
        "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12", "SPACE",
        "INSERT", "DELETE", "PAUSE", "PRINTSCREEN", "HOME", "END", "PAGEUP", "PAGEDOWN",
        "NUMPAD0", "NUMPAD1", "NUMPAD2", "NUMPAD3", "NUMPAD4", "NUMPAD5", "NUMPAD6", "NUMPAD7",
        "NUMPAD8", "NUMPAD9", "TAB", "ESC", "UP", "DOWN", "LEFT", "RIGHT", "A", "C", "E", "K",
        "N", "Q", "S", "T", "V", "W", "X", "Z", "0", "1", "7",
    ];

    /// The combinations that save a clip as well, for a key chosen for that.
    fn also_works(combo: &str) -> Vec<String> {
        let cfg = keys(combo, "");
        let plan = plan(&cfg);
        plan.extras
            .iter()
            .filter(|key| action_of(key.id) == HK_SAVE_REPLAY)
            .map(written)
            .collect()
    }

    #[test]
    fn a_key_works_while_other_keys_are_held() {
        for (chosen, also) in [
            ("Alt+F10", vec!["Alt+Shift+F10", "Ctrl+Alt+F10", "Ctrl+Alt+Shift+F10"]),
            ("Ctrl+F5", vec!["Ctrl+Shift+F5", "Ctrl+Alt+F5", "Ctrl+Alt+Shift+F5"]),
            ("Ctrl+Shift+F9", vec!["Ctrl+Alt+Shift+F9"]),
            ("F9", vec!["Shift+F9", "Ctrl+F9", "Ctrl+Shift+F9"]),
            ("PageDown", vec!["Shift+PAGEDOWN", "Ctrl+PAGEDOWN", "Ctrl+Shift+PAGEDOWN"]),
            ("Pause", vec!["Shift+PAUSE"]),
            ("Alt+K", vec!["Alt+Shift+K"]),
            ("Alt+Insert", vec!["Alt+Shift+INSERT", "Ctrl+Alt+INSERT", "Ctrl+Alt+Shift+INSERT"]),
            // What is left out here belongs to Windows or to every program.
            ("F4", vec!["Shift+F4"]),
            ("F10", vec!["Ctrl+F10", "Ctrl+Shift+F10"]),
            ("Insert", vec![]),
            ("Ctrl+Left", vec!["Ctrl+Alt+LEFT", "Ctrl+Alt+Shift+LEFT"]),
            ("Alt+Delete", vec!["Alt+Shift+DELETE"]),
            ("Ctrl+K", vec![]),
            ("Shift+Esc", vec![]),
            ("Shift+Tab", vec![]),
            ("Alt+PrintScreen", vec![]),
            ("Win+F9", vec![]),
        ] {
            assert_eq!(also_works(chosen), also, "{chosen}");
        }
    }

    #[test]
    fn no_key_takes_along_what_windows_or_every_program_uses() {
        let forbidden = [
            "Ctrl+Shift+Esc", "Ctrl+Esc", "Alt+Esc", "Alt+Tab", "Alt+Shift+Tab", "Ctrl+Alt+Tab",
            "Ctrl+Tab", "Ctrl+Shift+Tab", "Shift+Tab", "Alt+F4", "Alt+Shift+F4", "Ctrl+F4",
            "Ctrl+Alt+Delete", "Shift+Delete", "Ctrl+Delete", "Ctrl+Shift+Delete",
            "Shift+Insert", "Ctrl+Insert", "Shift+F10", "Shift+F12", "Ctrl+Pause",
            "Alt+PrintScreen", "Shift+PrintScreen", "Alt+Shift+PrintScreen", "Shift+Space",
            "Ctrl+Space", "Shift+A", "Shift+1", "Ctrl+A", "Ctrl+C", "Ctrl+V", "Ctrl+X", "Ctrl+Z",
            "Ctrl+S", "Ctrl+W", "Ctrl+T", "Ctrl+N", "Ctrl+0", "Ctrl+1", "Ctrl+Shift+T",
            "Ctrl+Shift+V", "Ctrl+Shift+N", "Ctrl+Shift+S", "Ctrl+Alt+Q", "Ctrl+Alt+E",
            "Ctrl+Alt+7", "Ctrl+Alt+Shift+Z",
        ]
        .map(|combo| parse_hotkey(combo).expect(combo));
        let in_a_text = [
            "Shift+Left", "Ctrl+Left", "Ctrl+Shift+Left", "Shift+Down", "Shift+Home",
            "Ctrl+Home", "Ctrl+Shift+End", "Shift+PageUp", "Ctrl+PageDown",
        ]
        .map(|combo| parse_hotkey(combo).expect(combo));

        for key in EVERY_KEY {
            for held in ["", "Alt+", "Ctrl+", "Shift+", "Ctrl+Alt+", "Alt+Shift+", "Ctrl+Shift+",
                "Win+", "Win+Shift+"]
            {
                let chosen = format!("{held}{key}");
                for extra in plan(&keys(&chosen, "")).extras {
                    let combination = (extra.mods, extra.vk);
                    assert!(!forbidden.contains(&combination), "{chosen} takes {}", written(&extra));
                    assert!(!extra.mods.contains(MOD_WIN), "{chosen} takes {}", written(&extra));
                    assert!(
                        held.is_empty() || !in_a_text.contains(&combination),
                        "{chosen} takes {}",
                        written(&extra)
                    );
                }
            }
        }
    }

    #[test]
    fn every_registration_leads_back_to_its_action() {
        let cfg = HotkeyConfig {
            toggle_replay: Some("Alt+F7".into()),
            save_last_30: Some("Alt+F6".into()),
            ..HotkeyConfig::default()
        };
        let plan = plan(&cfg);
        assert!(plan.warnings.is_empty());
        assert_eq!(plan.chosen.len(), 6);
        assert_eq!(plan.extras.len(), 6 * 3);
        for Chosen { key, .. } in &plan.chosen {
            assert_eq!(action_of(key.id), key.id);
            let of_this_action = plan.extras.iter().filter(|extra| action_of(extra.id) == key.id);
            assert_eq!(of_this_action.filter(|extra| extra.vk == key.vk).count(), 3);
        }
        // Windows tells registrations apart by their id.
        let mut ids: Vec<i32> = plan.extras.iter().map(|key| key.id).collect();
        ids.extend(plan.chosen.iter().map(|c| c.key.id));
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 6 * 4);
    }

    #[test]
    fn a_key_the_user_chose_is_never_taken_as_an_extra() {
        // Alt+Shift+F10 marks a moment, so holding Shift must not save there.
        let cfg = keys("Alt+F10", "Alt+Shift+F10");
        let plan = plan(&cfg);
        let saves: Vec<String> = plan
            .extras
            .iter()
            .filter(|key| action_of(key.id) == HK_SAVE_REPLAY)
            .map(written)
            .collect();
        // Both could have the last one. It is one more key for marking and two for saving.
        assert_eq!(saves, ["Ctrl+Alt+F10"]);
        let last = plan.extras.iter().find(|key| written(key) == "Ctrl+Alt+Shift+F10").unwrap();
        assert_eq!(action_of(last.id), HK_DROP_MARKER);
    }

    /// Windows, with some combinations in other programs' hands.
    struct FakeWindows {
        taken: Vec<&'static str>,
        asked: Vec<String>,
        given_back: Vec<String>,
    }

    impl FakeWindows {
        fn settle(&mut self, held: &mut Vec<Key>, cfg: &HotkeyConfig) -> Vec<String> {
            self.asked.clear();
            self.given_back.clear();
            let Self { taken, asked, given_back } = self;
            settle(
                held,
                plan(cfg),
                |key| {
                    asked.push(written(key));
                    let is_taken = taken.iter().any(|t| parse_hotkey(t) == Some((key.mods, key.vk)));
                    if is_taken { Err(ERROR_HOTKEY_ALREADY_REGISTERED.0) } else { Ok(()) }
                },
                |key| given_back.push(written(key)),
            )
        }
    }

    #[test]
    fn only_a_missing_chosen_key_is_worth_a_warning_and_only_it_is_tried_again() {
        let cfg = keys("Alt+F10", "F6");
        let mut windows = FakeWindows {
            taken: vec!["Alt+F10", "Ctrl+F6"],
            asked: vec![],
            given_back: vec![],
        };
        let mut held = Vec::new();
        let warnings = windows.settle(&mut held, &cfg);
        assert_eq!(
            warnings,
            ["Save clip: Alt+F10 is taken by another program, probably the NVIDIA overlay. \
              Close it or choose another key."]
        );
        // Without the key itself its extras would only puzzle.
        assert!(!windows.asked.iter().any(|key| key.ends_with("F10") && key != "Alt+F10"));
        let works = |held: &[Key], combo: &str| held.iter().any(|key| written(key) == combo);
        assert!(works(&held, "F6") && works(&held, "Shift+F6") && !works(&held, "Ctrl+F6"));

        // The other program is still there: only what is missing is asked for.
        assert_eq!(windows.settle(&mut held, &cfg).len(), 1);
        assert_eq!(windows.asked, ["Alt+F10", "Ctrl+F6"]);

        // It is gone.
        windows.taken.clear();
        assert!(windows.settle(&mut held, &cfg).is_empty());
        assert!(works(&held, "Alt+F10") && works(&held, "Alt+Shift+F10"));
        windows.settle(&mut held, &cfg);
        assert!(windows.asked.is_empty(), "nothing is missing");

        // Another key for saving: the old one and its extras are given back.
        windows.settle(&mut held, &keys("Alt+F8", "F6"));
        assert_eq!(windows.given_back.len(), 4);
        assert!(windows.given_back.iter().all(|key| key.ends_with("F10")));
        assert!(works(&held, "Alt+F8") && works(&held, "F6") && !works(&held, "Alt+F10"));
    }

    #[test]
    fn a_warning_names_the_action_and_says_what_to_do() {
        let warnings = |cfg: &HotkeyConfig| plan(cfg).warnings;
        assert_eq!(
            warnings(&keys("Alt+F10", "alt+f10")),
            ["Mark this moment: alt+f10 is already the key for \"Save clip\". Choose another key."]
        );
        assert_eq!(
            warnings(&keys("Alt+Foo", "Alt+F9")),
            ["Save clip: LumaClip does not know the key Alt+Foo. Choose another key."]
        );
        assert_eq!(warnings(&keys("  ", "Alt+F9")), ["Save clip: no key is set. Choose one."]);
        // A key that may be left out, left out.
        let cfg = HotkeyConfig { toggle_replay: Some(" ".into()), ..HotkeyConfig::default() };
        assert!(warnings(&cfg).is_empty());

        let refused = |combo: &str, code| {
            let (mods, vk) = parse_hotkey(combo).unwrap();
            refusal(&Key { id: 1, mods, vk }, combo, code)
        };
        let taken = ERROR_HOTKEY_ALREADY_REGISTERED.0;
        assert_eq!(
            refused("Ctrl+F6", taken),
            "Ctrl+F6 is taken by another program. Close it or choose another key."
        );
        assert_eq!(refused("F12", taken), "Windows keeps F12 for itself. Choose another key.");
        assert_eq!(
            refused("Ctrl+F6", 87),
            "Windows does not accept Ctrl+F6 (error 87). Choose another key."
        );
    }

    #[test]
    fn parse_hotkey_supports_function_alnum_and_named_keys() {
        assert_eq!(parse_hotkey("Alt+F10"), Some((MOD_ALT, VK_F10.0 as u32)));
        assert_eq!(
            parse_hotkey("Ctrl+Shift+Space"),
            Some((MOD_CONTROL | MOD_SHIFT, VK_SPACE.0 as u32))
        );
        assert_eq!(
            parse_hotkey("alt + insert"),
            Some((MOD_ALT, VK_INSERT.0 as u32))
        );
        assert_eq!(
            parse_hotkey("Control+Pause"),
            Some((MOD_CONTROL, VK_PAUSE.0 as u32))
        );
        assert_eq!(
            parse_hotkey("Alt+PrintScreen"),
            Some((MOD_ALT, VK_SNAPSHOT.0 as u32))
        );
        assert_eq!(parse_hotkey("Shift+Home"), Some((MOD_SHIFT, VK_HOME.0 as u32)));
        assert_eq!(parse_hotkey("Ctrl+End"), Some((MOD_CONTROL, VK_END.0 as u32)));
        assert_eq!(
            parse_hotkey("Alt+PageUp"),
            Some((MOD_ALT, VK_PRIOR.0 as u32))
        );
        assert_eq!(
            parse_hotkey("Alt+PageDown"),
            Some((MOD_ALT, VK_NEXT.0 as u32))
        );
        assert_eq!(
            parse_hotkey("Ctrl+Numpad0"),
            Some((MOD_CONTROL, VK_NUMPAD0.0 as u32))
        );
        assert_eq!(
            parse_hotkey("Ctrl+Numpad9"),
            Some((MOD_CONTROL, VK_NUMPAD9.0 as u32))
        );
        assert_eq!(parse_hotkey("Alt+K"), Some((MOD_ALT, b'K' as u32)));
        assert_eq!(parse_hotkey("Ctrl+7"), Some((MOD_CONTROL, b'7' as u32)));
        assert_eq!(parse_hotkey("Alt+F7"), Some((MOD_ALT, VK_F7.0 as u32)));
    }

    #[test]
    fn parse_hotkey_supports_single_non_typing_keys_without_modifiers() {
        let none = HOT_KEY_MODIFIERS(0);
        assert_eq!(parse_hotkey("F9"), Some((none, VK_F9.0 as u32)));
        assert_eq!(parse_hotkey("F12"), Some((none, VK_F12.0 as u32)));
        assert_eq!(parse_hotkey("PageUp"), Some((none, VK_PRIOR.0 as u32)));
        assert_eq!(parse_hotkey("PageDown"), Some((none, VK_NEXT.0 as u32)));
        assert_eq!(parse_hotkey("Insert"), Some((none, VK_INSERT.0 as u32)));
        assert_eq!(parse_hotkey("Home"), Some((none, VK_HOME.0 as u32)));
        assert_eq!(parse_hotkey("End"), Some((none, VK_END.0 as u32)));
        assert_eq!(parse_hotkey("Pause"), Some((none, VK_PAUSE.0 as u32)));
        assert_eq!(parse_hotkey("Numpad5"), Some((none, VK_NUMPAD5.0 as u32)));
    }

    #[test]
    fn parse_hotkey_rejects_invalid_and_empty_combos() {
        assert_eq!(parse_hotkey(""), None);
        assert_eq!(parse_hotkey("   "), None);
        assert_eq!(parse_hotkey("Alt+"), None);
        assert_eq!(parse_hotkey("Ctrl+Shift"), None);
        assert_eq!(parse_hotkey("Alt+UnknownKey"), None);
        assert_eq!(parse_hotkey("Alt+F9+F10"), None);
    }
}
