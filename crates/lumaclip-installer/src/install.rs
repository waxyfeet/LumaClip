//! Installing and updating.

use crate::bundle::{extract_bundle_entry, parse_appended_bundle, write_uninstaller_stub, AppendedBundle};
use crate::computer::Computer;
use crate::files::{
    holds_lumaclip, installed_list_text, mend_interrupted_setup, own_files, remove_file_with_retry,
    NewFiles, SetAside, INSTALLED_LIST,
};
use crate::folders::{normalize_install_dir, paths_refer_same_file, InstallPaths, UserFolders};
use crate::make_way::{make_way, Front};
use crate::registration::{build_uninstall_entry, make_shortcuts, remove_shortcuts_into};
use crate::*;
use std::fs;
use std::io::Write;

#[derive(Debug, Clone)]
pub(crate) struct InstallConfig {
    pub(crate) install_dir: PathBuf,
    pub(crate) create_desktop_shortcut: bool,
    pub(crate) create_start_menu_shortcuts: bool,
    pub(crate) autostart_app: bool,
    pub(crate) launch_app: bool,
    pub(crate) portable_test: bool,
}

/// Installs the files that `setup_exe` carries. Returns what did not work out but does not
/// keep LumaClip from working, for the user to read.
///
/// Until the new files are in place and registered, every failure leaves the LumaClip that
/// was there as it was, running again if it was closed for this.
pub(crate) fn perform_install(
    cfg: &InstallConfig,
    setup_exe: &Path,
    user: &UserFolders,
    computer: &dyn Computer,
    front: &mut dyn Front,
) -> Result<Vec<String>> {
    if cfg.install_dir.as_os_str().is_empty() {
        bail!("Please choose a folder for LumaClip");
    }
    let paths = InstallPaths::new(normalize_install_dir(&cfg.install_dir)?);
    // The user picked another folder than the one LumaClip is in now.
    let moved_from = computer.registered_dir().filter(|now| {
        !cfg.portable_test
            && holds_lumaclip(now)
            && !paths_refer_same_file(now, &paths.install_dir)
    });

    let mut closed = None;
    if let Err(e) = replace_files(cfg, setup_exe, &paths, &moved_from, computer, front, &mut closed)
    {
        if let Some(app) = closed {
            let _ = computer.start(&app, &["--minimized"]);
        }
        return Err(e);
    }

    let mut notes = Vec::new();
    if let Some(old_dir) = &moved_from {
        if !remove_old_copy(old_dir) {
            notes.push(format!("Some files of the old LumaClip are still in {}.", old_dir.display()));
        }
    }
    if !cfg.portable_test {
        front.progress(92, "Setting up shortcuts...");
        // Security software often blocks writes to the Run key. That must not fail an install
        // whose files are already in place.
        if computer.set_autostart(cfg.autostart_app.then_some(paths.app_exe.as_path())).is_err() {
            notes.push(
                "\"Start with Windows\" could not be changed. You can do that in LumaClip's settings.".into(),
            );
        }
        remove_shortcuts_into(&paths.install_dir, user, true);
        if let Some(old_dir) = &moved_from {
            remove_shortcuts_into(old_dir, user, false);
        }
        if !make_shortcuts(&paths, user, cfg.create_desktop_shortcut, cfg.create_start_menu_shortcuts) {
            notes.push("A shortcut could not be made.".into());
        }
    }
    if cfg.launch_app {
        front.progress(96, "Starting LumaClip...");
        if computer.start(&paths.app_exe, &[]).is_err() {
            notes.push(format!(
                "LumaClip could not be started. Your security software may have stopped it. It is in {}.",
                paths.install_dir.display()
            ));
        }
    }
    front.progress(100, "LumaClip is installed.");
    Ok(notes)
}

