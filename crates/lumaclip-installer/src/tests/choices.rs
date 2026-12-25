//! What setup is asked to do and which folder it goes for.

use super::*;
use crate::folders::{
    default_install_dir_from, install_dir_from_text, is_path_inside_dir, normalize_install_dir,
    InstallPaths,
};
use crate::registration::{
    build_uninstall_entry, program_in_command, quiet_uninstall_command_line, registered_folder,
    uninstall_command_line,
};

#[test]
fn an_update_goes_where_lumaclip_is() {
    let dir = TestDir::new("where");
    let usual = dir.join("usual");
    let there = dir.join("there");
    write(there.join(APP_EXE_NAME), "x");
    let gone = dir.join("gone");
    let asked = dir.join("asked");

    let choose = |asked: Option<&PathBuf>, registered: Option<&PathBuf>| {
        choose_install_dir(asked.cloned(), registered.cloned(), usual.clone())
    };
    assert_eq!(choose(None, None), usual, "a first install");
    assert_eq!(choose(None, Some(&there)), there, "an update");
    assert_eq!(choose(Some(&asked), Some(&there)), asked, "--dir");
    assert_eq!(choose(None, Some(&gone)), usual, "there is no LumaClip there any more");

    // A LumaClip from before it was one program counts as well.
    let old = dir.join("old");
    write(old.join(LEGACY_STUDIO_EXE_NAME), "x");
    assert_eq!(choose(None, Some(&old)), old);
}

#[test]
fn the_window_and_a_silent_run_start_from_the_same_plan() {
    let dir = TestDir::new("plan");
    let (there, usual) = (dir.join("there"), dir.join("usual"));
    write(there.join(APP_EXE_NAME), "x");

    let first = plan_install(&CliOptions::default(), None, false, usual.clone());
    assert_eq!(first.install_dir, usual);
    assert!(!first.autostart_app, "nobody asked for it to start with Windows");
    assert!(first.launch_app && first.create_desktop_shortcut && first.create_start_menu_shortcuts);

    let update = plan_install(&CliOptions::default(), Some(there.clone()), true, usual.clone());
    assert_eq!(update.install_dir, there);
    assert!(update.autostart_app, "an update keeps what is set");

    let bare = CliOptions { no_launch: true, no_shortcuts: true, ..Default::default() };
    let bare = plan_install(&bare, None, false, usual);
    assert!(!bare.launch_app && !bare.create_desktop_shortcut && !bare.create_start_menu_shortcuts);
}

#[test]
fn starting_with_windows_is_off_at_first_and_then_kept() {
    // First install. A value without an install is a leftover.
    assert!(!autostart_choice(None, false, false));
    assert!(!autostart_choice(None, false, true));
    // An update.
    assert!(autostart_choice(None, true, true));
    assert!(!autostart_choice(None, true, false));
    // The switches win.
    assert!(autostart_choice(Some(true), false, false));
    assert!(!autostart_choice(Some(false), true, true));
}

#[test]
fn the_uninstaller_goes_for_a_folder_with_lumaclip_in_it() {
    let dir = TestDir::new("which");
    let with = |name: &str| {
        write(dir.join(name).join(APP_EXE_NAME), "x");
        Some(dir.join(name))
    };
    let (own, registered) = (with("own"), with("registered"));
    let usual = dir.join("usual");
    let tools = Some(dir.join("tools")); // the uninstaller was copied there
    let choose = |asked: &Option<PathBuf>, own: &Option<PathBuf>, registered: &Option<PathBuf>| {
        choose_uninstall_dir(asked.clone(), own.clone(), registered.clone(), usual.clone())
    };

    assert_eq!(choose(&None, &own, &registered), own);
    assert_eq!(choose(&None, &tools, &registered), registered);
    assert_eq!(choose(&None, &tools, &None), None, "nothing to remove");
    assert_eq!(choose(&tools, &own, &registered), None, "--dir without a LumaClip in it");
    assert_eq!(choose(&own, &None, &registered), own);

    // The files are gone, the entry in Settings > Apps is not: it can still be removed.
    let gone = Some(dir.join("gone"));
    assert_eq!(choose(&None, &None, &gone), gone);
    assert_eq!(choose(&gone, &None, &gone), gone);

    let usual = with("usual");
    assert_eq!(choose(&None, &tools, &None), usual);
}

#[test]
fn lumaclip_gets_a_folder_of_its_own() {
    let dir = TestDir::new("own_folder");
    // A folder that holds other things gets a LumaClip subfolder.
    let games = dir.join("Games");
    write(games.join("other.dll"), "x");
    let used = |typed: &Path| normalize_install_dir(typed).unwrap();
    assert_eq!(used(&games), games.join("LumaClip"));

    // An empty folder, a new folder, a folder named LumaClip and a previous install are
    // used as they are.
    let empty = dir.join("Empty");
    fs::create_dir_all(&empty).unwrap();
    assert_eq!(used(&empty), empty);
    assert_eq!(used(&dir.join("New")), dir.join("New"));
    let named = dir.join("LumaClip");
    fs::create_dir_all(named.join("LumaClip")).unwrap(); // app data lives in here
    assert_eq!(used(&named), named);
    let previous = dir.join("Apps");
    write(previous.join(APP_EXE_NAME), "x");
    assert_eq!(used(&previous), previous);
    // An install from before the rename is upgraded in place, not nested.
    let legacy = dir.join("OldApps");
    write(legacy.join(LEGACY_STUDIO_EXE_NAME), "x");
    assert_eq!(used(&legacy), legacy);
}

