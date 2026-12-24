//! Installing and updating.

use crate::bundle::{extract_bundle_entry, parse_appended_bundle, write_uninstaller_stub};
use crate::folders::{
    normalize_install_dir, remove_file_if_exists, remove_file_with_retry, remove_installed_dlls,
    InstallPaths,
};
use crate::registration::{
    build_uninstall_entry, create_shortcut, remove_legacy_shortcuts, set_autostart_registry,
    write_uninstall_registry,
};
use crate::running::stop_running_lumaclip_processes;
use crate::window::validate_embedded_payloads;
use crate::*;
use std::fs;
use std::process::Command;

#[derive(Debug, Clone)]
pub(crate) struct InstallConfig {
    pub install_dir: PathBuf,
    pub create_desktop_shortcut: bool,
    pub create_start_menu_shortcuts: bool,
    pub autostart_app: bool,
    pub launch_app: bool,
    pub portable_test: bool,
}

pub(crate) fn perform_install<F>(cfg: &InstallConfig, mut on_progress: F) -> Result<InstallPaths>
where
    F: FnMut(u32, &str),
{
    validate_embedded_payloads()?;
    if cfg.install_dir.as_os_str().is_empty() {
        bail!("Install directory cannot be empty");
    }

    let paths = InstallPaths::resolve(normalize_install_dir(&cfg.install_dir));

    // Read the embedded release before touching anything: a damaged download used to stop
    // the running app and delete the existing FFmpeg and DLLs first, and only then fail.
    let current_exe = std::env::current_exe().context("Failed to locate current installer exe")?;
    let bundle = parse_appended_bundle(&current_exe)?;

    on_progress(10, "Stopping running LumaClip processes...");
    stop_running_lumaclip_processes(|waiting_for| on_progress(10, waiting_for))?;

    on_progress(25, "Creating installation directory...");
    fs::create_dir_all(&paths.install_dir)
        .with_context(|| format!("Failed to create {}", paths.install_dir.display()))?;

    on_progress(40, "Cleaning up previous binaries & DLLs...");
    remove_file_with_retry(&paths.install_dir.join(LEGACY_DAEMON_EXE_NAME))?;
    remove_file_with_retry(&paths.install_dir.join(LEGACY_STUDIO_EXE_NAME))?;
    remove_file_with_retry(&paths.ffmpeg_exe)?;
    remove_file_with_retry(&paths.ffprobe_exe)?;
    remove_installed_dlls(&paths.install_dir)?;

    let mut installed_payload_bytes = bundle.zip_offset;
    let total_entries = bundle.entries.len().max(1);
    for (idx, entry) in bundle.entries.iter().enumerate() {
        let pct = 45 + ((idx * 38) / total_entries) as u32;
        on_progress(pct, &format!("Installing {}...", entry.name));
        let dest_path = paths.install_dir.join(&entry.name);
        extract_bundle_entry(&current_exe, bundle.zip_offset, entry, &dest_path)?;
        installed_payload_bytes = installed_payload_bytes.saturating_add(entry.uncomp_size);
    }

    on_progress(86, "Installing uninstaller...");
    write_uninstaller_stub(&current_exe, bundle.zip_offset, &paths.uninstaller_exe)?;

    on_progress(90, "Creating shortcuts & Windows integration...");
    let mut shortcut_failed = false;
    let mut autostart_failed = false;
    if !cfg.portable_test {
        // Registry first: once the files are in place the app must have its Add/Remove
        // Programs entry, whatever happens to the (optional) shortcuts below.
        let entry = build_uninstall_entry(&paths, installed_payload_bytes);
        write_uninstall_registry(&entry)?;
        // Security software often blocks writes to the Run key. That must not abort an
        // install whose files are already in place.
        autostart_failed = set_autostart_registry(cfg.autostart_app, &paths.app_exe).is_err();

        remove_legacy_shortcuts(&paths);
        // Shortcuts that an earlier version put in the environment-variable locations.
        let old = InstallPaths::from_env_roots(paths.install_dir.clone());
        remove_legacy_shortcuts(&old);
        for (old_lnk, new_lnk) in [
            (&old.desktop_shortcut, &paths.desktop_shortcut),
            (&old.start_menu_app_shortcut, &paths.start_menu_app_shortcut),
            (&old.start_menu_uninstall_shortcut, &paths.start_menu_uninstall_shortcut),
        ] {
            if old_lnk != new_lnk {
                if let Some(lnk) = old_lnk {
                    let _ = remove_file_if_exists(lnk);
                }
            }
        }

        let description = "LumaClip — RTX 40+ AV1 10-bit HDR Recorder & Studio";
        if cfg.create_desktop_shortcut {
            if let Some(desktop_lnk) = &paths.desktop_shortcut {
                shortcut_failed |= create_shortcut(
                    desktop_lnk,
                    &paths.app_exe,
                    "",
                    &paths.install_dir,
                    description,
                    &paths.app_exe,
                )
                .is_err();
            }
        }

        if cfg.create_start_menu_shortcuts {
            if let Some(app_lnk) = &paths.start_menu_app_shortcut {
                shortcut_failed |= create_shortcut(
                    app_lnk,
                    &paths.app_exe,
                    "",
                    &paths.install_dir,
                    description,
                    &paths.app_exe,
                )
                .is_err();
            }
            if let Some(uninst_lnk) = &paths.start_menu_uninstall_shortcut {
                shortcut_failed |= create_shortcut(
                    uninst_lnk,
                    &paths.uninstaller_exe,
                    "--uninstall",
                    &paths.install_dir,
                    "Uninstall LumaClip",
                    &paths.uninstaller_exe,
                )
                .is_err();
            }
        }
    }

    if cfg.launch_app {
        on_progress(96, "Launching LumaClip...");
        Command::new(&paths.app_exe)
            .current_dir(&paths.install_dir)
            .spawn()
            .with_context(|| format!("Failed to launch {}", paths.app_exe.display()))?;
    }

    on_progress(
        100,
        match (shortcut_failed, autostart_failed) {
            (false, false) => "LumaClip installation complete.",
            (true, false) => "LumaClip is installed (a shortcut could not be created).",
            (false, true) => {
                "LumaClip is installed (start with Windows could not be changed; use Settings in the app)."
            }
            (true, true) => {
                "LumaClip is installed (a shortcut and start with Windows could not be set up)."
            }
        },
    );
    Ok(paths)
}
