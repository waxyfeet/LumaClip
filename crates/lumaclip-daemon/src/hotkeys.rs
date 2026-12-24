use lumaclip_core::HotkeyConfig;
use windows::Win32::Foundation::ERROR_HOTKEY_ALREADY_REGISTERED;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT, MOD_WIN, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_F10, VK_F11, VK_F12,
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

/// Registers global hotkeys for Save Replay, Drop Highlight Pin, Toggle Manual Record,
/// and the optional Toggle Instant Replay and Take Screenshot. Returns human-readable conflict/parse warnings
/// suitable for `DaemonTelemetry.hotkey_warnings`.
pub fn register_hotkeys(cfg: &HotkeyConfig) -> Vec<String> {
    let mut warnings = Vec::new();
    let mut seen: Vec<(u32, u32, &str)> = Vec::new();

    let mut check_and_reg = |id: i32, label: &'static str, combo: &str| {
        if let Some((mods, vk)) = parse_hotkey(combo) {
            if let Some((_, _, existing)) = seen.iter().find(|&&(m, k, _)| m == mods.0 && k == vk)
            {
                warnings.push(format!(
                    "{label} ({combo}) duplicates {existing} — assign distinct hotkeys in Settings"
                ));
                return;
            }
            seen.push((mods.0, vk, label));
        }
        if let Some(w) = register_one(id, label, combo) {
            warnings.push(w);
        }
    };

    check_and_reg(HK_SAVE_REPLAY, "Save Replay", &cfg.save_replay);
    check_and_reg(HK_DROP_MARKER, "Drop Highlight Pin", &cfg.drop_marker);
    check_and_reg(
        HK_MANUAL_REC,
        "Toggle Manual Record",
        &cfg.toggle_manual_record,
    );
    if let Some(combo) = cfg
        .toggle_replay
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        check_and_reg(HK_TOGGLE_REPLAY, "Toggle Instant Replay", combo);
    }
    if let Some(combo) = cfg
        .take_screenshot
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        check_and_reg(HK_TAKE_SCREENSHOT, "Take Screenshot", combo);
    }
    if let Some(combo) = cfg
        .save_last_30
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        check_and_reg(HK_SAVE_LAST_30, "Save the last 30 seconds", combo);
    }
    warnings
}

/// Unregisters all existing LumaClip hotkeys and re-registers the updated configuration.
pub fn re_register_hotkeys(cfg: &HotkeyConfig) -> Vec<String> {
    unregister_hotkeys();
    register_hotkeys(cfg)
}

/// Tries again to claim the keys that another program had, and leaves the ones that work
/// alone. Returns the warnings that are left.
pub fn retry_hotkeys(cfg: &HotkeyConfig) -> Vec<String> {
    re_register_hotkeys(cfg)
}

/// Which action (`HK_...`) the id of a `WM_HOTKEY` message stands for: one action can hold
/// several registrations.
pub fn action_of(hotkey_id: i32) -> i32 {
    hotkey_id
}

pub fn unregister_hotkeys() {
    unsafe {
        let _ = UnregisterHotKey(None, HK_SAVE_REPLAY);
        let _ = UnregisterHotKey(None, HK_DROP_MARKER);
        let _ = UnregisterHotKey(None, HK_MANUAL_REC);
        let _ = UnregisterHotKey(None, HK_TOGGLE_REPLAY);
        let _ = UnregisterHotKey(None, HK_TAKE_SCREENSHOT);
        let _ = UnregisterHotKey(None, HK_SAVE_LAST_30);
    }
}

fn register_one(id: i32, action_label: &str, combo: &str) -> Option<String> {
    let Some((mods, vk)) = parse_hotkey(combo) else {
        let msg = format!("{action_label}: could not parse hotkey '{combo}'");
        tracing::warn!("{msg}");
        return Some(msg);
    };
    unsafe {
        if let Err(e) = RegisterHotKey(None, id, mods | MOD_NOREPEAT, vk) {
            let code = e.code().0 as u32 & 0xFFFF;
            let collision_hint = if code == ERROR_HOTKEY_ALREADY_REGISTERED.0 {
                if combo.eq_ignore_ascii_case("Alt+F10")
                    || combo.eq_ignore_ascii_case("Alt+F9")
                    || combo.eq_ignore_ascii_case("Alt+F8")
                    || combo.eq_ignore_ascii_case("Alt+F1")
                {
                    " (already claimed by another app such as NVIDIA Overlay / GeForce Experience)"
                } else {
                    " (already claimed by another application)"
                }
            } else {
                ""
            };
            let msg = format!(
                "{action_label} ({combo}) registration conflict{collision_hint}: {e}"
            );
            tracing::warn!("{msg}");
            Some(msg)
        } else {
            tracing::info!("Registered global hotkey '{combo}' for {action_label} (id={id})");
            None
        }
    }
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