fn replace_files(
    cfg: &InstallConfig,
    setup_exe: &Path,
    paths: &InstallPaths,
    moved_from: &Option<PathBuf>,
    computer: &dyn Computer,
    front: &mut dyn Front,
    closed: &mut Option<PathBuf>,
) -> Result<()> {
    // Everything that can go wrong with the download, the folder or the space on the drive
    // goes wrong here, while LumaClip is still running and nothing has been touched.
    front.progress(2, "Preparing...");
    let bundle = parse_appended_bundle(setup_exe).map_err(|_| anyhow!(DAMAGED_DOWNLOAD))?;
    let new = NewFiles::prepare(&paths.install_dir)?;
    let size = unpack(setup_exe, &bundle, &new, front)?;

    let mut folders = vec![paths.install_dir.clone()];
    folders.extend(moved_from.clone());
    make_way(computer, &folders, !cfg.portable_test, front, closed)?;

    front.progress(80, "Putting the new files in place...");
    front.swapping(true);
    let swapped = swap_files(cfg, paths, &new, size, computer);
    front.swapping(false);
    swapped
}

/// Every failure in here puts the old files back.
fn swap_files(
    cfg: &InstallConfig,
    paths: &InstallPaths,
    new: &NewFiles,
    size: u64,
    computer: &dyn Computer,
) -> Result<()> {
    mend_interrupted_setup(&paths.install_dir)?;
    let mut old = own_files(&paths.install_dir);
    for name in new.names() {
        let there = paths.install_dir.join(&name).is_file();
        if there && !old.iter().any(|o| o.eq_ignore_ascii_case(&name)) {
            old.push(name);
        }
    }
    let mut aside = SetAside::new(&paths.install_dir, &old)?;
    aside.bring_in(new)?;
    // Part of this step: without the entry in Settings > Apps nobody could remove LumaClip.
    if !cfg.portable_test {
        computer.register(&build_uninstall_entry(paths, size))?;
    }
    // Only now, with every new file on the drive and in its place, are the old ones deleted.
    aside.finish();
    Ok(())
}

/// Unpacks everything that goes in the install folder, all the way onto the drive, and returns
/// its size.
fn unpack(
    setup_exe: &Path,
    bundle: &AppendedBundle,
    new: &NewFiles,
    front: &mut dyn Front,
) -> Result<u64> {
    let mut size = 0u64;
    for (i, entry) in bundle.entries.iter().enumerate() {
        front.progress(5 + (i * 60 / bundle.entries.len()) as u32, &format!("Unpacking {}...", entry.name));
        extract_bundle_entry(setup_exe, bundle.zip_offset, entry, &new.dir().join(&entry.name))
            .map_err(|e| {
                if is_from_windows(&e) {
                    e.context(format!("{} could not be unpacked", entry.name))
                } else {
                    anyhow!(DAMAGED_DOWNLOAD)
                }
            })?;
        size += entry.uncomp_size;
    }
    let uninstaller = new.dir().join(UNINSTALLER_EXE_NAME);
    // A signed setup brings its uninstaller with it, since a part of itself has no signature.
    if !uninstaller.exists() {
        write_uninstaller_stub(setup_exe, bundle.zip_offset, &uninstaller)?;
        size += bundle.zip_offset;
    }
    let mut names = new.names();
    names.push(INSTALLED_LIST.into());
    names.sort_by_key(|name| name.to_ascii_lowercase());
    fs::File::create(new.dir().join(INSTALLED_LIST))
        .and_then(|mut list| {
            list.write_all(installed_list_text(&names).as_bytes())?;
            list.sync_all()
        })
        .context("The list of installed files could not be written")?;
    Ok(size)
}

/// Whether an error is one of Windows (no space, no access). Anything else that goes wrong while
/// unpacking is wrong with the download.
fn is_from_windows(error: &anyhow::Error) -> bool {
    error
        .chain()
        .filter_map(|cause| cause.downcast_ref::<std::io::Error>())
        .any(|cause| cause.raw_os_error().is_some())
}

/// Removes LumaClip's files from the folder it was in before. False if some are left.
fn remove_old_copy(dir: &Path) -> bool {
    let mended = mend_interrupted_setup(dir).is_ok();
    let removed = own_files(dir).iter().all(|name| remove_file_with_retry(&dir.join(name)).is_ok());
    let _ = fs::remove_dir(dir); // only goes when it is empty
    mended && removed
}
