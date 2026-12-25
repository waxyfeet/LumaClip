//! What Windows knows about LumaClip: its entry in Settings > Apps, start with Windows and
//! the shortcuts.

use crate::files::remove_file_if_exists;
use crate::folders::{is_path_inside_dir, InstallPaths, UserFolders};
use crate::*;
use std::fs;
use windows::core::Interface;
use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Com::{
    CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_DWORD,
    REG_OPTION_NON_VOLATILE, REG_SAM_FLAGS, REG_SZ,
};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

const RUN_KEY_PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
pub(crate) const RUN_VALUE_NAME: &str = "LumaClip";
pub(crate) const LEGACY_RUN_VALUE_NAME: &str = "LumaClipDaemon";
const UNINSTALL_KEY_PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\LumaClip";

const APP_SHORTCUT: &str = "LumaClip.lnk";
const UNINSTALL_SHORTCUT: &str = "Uninstall LumaClip.lnk";
/// The name of the app's shortcut before the two programs became one.
const LEGACY_SHORTCUT: &str = "LumaClip Studio.lnk";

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

/// The values in the user's Run key that start LumaClip with Windows. The one older versions
/// wrote counts too: an install replaces it with the current one, and treating it as "off"
/// would end autostart on that upgrade.
pub(crate) fn read_autostart() -> Vec<(&'static str, String)> {
    let Some(hkey) = open_key(RUN_KEY_PATH, KEY_READ) else { return Vec::new() };
    let found = [RUN_VALUE_NAME, LEGACY_RUN_VALUE_NAME]
        .into_iter()
        .filter_map(|name| Some((name, read_string(hkey, name)?)))
        .collect();
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    found
}

fn open_key(path: &str, access: REG_SAM_FLAGS) -> Option<HKEY> {
    let w_key = to_wide(path);
    let mut hkey = HKEY::default();
    unsafe {
        RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(w_key.as_ptr()), 0, access, &mut hkey)
            .is_ok()
            .then_some(hkey)
    }
}

fn read_string(hkey: HKEY, name: &str) -> Option<String> {
    let w_name = to_wide(name);
    let w_name = PCWSTR(w_name.as_ptr());
    let mut size = 0u32;
    unsafe {
        RegQueryValueExW(hkey, w_name, None, None, None, Some(&mut size)).ok().ok()?;
        let mut bytes = vec![0u8; size as usize];
        RegQueryValueExW(hkey, w_name, None, None, Some(bytes.as_mut_ptr()), Some(&mut size))
            .ok()
            .ok()?;
        let wide: Vec<u16> = bytes[..size as usize]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&c| c != 0)
            .collect();
        Some(String::from_utf16_lossy(&wide))
    }
}

/// The program that a command from the Run key starts.
pub(crate) fn program_in_command(command: &str) -> Option<PathBuf> {
    let command = command.trim();
    let program = match command.strip_prefix('"') {
        Some(rest) => rest.split('"').next()?,
        // Without quotes the path may still hold spaces, so it goes up to the ".exe".
        None => {
            let end = command.to_ascii_lowercase().find(".exe").map_or(command.len(), |i| i + 4);
            &command[..end]
        }
    };
    (!program.is_empty()).then(|| PathBuf::from(program))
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

fn display_icon_value(app_exe: &Path) -> String {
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

/// The file a shortcut starts, whether it still exists or not.
pub(crate) fn shortcut_target(lnk_path: &Path) -> Option<PathBuf> {
    if !lnk_path.is_file() {
        return None;
    }
    let _com = ComApartmentGuard::new().ok()?;
    unsafe {
        let shell_link: IShellLinkW =
            CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let file: IPersistFile = shell_link.cast().ok()?;
        let w_lnk = to_wide(&lnk_path.to_string_lossy());
        file.Load(PCWSTR(w_lnk.as_ptr()), STGM_READ).ok()?;
        let mut buf = [0u16; 1024];
        shell_link.GetPath(&mut buf, std::ptr::null_mut(), 0).ok()?;
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        (len > 0).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len])))
    }
}

