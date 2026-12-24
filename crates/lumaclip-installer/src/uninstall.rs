//! Uninstalling.

use crate::bundle::BUNDLE_NOTICE_FILES;
use crate::folders::{
    is_path_inside_dir, paths_refer_same_file, remove_file_if_exists, remove_file_with_retry,
    remove_installed_dlls, InstallPaths,
};
use crate::registration::{
    delete_uninstall_registry, remove_legacy_shortcuts, set_autostart_registry,
};
use crate::running::stop_running_lumaclip_processes;
use crate::*;
use std::fs;
use std::os::windows::process::CommandExt;
use std::process::Command;
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

/// The environment variables the self-delete helper reads its targets from.
pub(crate) const SELF_DELETE_FILE_VAR: &str = "LUMACLIP_REMOVE";
pub(crate) const SELF_DELETE_FOLDER_VAR: &str = "LUMACLIP_REMOVE_DIR";

/// `cmd` arguments that try once a second, `tries` times, to delete the file named by
/// [`SELF_DELETE_FILE_VAR`]. Once it is gone the helper stops; with `then_remove_folder`
/// it first removes the folder named by [`SELF_DELETE_FOLDER_VAR`] if that is empty.
///
/// The targets are not part of the command text. `cmd` rewrites `%i` (the loop variable),
/// `%TEMP%` and the like inside it, quoted or not, so an install folder with such text in
/// its name was never removed: the helper looked for a path that does not exist, took
/// that for "gone" and stopped. A variable read with delayed expansion (`/V:ON`, `!NAME!`)
/// is put in as it is and not read again, whatever characters it holds.
///
/// The folder is removed only when empty (`rmdir` without `/S`). The helper used to run
/// `rmdir /S /Q` on the install folder every second for as long as the uninstaller's
/// window stayed open, which would have deleted a LumaClip installed again into the same
/// folder in that time.
pub(crate) fn self_delete_command(then_remove_folder: bool, tries: u32) -> String {
    let when_gone = if then_remove_folder {
        format!("(rmdir \"!{SELF_DELETE_FOLDER_VAR}!\" 2>nul & exit)")
    } else {
        "exit".to_string()
    };
    format!(
        "/V:ON /C for /L %i in (1,1,{tries}) do @(ping 127.0.0.1 -n 2 >nul & del /F /Q \"!{file}!\" 2>nul & if not exist \"!{file}!\" {when_gone})",
        file = SELF_DELETE_FILE_VAR
    )
}

/// The helper process for [`self_delete_command`], ready to be started. It runs from
/// %TEMP% so that its own working directory does not keep the install folder alive.
pub(crate) fn self_delete_helper(file: &Path, then_remove_folder: Option<&Path>, tries: u32) -> Command {
    let mut helper = Command::new("cmd");
    helper
        .raw_arg(self_delete_command(then_remove_folder.is_some(), tries))
        .env(SELF_DELETE_FILE_VAR, file)
        .current_dir(std::env::temp_dir())
        .creation_flags(CREATE_NO_WINDOW.0);
    if let Some(folder) = then_remove_folder {
        helper.env(SELF_DELETE_FOLDER_VAR, folder);
    }
    helper
}

pub(crate) fn perform_uninstall<F>(install_dir: &Path, mut on_progress: F) -> Result<()>
where
    F: FnMut(u32, &str),
{
    let paths = InstallPaths::resolve(install_dir.to_path_buf());

    on_progress(15, "Stopping running LumaClip processes...");
    stop_running_lumaclip_processes(|waiting_for| on_progress(15, waiting_for))?;

    on_progress(35, "Removing startup entry...");
    set_autostart_registry(false, &paths.app_exe)?;

    on_progress(55, "Removing Desktop & Start Menu shortcuts...");
    remove_legacy_shortcuts(&paths);
    // Also where earlier versions put them (environment-variable Desktop / Start Menu).
    let old = InstallPaths::from_env_roots(paths.install_dir.clone());
    remove_legacy_shortcuts(&old);
    for lnk in [
        &old.desktop_shortcut,
        &old.start_menu_app_shortcut,
        &old.start_menu_uninstall_shortcut,
    ]
    .into_iter()
    .flatten()
    {
        let _ = remove_file_if_exists(lnk);
    }
    if let Some(sm_dir) = &old.start_menu_dir {
        let _ = fs::remove_dir(sm_dir);
    }
    if let Some(desktop_lnk) = &paths.desktop_shortcut {
        let _ = remove_file_if_exists(desktop_lnk);
    }
    if let Some(app_lnk) = &paths.start_menu_app_shortcut {
        let _ = remove_file_if_exists(app_lnk);
    }
    if let Some(uninst_lnk) = &paths.start_menu_uninstall_shortcut {
        let _ = remove_file_if_exists(uninst_lnk);
    }
    if let Some(sm_dir) = &paths.start_menu_dir {
        let _ = fs::remove_dir(sm_dir);
    }

    on_progress(78, "Removing installed binaries & shared DLLs...");
    remove_file_with_retry(&paths.app_exe)?;
    remove_file_with_retry(&paths.ffmpeg_exe)?;
    remove_file_with_retry(&paths.ffprobe_exe)?;
    remove_installed_dlls(&paths.install_dir)?;
    for notice in BUNDLE_NOTICE_FILES {
        remove_file_with_retry(&paths.install_dir.join(notice))?;
    }
    remove_file_with_retry(&paths.install_dir.join(LEGACY_STUDIO_EXE_NAME))?;
    remove_file_with_retry(&paths.install_dir.join(LEGACY_DAEMON_EXE_NAME))?;

    // Only now: had this been removed first, a locked file above would leave an installed
    // app with no entry in Settings > Apps to uninstall it from.
    delete_uninstall_registry()?;

    let current_exe = std::env::current_exe().ok();
    let running_from_install_dir = current_exe
        .as_ref()
        .map(|exe| is_path_inside_dir(exe, &paths.install_dir))
        .unwrap_or(false);

    if let Some(ref exe) = current_exe {
        if !paths_refer_same_file(exe, &paths.uninstaller_exe) {
            let _ = remove_file_with_retry(&paths.uninstaller_exe);
        }
    } else {
        let _ = remove_file_with_retry(&paths.uninstaller_exe);
    }

    on_progress(92, "Finalizing cleanup...");
    if running_from_install_dir {
        if let Some(self_exe) = current_exe {
            // Check whether only `self_exe` remains inside `install_dir`.
            let only_self_remains = fs::read_dir(&paths.install_dir)
                .map(|entries| {
                    entries.filter_map(|e| e.ok()).all(|e| {
                        paths_refer_same_file(&e.path(), &self_exe)
                    })
                })
                .unwrap_or(false);

            // This program cannot delete itself while it runs, and in the GUI it keeps
            // running until the user clicks Finish. Retry once a second for ten minutes
            // instead of once after one second.
            const TRIES: u32 = 600;
            let folder = only_self_remains.then_some(paths.install_dir.as_path());
            let _ = self_delete_helper(&self_exe, folder, TRIES).spawn();
        }
    } else if paths.install_dir.exists() {
        let _ = fs::remove_dir(&paths.install_dir);
    }

    on_progress(100, "LumaClip has been uninstalled.");
    Ok(())
}
