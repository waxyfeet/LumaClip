//! Start with Windows.

use crate::*;

pub(crate) const RUN_KEY_PATH: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
pub(crate) const RUN_VALUE_NAME: PCWSTR = w!("LumaClip");
pub(crate) const LEGACY_RUN_VALUE_NAME: PCWSTR = w!("LumaClipDaemon");

#[tauri::command]
pub(crate) async fn get_autostart_enabled() -> Result<bool, String> {
    tokio::task::spawn_blocking(|| unsafe {
        let mut hkey = HKEY::default();
        let status = RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY_PATH, 0, KEY_READ, &mut hkey);
        if status.is_err() {
            return Ok(false);
        }
        let query = RegQueryValueExW(hkey, RUN_VALUE_NAME, None, None, None, None);
        let _ = RegCloseKey(hkey);
        Ok(query.is_ok())
    })
    .await
    .map_err(|e| e.to_string())?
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
    tokio::task::spawn_blocking(move || set_autostart_registry(enabled))
        .await
        .map_err(|e| e.to_string())?
}
