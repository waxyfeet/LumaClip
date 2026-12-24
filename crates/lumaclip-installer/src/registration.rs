//! What Windows knows about LumaClip: its entry in Settings > Apps, start with Windows and
//! the shortcuts.

use crate::folders::{remove_file_if_exists, InstallPaths};
use crate::*;
use std::fs;
use windows::core::Interface;
use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_DWORD,
    REG_OPTION_NON_VOLATILE, REG_SZ,
};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

pub(crate) const RUN_KEY_PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
pub(crate) const RUN_VALUE_NAME: &str = "LumaClip";
pub(crate) const LEGACY_RUN_VALUE_NAME: &str = "LumaClipDaemon";
pub(crate) const UNINSTALL_KEY_PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\LumaClip";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UninstallEntry {
    pub display_name: String,
    pub display_version: String,
    pub publisher: String,
    pub install_location: String,
    pub display_icon: String,
    pub uninstall_string: String,
    pub quiet_uninstall_string: String,
    pub estimated_size_kb: u32,
}

/// True when the HKCU Run value that starts LumaClip with Windows exists.
pub(crate) fn autostart_is_registered() -> bool {
    let w_key = to_wide(RUN_KEY_PATH);
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(w_key.as_ptr()), 0, KEY_READ, &mut hkey).is_err()
        {
            return false;
        }
        // The value older versions wrote counts too: the install replaces it with the
        // current one, and treating it as "off" would end autostart on that upgrade.
        let found = [RUN_VALUE_NAME, LEGACY_RUN_VALUE_NAME].iter().any(|name| {
            let w_val = to_wide(name);
            RegQueryValueExW(hkey, PCWSTR(w_val.as_ptr()), None, None, None, None).is_ok()
        });
        let _ = RegCloseKey(hkey);
        found
    }
}

pub(crate) fn autostart_command_line(app_exe: &Path) -> String {
    format!("\"{}\" --minimized", app_exe.display())
}

pub(crate) fn uninstall_command_line(uninstaller_exe: &Path) -> String {
    format!("\"{}\" --uninstall", uninstaller_exe.display())
}

pub(crate) fn quiet_uninstall_command_line(uninstaller_exe: &Path) -> String {
    format!("\"{}\" --uninstall /S", uninstaller_exe.display())
}

pub(crate) fn display_icon_value(app_exe: &Path) -> String {
    format!("{},0", app_exe.display())
}

pub(crate) fn build_uninstall_entry(paths: &InstallPaths, installed_payload_bytes: u64) -> UninstallEntry {
    let estimated_size_kb = ((installed_payload_bytes / 1024).max(1)).min(u32::MAX as u64) as u32;
    UninstallEntry {
        display_name: APP_NAME.to_string(),
        display_version: APP_VERSION.to_string(),
        publisher: APP_PUBLISHER.to_string(),
        install_location: paths.install_dir.to_string_lossy().into_owned(),
        display_icon: display_icon_value(&paths.app_exe),
        uninstall_string: uninstall_command_line(&paths.uninstaller_exe),
        quiet_uninstall_string: quiet_uninstall_command_line(&paths.uninstaller_exe),
        estimated_size_kb,
    }
}

pub(crate) fn create_shortcut(
    lnk_path: &Path,
    target_exe: &Path,
    args: &str,
    working_dir: &Path,
    description: &str,
    icon_path: &Path,
) -> Result<()> {
    if let Some(parent) = lnk_path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create shortcut dir {}", parent.display()))?;
    }

    let _com = ComApartmentGuard::new()?;
    unsafe {
        let shell_link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
            .context("Failed to create ShellLink COM object")?;

        let w_target = to_wide(&target_exe.to_string_lossy());
        shell_link
            .SetPath(PCWSTR(w_target.as_ptr()))
            .context("IShellLinkW::SetPath failed")?;

        if !args.is_empty() {
            let w_args = to_wide(args);
            shell_link
                .SetArguments(PCWSTR(w_args.as_ptr()))
                .context("IShellLinkW::SetArguments failed")?;
        }

        let w_work = to_wide(&working_dir.to_string_lossy());
        shell_link
            .SetWorkingDirectory(PCWSTR(w_work.as_ptr()))
            .context("IShellLinkW::SetWorkingDirectory failed")?;

        let w_desc = to_wide(description);
        shell_link
            .SetDescription(PCWSTR(w_desc.as_ptr()))
            .context("IShellLinkW::SetDescription failed")?;

        let w_icon = to_wide(&icon_path.to_string_lossy());
        shell_link
            .SetIconLocation(PCWSTR(w_icon.as_ptr()), 0)
            .context("IShellLinkW::SetIconLocation failed")?;

        let persist: IPersistFile = shell_link
            .cast()
            .context("Failed to query IPersistFile from IShellLinkW")?;
        let w_lnk = to_wide(&lnk_path.to_string_lossy());
        persist
            .Save(PCWSTR(w_lnk.as_ptr()), true)
            .with_context(|| format!("Failed to save shortcut {}", lnk_path.display()))?;
    }
    Ok(())
}

pub(crate) fn reg_set_sz(hkey: HKEY, name: &str, value: &str) -> Result<()> {
    let w_name = to_wide(name);
    let w_val = to_wide(value);
    let bytes = unsafe {
        std::slice::from_raw_parts(w_val.as_ptr() as *const u8, w_val.len() * 2)
    };
    unsafe {
        RegSetValueExW(hkey, PCWSTR(w_name.as_ptr()), 0, REG_SZ, Some(bytes))
            .ok()
            .with_context(|| format!("Failed to set registry string '{name}'"))
    }
}

