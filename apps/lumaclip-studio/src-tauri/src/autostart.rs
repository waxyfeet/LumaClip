//! Start with Windows.

use crate::commands::shell::AutostartState;
use crate::*;

pub(crate) const RUN_KEY_PATH: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
/// Task Manager's own switches for the programs in the key above. They are the user's:
/// LumaClip only reads them.
const APPROVED_KEY_PATH: PCWSTR =
    w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run");
pub(crate) const RUN_VALUE_NAME: PCWSTR = w!("LumaClip");
pub(crate) const LEGACY_RUN_VALUE_NAME: PCWSTR = w!("LumaClipDaemon");

/// Whether LumaClip starts with Windows, as Windows sees it.
pub(crate) fn read_autostart() -> AutostartState {
    let on = read_value(RUN_KEY_PATH).is_some();
    let blocked_by_windows = on && read_value(APPROVED_KEY_PATH).is_some_and(|v| switched_off(&v));
    AutostartState { on, blocked_by_windows }
}

/// LumaClip's value in a key of the current user.
fn read_value(key: PCWSTR) -> Option<Vec<u8>> {
    unsafe {
        let mut len = 0u32;
        let name = RUN_VALUE_NAME;
        RegGetValueW(HKEY_CURRENT_USER, key, name, RRF_RT_ANY, None, None, Some(&mut len)).ok().ok()?;
        let mut value = vec![0u8; len as usize];
        let into = Some(value.as_mut_ptr() as *mut _);
        RegGetValueW(HKEY_CURRENT_USER, key, name, RRF_RT_ANY, None, into, Some(&mut len)).ok().ok()?;
        value.truncate(len as usize);
        Some(value)
    }
}

/// Task Manager's switch: an odd first byte is off. (After it comes the time at which it
/// was switched off.)
fn switched_off(switch: &[u8]) -> bool {
    switch.first().is_some_and(|b| b % 2 == 1)
}

#[tauri::command]
pub(crate) async fn get_autostart_enabled() -> Result<bool, String> {
    tokio::task::spawn_blocking(|| read_autostart().on)
        .await
        .map_err(|e| e.to_string())
}

pub(crate) fn set_autostart_registry(enabled: bool) -> Result<(), String> {
    unsafe {
        if enabled {
            let exe = std::env::current_exe()
                .map_err(|e| format!("Failed to locate LumaClip executable: {e}"))?;
            let cmd = format!("\"{}\" --minimized", exe.display());
            let wide: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
            let byte_len = wide.len() * 2;
            let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, byte_len);

            let mut hkey = HKEY::default();
            let res = RegCreateKeyExW(
                HKEY_CURRENT_USER,
                RUN_KEY_PATH,
                0,
                None,
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut hkey,
                None,
            );
            if let Err(e) = res.ok() {
                return Err(format!("Failed to open HKCU Run registry key: {e}"));
            }
            let set_res = RegSetValueExW(hkey, RUN_VALUE_NAME, 0, REG_SZ, Some(bytes));
            let _ = RegDeleteValueW(hkey, LEGACY_RUN_VALUE_NAME);
            let _ = RegCloseKey(hkey);
            set_res
                .ok()
                .map_err(|e| format!("Failed to write HKCU Run value: {e}"))?;
        } else {
            let mut hkey = HKEY::default();
            let res = RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY_PATH, 0, KEY_WRITE, &mut hkey);
            if res.is_ok() {
                let del_res = RegDeleteValueW(hkey, RUN_VALUE_NAME);
                let _ = RegDeleteValueW(hkey, LEGACY_RUN_VALUE_NAME);
                let _ = RegCloseKey(hkey);
                if del_res != ERROR_FILE_NOT_FOUND {
                    del_res
                        .ok()
                        .map_err(|e| format!("Failed to remove HKCU Run value: {e}"))?;
                }
            }
        }
        Ok(())
    }
}

#[tauri::command]
pub(crate) async fn set_autostart_enabled(enabled: bool) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        let was_on = read_autostart().on;
        set_autostart_registry(enabled)?;
        // Told to whoever has just switched it on, not again at every save of the settings.
        if enabled && !was_on && read_autostart().blocked_by_windows {
            return Err("LumaClip is switched off in Task Manager, and that counts more. \
                        To let it start with Windows, open Task Manager, choose \"Startup apps\" \
                        and switch LumaClip on there."
                .to_string());
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_switched_off_in_task_manager_is_seen_as_off() {
        let at = [0x5a, 0x11, 0xc0, 0x3e, 0x8d, 0x75, 0xdc, 0x01];
        let switch = |first: u8, time: [u8; 8]| [&[first, 0, 0, 0][..], &time[..]].concat();
        assert!(switched_off(&switch(0x03, at)));
        assert!(switched_off(&switch(0x07, at)));
        assert!(!switched_off(&switch(0x02, [0; 8])));
        assert!(!switched_off(&switch(0x06, [0; 8])));
        assert!(!switched_off(&[]), "nobody has touched the switch");
    }
}