/// Every shortcut that setup makes or has made. `true` for a name or a place that only earlier
/// versions used.
fn shortcut_files(user: &UserFolders) -> Vec<(PathBuf, bool)> {
    let mut files = Vec::new();
    for (i, desktop) in user.desktops.iter().enumerate() {
        files.push((desktop.join(APP_SHORTCUT), i > 0));
        files.push((desktop.join(LEGACY_SHORTCUT), true));
    }
    for (i, programs) in user.programs.iter().enumerate() {
        let dir = programs.join(APP_NAME);
        files.push((dir.join(APP_SHORTCUT), i > 0));
        files.push((dir.join(UNINSTALL_SHORTCUT), i > 0));
        files.push((dir.join(LEGACY_SHORTCUT), true));
    }
    files
}

/// Removes LumaClip's shortcuts that start something in `dir`. One that starts a LumaClip
/// somewhere else is not touched.
pub(crate) fn remove_shortcuts_into(dir: &Path, user: &UserFolders, only_outdated: bool) {
    for (lnk, outdated) in shortcut_files(user) {
        if (outdated || !only_outdated)
            && shortcut_target(&lnk).is_some_and(|target| is_path_inside_dir(&target, dir))
        {
            let _ = remove_file_if_exists(&lnk);
        }
    }
    for programs in &user.programs {
        let _ = fs::remove_dir(programs.join(APP_NAME)); // only goes when it is empty
    }
}

/// Makes the shortcuts that were asked for. False if one of them could not be made.
pub(crate) fn make_shortcuts(
    paths: &InstallPaths,
    user: &UserFolders,
    on_desktop: bool,
    in_start_menu: bool,
) -> bool {
    let make = |lnk: PathBuf, exe: &Path, args: &str, description: &str| {
        create_shortcut(&lnk, exe, args, &paths.install_dir, description, exe).is_ok()
    };
    let mut all_made = true;
    if let Some(desktop) = user.desktops.first().filter(|_| on_desktop) {
        all_made &= make(desktop.join(APP_SHORTCUT), &paths.app_exe, "", TAGLINE);
    }
    if let Some(programs) = user.programs.first().filter(|_| in_start_menu) {
        let dir = programs.join(APP_NAME);
        all_made &= make(dir.join(APP_SHORTCUT), &paths.app_exe, "", TAGLINE);
        all_made &= make(
            dir.join(UNINSTALL_SHORTCUT),
            &paths.uninstaller_exe,
            "--uninstall",
            "Uninstall LumaClip",
        );
    }
    all_made
}

fn reg_set_sz(hkey: HKEY, name: &str, value: &str) -> Result<()> {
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

fn reg_set_dword(hkey: HKEY, name: &str, value: u32) -> Result<()> {
    let w_name = to_wide(name);
    let bytes = value.to_le_bytes();
    unsafe {
        RegSetValueExW(hkey, PCWSTR(w_name.as_ptr()), 0, REG_DWORD, Some(&bytes))
            .ok()
            .with_context(|| format!("Failed to set registry DWORD '{name}'"))
    }
}

fn reg_delete_value_if_present(hkey: HKEY, name: &str) -> Result<()> {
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

/// Lets `app_exe` start with Windows; `None` removes LumaClip from what does.
pub(crate) fn set_autostart_registry(app_exe: Option<&Path>) -> Result<()> {
    let Some(app_exe) = app_exe else {
        remove_autostart(RUN_VALUE_NAME)?;
        return remove_autostart(LEGACY_RUN_VALUE_NAME);
    };
    let w_key = to_wide(RUN_KEY_PATH);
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
        .context("Failed to open HKCU Run registry key")?;
        let _ = reg_delete_value_if_present(hkey, LEGACY_RUN_VALUE_NAME);
        let res = reg_set_sz(hkey, RUN_VALUE_NAME, &autostart_command_line(app_exe));
        let _ = RegCloseKey(hkey);
        res
    }
}

pub(crate) fn remove_autostart(name: &str) -> Result<()> {
    let Some(hkey) = open_key(RUN_KEY_PATH, KEY_WRITE) else { return Ok(()) };
    let res = reg_delete_value_if_present(hkey, name);
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    res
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
    let hkey = open_key(UNINSTALL_KEY_PATH, KEY_READ)?;
    let location = read_string(hkey, "InstallLocation");
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    registered_folder(&location?)
}

/// The folder that an entry in Settings > Apps means. Up to 1.2.1 setup wrote `D:LumaClip` into
/// it when the user had typed `D:`.
pub(crate) fn registered_folder(location: &str) -> Option<PathBuf> {
    let location = location.trim();
    (!location.is_empty())
        .then(|| std::path::absolute(location).unwrap_or_else(|_| PathBuf::from(location)))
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