pub(crate) fn reg_set_dword(hkey: HKEY, name: &str, value: u32) -> Result<()> {
    let w_name = to_wide(name);
    let bytes = value.to_le_bytes();
    unsafe {
        RegSetValueExW(hkey, PCWSTR(w_name.as_ptr()), 0, REG_DWORD, Some(&bytes))
            .ok()
            .with_context(|| format!("Failed to set registry DWORD '{name}'"))
    }
}

pub(crate) fn reg_delete_value_if_present(hkey: HKEY, name: &str) -> Result<()> {
    let w_val_name = to_wide(name);
    unsafe {
        let del_res = RegDeleteValueW(hkey, PCWSTR(w_val_name.as_ptr()));
        if del_res != ERROR_FILE_NOT_FOUND {
            del_res
                .ok()
                .with_context(|| format!("Failed to remove HKCU Run {name} entry"))?;
        }
    }
    Ok(())
}

pub(crate) fn set_autostart_registry(enabled: bool, app_exe: &Path) -> Result<()> {
    let w_key = to_wide(RUN_KEY_PATH);
    unsafe {
        if enabled {
            let mut hkey = HKEY::default();
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(w_key.as_ptr()),
                0,
                None,
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut hkey,
                None,
            )
            .ok()
            .context("Failed to open HKCU Run registry key")?;
            let res = (|| {
                let _ = reg_delete_value_if_present(hkey, LEGACY_RUN_VALUE_NAME);
                reg_set_sz(hkey, RUN_VALUE_NAME, &autostart_command_line(app_exe))
            })();
            let _ = RegCloseKey(hkey);
            res
        } else {
            let mut hkey = HKEY::default();
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(w_key.as_ptr()),
                0,
                KEY_WRITE,
                &mut hkey,
            )
            .is_ok()
            {
                let res: Result<()> = (|| {
                    reg_delete_value_if_present(hkey, RUN_VALUE_NAME)?;
                    reg_delete_value_if_present(hkey, LEGACY_RUN_VALUE_NAME)?;
                    Ok(())
                })();
                let _ = RegCloseKey(hkey);
                res?;
            }
            Ok(())
        }
    }
}

pub(crate) fn write_uninstall_registry(entry: &UninstallEntry) -> Result<()> {
    let w_key = to_wide(UNINSTALL_KEY_PATH);
    unsafe {
        let mut hkey = HKEY::default();
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(w_key.as_ptr()),
            0,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        )
        .ok()
        .context("Failed to create Uninstall registry key")?;

        let res = (|| {
            reg_set_sz(hkey, "DisplayName", &entry.display_name)?;
            reg_set_sz(hkey, "DisplayVersion", &entry.display_version)?;
            reg_set_sz(hkey, "Publisher", &entry.publisher)?;
            reg_set_sz(hkey, "InstallLocation", &entry.install_location)?;
            reg_set_sz(hkey, "DisplayIcon", &entry.display_icon)?;
            reg_set_sz(hkey, "UninstallString", &entry.uninstall_string)?;
            reg_set_sz(hkey, "QuietUninstallString", &entry.quiet_uninstall_string)?;
            reg_set_dword(hkey, "NoModify", 1)?;
            reg_set_dword(hkey, "NoRepair", 1)?;
            reg_set_dword(hkey, "EstimatedSize", entry.estimated_size_kb)?;
            Ok(())
        })();

        let _ = RegCloseKey(hkey);
        res
    }
}

pub(crate) fn read_uninstall_install_location() -> Option<PathBuf> {
    let w_key = to_wide(UNINSTALL_KEY_PATH);
    let w_val = to_wide("InstallLocation");
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(w_key.as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return None;
        }
        let mut buf_bytes = [0u8; 1024];
        let mut size = buf_bytes.len() as u32;
        let status = RegQueryValueExW(
            hkey,
            PCWSTR(w_val.as_ptr()),
            None,
            None,
            Some(buf_bytes.as_mut_ptr()),
            Some(&mut size),
        );
        let _ = RegCloseKey(hkey);
        if status.is_err() || size < 2 {
            return None;
        }
        let u16_len = (size as usize) / 2;
        let mut wide = Vec::with_capacity(u16_len);
        for chunk in buf_bytes[..u16_len * 2].chunks_exact(2) {
            wide.push(u16::from_le_bytes([chunk[0], chunk[1]]));
        }
        while wide.last() == Some(&0) {
            wide.pop();
        }
        let s = String::from_utf16_lossy(&wide);
        if s.trim().is_empty() {
            None
        } else {
            Some(PathBuf::from(s))
        }
    }
}

pub(crate) fn delete_uninstall_registry() -> Result<()> {
    let w_key = to_wide(UNINSTALL_KEY_PATH);
    unsafe {
        let status = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(w_key.as_ptr()));
        if status != ERROR_FILE_NOT_FOUND {
            status
                .ok()
                .context("Failed to remove Uninstall registry key")?;
        }
    }
    Ok(())
}

pub(crate) fn remove_legacy_shortcuts(paths: &InstallPaths) {
    if let Some(desktop_lnk) = &paths.desktop_shortcut {
        if let Some(desktop_dir) = desktop_lnk.parent() {
            let _ = remove_file_if_exists(&desktop_dir.join("LumaClip Studio.lnk"));
        }
    }
    if let Some(sm_dir) = &paths.start_menu_dir {
        let _ = remove_file_if_exists(&sm_dir.join("LumaClip Studio.lnk"));
    }
}
