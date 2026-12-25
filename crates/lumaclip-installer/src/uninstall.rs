//! Uninstalling.

use crate::computer::Computer;
use crate::files::{mend_interrupted_setup, own_files, remove_unpacked_files, SetAside};
use crate::folders::{is_path_inside_dir, paths_refer_same_file, system32_dir, UserFolders};
use crate::leftovers::remove_last_minutes;
use crate::make_way::{make_way, Front};
use crate::registration::{program_in_command, remove_shortcuts_into};
use crate::*;
use std::fs;
use std::os::windows::process::CommandExt;
use std::process::Command;
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

/// Removes the LumaClip in `install_dir`. `own_exe` is the program that does it: its own file
/// can only go once it has ended. Returns what the user should know.
///
/// What belongs to a LumaClip in another folder stays: its entry in Settings > Apps, start
/// with Windows, its shortcuts and the replay buffer it uses.
pub(crate) fn perform_uninstall(
    install_dir: &Path,
    own_exe: Option<&Path>,
    user: &UserFolders,
    computer: &dyn Computer,
    front: &mut dyn Front,
) -> Result<Vec<String>> {
    let registered = computer.registered_dir();
    let is_registered = registered.as_ref().is_some_and(|r| paths_refer_same_file(r, install_dir));

    let mut closed = None;
    let removed = remove_files(install_dir, own_exe, is_registered, user, computer, front, &mut closed);
    let Removed { all_gone, still_autostarts } = match removed {
        Ok(removed) => removed,
        Err(e) => {
            if let Some(app) = closed {
                let _ = computer.start(&app, &["--minimized"]);
            }
            return Err(e);
        }
    };

    front.progress(90, "Tidying up...");
    remove_unpacked_files(install_dir);
    let mut notes = Vec::new();
    if !all_gone {
        notes.push(format!(
            "Some files are still in use. You can delete this folder yourself after a restart: {}",
            install_dir.display()
        ));
    }
    if still_autostarts {
        notes.push(
            "\"Start with Windows\" could not be turned off. Security software may protect it. With LumaClip gone it does nothing.".into(),
        );
    }
    if is_registered || registered.is_none() {
        notes.extend(remove_last_minutes(user));
    }
    match own_exe.filter(|exe| is_path_inside_dir(exe, install_dir)) {
        Some(exe) => {
            let only_this_is_left = fs::read_dir(install_dir)
                .map(|mut entries| {
                    entries.all(|e| e.is_ok_and(|e| paths_refer_same_file(&e.path(), exe)))
                })
                .unwrap_or(false);
            computer.remove_when_free(exe, only_this_is_left.then_some(install_dir));
        }
        None => {
            let _ = fs::remove_dir(install_dir); // only goes when it is empty
        }
    }
    front.progress(100, "LumaClip is removed.");
    Ok(notes)
}

struct Removed {
    /// Otherwise some files are still in use.
    all_gone: bool,
    /// Windows still has an entry to start LumaClip with.
    still_autostarts: bool,
}

fn remove_files(
    install_dir: &Path,
    own_exe: Option<&Path>,
    is_registered: bool,
    user: &UserFolders,
    computer: &dyn Computer,
    front: &mut dyn Front,
    closed: &mut Option<PathBuf>,
) -> Result<Removed> {
    front.progress(10, "Closing LumaClip...");
    make_way(computer, &[install_dir.to_path_buf()], false, front, closed)?;

    front.progress(75, "Removing LumaClip...");
    mend_interrupted_setup(install_dir)?;
    let mut names = own_files(install_dir);
    names.retain(|name| {
        !own_exe.is_some_and(|exe| paths_refer_same_file(exe, &install_dir.join(name)))
    });
    // Files first. A file that cannot be moved away is found out here, and then LumaClip stays
    // as it is, with everything that belongs to it.
    let aside = SetAside::new(install_dir, &names)?;

    // Security software often protects these entries. An entry that stays starts nothing, so it
    // is no reason to keep the rest.
    let mut still_autostarts = false;
    for (name, command) in computer.autostart() {
        if program_in_command(&command).is_some_and(|exe| is_path_inside_dir(&exe, install_dir)) {
            still_autostarts |= computer.remove_autostart(name).is_err();
        }
    }
    remove_shortcuts_into(install_dir, user, false);
    // Last: as long as anything can fail there has to be an entry in Settings > Apps to try
    // again from.
    if is_registered {
        computer.unregister()?;
    }
    Ok(Removed { all_gone: aside.finish(), still_autostarts })
}

/// The environment variables the self-delete helper reads its targets from.
const SELF_DELETE_FILE_VAR: &str = "LUMACLIP_REMOVE";
const SELF_DELETE_FOLDER_VAR: &str = "LUMACLIP_REMOVE_DIR";
/// `ping.exe` in the system folder. It is what the helper waits with.
const PING_VAR: &str = "LUMACLIP_PING";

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
        "/V:ON /C for /L %i in (1,1,{tries}) do @(\"!{PING_VAR}!\" 127.0.0.1 -n 2 >nul & del /F /Q \"!{file}!\" 2>nul & if not exist \"!{file}!\" {when_gone})",
        file = SELF_DELETE_FILE_VAR
    )
}

/// The helper process for [`self_delete_command`], ready to be started. It runs from
/// %TEMP% so that its own working directory does not keep the install folder alive.
pub(crate) fn self_delete_helper(file: &Path, then_remove_folder: Option<&Path>, tries: u32) -> Command {
    // By their full paths: a program of the same name in the temp folder must not be started.
    let system32 = system32_dir().unwrap_or_else(|_| PathBuf::from(r"C:\Windows\System32"));
    let mut helper = Command::new(system32.join("cmd.exe"));
    helper
        .raw_arg(self_delete_command(then_remove_folder.is_some(), tries))
        .env(SELF_DELETE_FILE_VAR, file)
        .env(PING_VAR, system32.join("ping.exe"))
        .current_dir(std::env::temp_dir())
        .creation_flags(CREATE_NO_WINDOW.0);
    if let Some(folder) = then_remove_folder {
        helper.env(SELF_DELETE_FOLDER_VAR, folder);
    }
    helper
}