/// Without its drive it would be a folder below the one that setup was started from.
#[test]
fn a_folder_is_taken_only_with_its_drive() {
    for (typed, meant) in [
        ("Z:", r"Z:\"), // to Windows it is the folder that a program used there last
        (r"Z:\Games", r"Z:\Games"),
        ("Z:/Games/../LumaClip", r"Z:\LumaClip"),
        (r"\\server\share\LumaClip", r"\\server\share\LumaClip"),
    ] {
        assert_eq!(whole_path(Path::new(typed)).unwrap(), PathBuf::from(meant), "{typed}");
    }
    // A drive is never LumaClip's own, not even an empty one.
    assert_eq!(normalize_install_dir(Path::new("Z:")).unwrap(), PathBuf::from(r"Z:\LumaClip"));

    for typed in ["LumaClip", "Z:LumaClip", r"\LumaClip", r"..\LumaClip", ".", r"%LOCALAPPDATA%\LumaClip"] {
        let error = normalize_install_dir(Path::new(typed)).unwrap_err().to_string();
        assert!(error.contains(&format!("\"{typed}\"")) && error.contains("with its drive"), "{error}");
        assert!(parse_cli_args(["LumaClipSetup.exe", "--dir", typed]).is_err());
        assert!(parse_cli_args(["LumaClipSetup.exe".into(), format!("--dir={typed}")]).is_err());
    }
    let drive = parse_cli_args(["LumaClipSetup.exe", "--dir", "Z:"]).unwrap();
    assert_eq!(drive.install_dir, Some(PathBuf::from(r"Z:\")));
}

/// Version 1.2.1 noted the folder as it was typed. An update has to find that LumaClip.
#[test]
fn a_folder_noted_without_its_backslash_is_found_again() {
    assert_eq!(registered_folder("Z:LumaClip"), Some(PathBuf::from(r"Z:\LumaClip")));
    assert_eq!(registered_folder(r"Z:\Apps\LumaClip"), Some(PathBuf::from(r"Z:\Apps\LumaClip")));
    assert_eq!(registered_folder("  "), None);
}

#[test]
fn a_pasted_folder_is_read_without_its_quotes() {
    assert_eq!(install_dir_from_text("  \"D:\\My Games\"  "), PathBuf::from(r"D:\My Games"));
    assert_eq!(install_dir_from_text(r"D:\LumaClip"), PathBuf::from(r"D:\LumaClip"));
    assert_eq!(install_dir_from_text("  \"\" "), PathBuf::new());
    assert_eq!(install_dir_from_text(""), PathBuf::new());
}

#[test]
fn the_uninstaller_never_opens_as_an_installer() {
    // Double-clicked in the install folder, or copied elsewhere under its own name.
    assert!(forced_uninstall_mode("LumaClipUninstaller.exe", false, true, false));
    assert!(forced_uninstall_mode("lumaclipuninstaller.EXE", false, false, false));
    // A payload-less copy under another name, inside the install folder.
    assert!(forced_uninstall_mode("copy.exe", false, true, false));
}

#[test]
fn a_damaged_installer_never_turns_into_an_uninstaller() {
    // Truncated download run from Downloads while LumaClip is installed: it must reach
    // the installer's "damaged" error, not remove the installation.
    assert!(!forced_uninstall_mode("LumaClipSetup.exe", false, false, false));
    assert!(!forced_uninstall_mode("Setup (1).exe", false, false, false));
    // Never in silent mode, whatever the name or place.
    assert!(!forced_uninstall_mode("LumaClipUninstaller.exe", false, true, true));
    assert!(!forced_uninstall_mode("LumaClipSetup.exe", false, true, true));
    // An intact installer is an installer, even if someone renamed it.
    assert!(!forced_uninstall_mode("LumaClipSetup.exe", true, true, false));
    assert!(!forced_uninstall_mode("LumaClipUninstaller.exe", true, true, false));
}

#[test]
fn the_switches_are_understood() {
    let opts = parse_cli_args([
        "LumaClipSetup.exe",
        "/S",
        "--dir",
        r"D:\Apps\LumaClip",
        "--no-autostart",
        "--no-launch",
        "--portable-test",
    ])
    .unwrap();
    let expected = CliOptions {
        silent: true,
        install_dir: Some(PathBuf::from(r"D:\Apps\LumaClip")),
        autostart: Some(false),
        no_launch: true,
        portable_test: true,
        ..Default::default()
    };
    assert_eq!(opts, expected);

    let opts = parse_cli_args(["Setup.exe", "--autostart", "--no-shortcuts"]).unwrap();
    assert_eq!(opts, CliOptions { autostart: Some(true), no_shortcuts: true, ..Default::default() });

    let opts = parse_cli_args(["U.exe", "--uninstall", "--silent", r"--dir=C:\Custom\LumaClip"]).unwrap();
    assert!(opts.silent && opts.uninstall);
    assert_eq!(opts.install_dir, Some(PathBuf::from(r"C:\Custom\LumaClip")));

    assert!(parse_cli_args(["LumaClipSetup.exe", "/?"]).unwrap().help);
    let err = parse_cli_args(["LumaClipSetup.exe", "--dir"]).unwrap_err();
    assert!(err.to_string().contains("Missing path"));
    assert!(parse_cli_args(["LumaClipSetup.exe", "--unknown"]).is_err());
}

#[test]
fn every_switch_is_in_the_help_except_the_one_for_tests() {
    for switch in ["/S", "--silent", "--dir", "--autostart", "--no-autostart", "--no-launch", "--no-shortcuts", "--uninstall"] {
        assert!(USAGE.contains(switch), "{switch}");
    }
}

#[test]
fn the_usual_folder_is_in_the_users_own_program_data() {
    let local = Some(r"C:\Users\Tester\AppData\Local");
    let profile = Some(r"C:\Users\Tester");
    let expected = PathBuf::from(r"C:\Users\Tester\AppData\Local\LumaClip");
    assert_eq!(default_install_dir_from(local, profile), expected);
    assert_eq!(default_install_dir_from(None, profile), expected);
}

#[test]
fn install_paths_and_registry_strings_are_consistent() {
    let paths = InstallPaths::new(PathBuf::from(r"C:\Apps\LumaClip"));
    assert_eq!(paths.app_exe, PathBuf::from(r"C:\Apps\LumaClip\LumaClip.exe"));
    assert_eq!(paths.uninstaller_exe, PathBuf::from(r"C:\Apps\LumaClip\LumaClipUninstaller.exe"));

    assert_eq!(
        autostart_command_line(&paths.app_exe),
        r#""C:\Apps\LumaClip\LumaClip.exe" --minimized"#
    );
    assert_eq!(
        uninstall_command_line(&paths.uninstaller_exe),
        r#""C:\Apps\LumaClip\LumaClipUninstaller.exe" --uninstall"#
    );
    assert_eq!(
        quiet_uninstall_command_line(&paths.uninstaller_exe),
        r#""C:\Apps\LumaClip\LumaClipUninstaller.exe" --uninstall /S"#
    );

    let entry = build_uninstall_entry(&paths, 2_097_152);
    assert_eq!(entry.display_name, "LumaClip");
    // Taken from the crate version, so Settings > Apps shows the real release.
    assert_eq!(entry.display_version, env!("CARGO_PKG_VERSION"));
    assert_eq!(entry.publisher, "LumaClip");
    assert_eq!(entry.install_location, r"C:\Apps\LumaClip");
    assert_eq!(entry.display_icon, r"C:\Apps\LumaClip\LumaClip.exe,0");
    assert_eq!(entry.estimated_size_kb, 2048);
}

#[test]
fn the_program_in_a_start_command_is_found() {
    let expected = Some(PathBuf::from(r"C:\My Apps\LumaClip.exe"));
    let ours = autostart_command_line(expected.as_ref().unwrap());
    assert_eq!(program_in_command(&ours), expected);
    assert_eq!(program_in_command(r"C:\My Apps\LumaClip.exe --minimized"), expected);
    assert_eq!(program_in_command(r"C:\My Apps\LumaClip.EXE"), Some(PathBuf::from(r"C:\My Apps\LumaClip.EXE")));
    assert_eq!(program_in_command(""), None);
    assert_eq!(program_in_command("\"\" --minimized"), None);
}

#[test]
fn a_folder_with_a_similar_name_is_another_folder() {
    let exe = Path::new(r"C:\Apps\LumaClip\LumaClipUninstaller.exe");
    assert!(is_path_inside_dir(exe, Path::new(r"C:\Apps\LumaClip")));
    assert!(is_path_inside_dir(exe, Path::new(r"c:\apps\lumaclip\")));
    assert!(!is_path_inside_dir(exe, Path::new(r"C:\Apps\Luma")));
    assert!(!is_path_inside_dir(
        Path::new(r"C:\Apps\LumaClipOther\LumaClipUninstaller.exe"),
        Path::new(r"C:\Apps\LumaClip")
    ));
}

#[test]
fn an_earlier_place_for_shortcuts_is_only_added_when_it_is_another_one() {
    let mut folders = UserFolders {
        desktops: vec![PathBuf::from(r"C:\Users\T\OneDrive\Desktop")],
        programs: vec![PathBuf::from(r"C:\Users\T\Roaming\Microsoft\Windows\Start Menu\Programs")],
        ..Default::default()
    };
    folders.add_earlier_places(Some(Path::new(r"C:\Users\T")), Some(Path::new(r"C:\Users\T\Roaming")));
    assert_eq!(folders.desktops.len(), 2);
    assert_eq!(folders.desktops[1], PathBuf::from(r"C:\Users\T\Desktop"));
    assert_eq!(folders.programs.len(), 1);
}
