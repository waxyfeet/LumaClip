//! Uninstalling: what goes, what stays, and how the uninstaller removes itself.

use super::*;
use crate::leftovers::{buffer_dir_in_settings, BUFFER_BEGINS_WITH, BUFFER_FILE};
use crate::uninstall::{self_delete_command, self_delete_helper};

/// The replay buffer as the recorder leaves it.
fn put_buffer_in(dir: &Path) -> PathBuf {
    let mut content = BUFFER_BEGINS_WITH.to_vec();
    content.extend([7; 5000]);
    write(dir.join(BUFFER_FILE), content)
}

#[test]
fn only_what_setup_put_there_goes() {
    let mut world = World::new("remove");
    let dir = world.usual_dir();
    world.install(&dir).unwrap();
    // Everything that is the user's: files next to LumaClip, its settings, Library and clips.
    let kept: Vec<PathBuf> = FOREIGN_FILES
        .iter()
        .map(|name| dir.join(name))
        .chain([
            dir.join(r"LumaClip\data\lumaclip.db"),
            dir.join(r"LumaClip\cache\thumb.jpg"),
            world.dir.join(r"Roaming\LumaClip\LumaClip\config\config.toml"),
            world.dir.join(r"Videos\LumaClip\Clips\win.mp4"),
            world.dir.join(r"Desktop\Game.lnk"),
        ])
        .map(|path| write(path, "the user's"))
        .collect();
    world.computer.set_autostart(Some(&dir.join(APP_EXE_NAME))).unwrap();
    let running = world.computer.run_lumaclip(&dir);
    world.computer.done.borrow_mut().clear();

    assert_eq!(world.uninstall(&dir).unwrap(), Vec::<String>::new());
    for path in &kept {
        assert_eq!(fs::read(path).unwrap(), b"the user's", "{}", path.display());
    }
    let own_exe = dir.join(UNINSTALLER_EXE_NAME);
    let mut left: Vec<String> = names_in(&dir);
    left.retain(|name| !name.ends_with('\\') && !kept.contains(&dir.join(name)));
    assert_eq!(left, ["LumaClipUninstaller.exe"], "it is running and removes itself later");
    assert_eq!(names_in(&world.dir.join("Desktop")), ["Game.lnk"]);
    assert!(!world.dir.join(r"Programs\LumaClip").exists());
    assert_eq!(world.computer.registered_dir(), None);
    assert!(world.computer.autostart().is_empty());
    let later = format!("later removes {} and nothing else", own_exe.display());
    assert_eq!(world.computer.done(), [format!("asked {running}"), later]);
}

#[test]
fn a_folder_with_nothing_else_in_it_goes_too() {
    let mut world = World::new("remove_folder");
    let dir = world.dir.join("LumaClip");
    world.install(&dir).unwrap();
    world.uninstall(&dir).unwrap();
    let later = format!("later removes {} and {}", dir.join(UNINSTALLER_EXE_NAME).display(), dir.display());
    assert_eq!(world.computer.done().last(), Some(&later));

    // Run from another place, for example by setup itself, nothing is in the way.
    world.install(&dir).unwrap();
    perform_uninstall(&dir, None, &world.folders, &world.computer, &mut world.front).unwrap();
    assert!(!dir.exists());
}

/// Two copies on one PC: an older setup made a second one in the usual folder.
#[test]
fn removing_an_old_copy_leaves_the_lumaclip_in_use_alone() {
    let mut world = World::new("old_copy");
    let installed = world.dir.join("Installed");
    world.install(&installed).unwrap();
    world.computer.set_autostart(Some(&installed.join(APP_EXE_NAME))).unwrap();
    let buffer = put_buffer_in(&world.dir.join(r"Local\LumaClip\LumaClip\cache"));
    let autostart = world.computer.autostart();
    let old = world.dir.join("Old");
    world.put_old_lumaclip_in(&old);

    world.uninstall(&old).unwrap();
    assert!(!old.join(APP_EXE_NAME).exists());
    assert_is_new_lumaclip(&installed);
    assert!(world.desktop_shortcut().exists());
    assert!(world.dir.join(r"Programs\LumaClip\Uninstall LumaClip.lnk").exists());
    assert_eq!(world.computer.registered_dir(), Some(installed));
    assert_eq!(world.computer.autostart(), autostart);
    assert!(buffer.exists(), "the other LumaClip is using it");
}

#[test]
fn an_uninstall_that_fails_leaves_everything_as_it_was() {
    let mut world = World::new("remove_fails");
    let dir = world.dir.join("LumaClip");
    world.install(&dir).unwrap();
    world.computer.set_autostart(Some(&dir.join(APP_EXE_NAME))).unwrap();
    world.computer.run_lumaclip(&dir);
    let buffer = put_buffer_in(&world.dir.join(r"Local\LumaClip\LumaClip\cache"));
    let before = files_below(&world.dir.0);

    let held = hold_open(&dir.join("ffmpeg.exe"));
    let error = world.uninstall(&dir).unwrap_err().to_string();
    assert!(error.contains("ffmpeg.exe is in use"), "{error}");
    drop(held);
    assert_eq!(files_below(&world.dir.0), before);
    assert!(buffer.exists());
    assert_eq!(world.computer.registered_dir(), Some(dir.clone()));
    assert_eq!(world.computer.autostart().len(), 1);
    let restarted = format!("started {} --minimized", dir.join(APP_EXE_NAME).display());
    assert_eq!(world.computer.done().last(), Some(&restarted));
}

#[test]
fn an_export_stops_an_uninstall_before_anything_is_gone() {
    let mut world = World::new("remove_export");
    let dir = world.dir.join("LumaClip");
    world.install(&dir).unwrap();
    let before = files_below(&dir);
    world.computer.run_export(&dir, Duration::from_secs(9999));
    world.front.answers = Some((Duration::from_secs(1), Answer::Cancel));
    world.uninstall(&dir).unwrap_err();
    assert_eq!(files_below(&dir), before);
    assert_eq!(world.computer.registered_dir(), Some(dir));
}

#[test]
fn the_last_minutes_of_picture_and_microphone_go_with_lumaclip() {
    let mut world = World::new("buffer");
    let dir = world.usual_dir();
    let chosen = world.dir.join("Fast drive");
    let settings = world.dir.join(r"Roaming\LumaClip\LumaClip\config\config.toml");
    let cache = world.dir.join(r"Local\LumaClip\LumaClip\cache");
    let settings_text = format!("start_with_windows = true\n[buffer]\nring_dir = '{}'\n", chosen.display());

    // Where it is without a choice, and where the settings say it is.
    world.install(&dir).unwrap();
    let default_buffer = put_buffer_in(&cache);
    let film = write(cache.join(r"proof\1.mp4"), "the last 10 seconds");
    let picture = write(cache.join(r"thumbnails\1.jpg"), "a clip's picture");
    write(settings.clone(), &settings_text);
    let chosen_buffer = put_buffer_in(&chosen);
    let other = write(chosen.join("ring.txt"), "x");
    assert_eq!(world.uninstall(&dir).unwrap(), Vec::<String>::new());
    assert!(!default_buffer.exists() && !chosen_buffer.exists() && !film.exists());
    assert!(picture.exists() && other.exists() && settings.exists());

    // Something else under that name is not LumaClip's.
    world.install(&dir).unwrap();
    write(chosen_buffer.clone(), "The Fellowship of the Ring");
    world.uninstall(&dir).unwrap();
    assert!(chosen_buffer.exists());
}

#[test]
fn what_cannot_be_deleted_or_was_not_saved_is_named() {
    let mut world = World::new("buffer_notes");
    let dir = world.usual_dir();
    let cache = world.dir.join(r"Local\LumaClip\LumaClip\cache");
    let settings = world.dir.join(r"Roaming\LumaClip\LumaClip\config\config.toml");
    let free_letter = (b'D'..=b'Z')
        .map(|letter| format!("{}:\\", letter as char))
        .find(|drive| !Path::new(drive).exists());

    world.install(&dir).unwrap();
    let recording = write(cache.join(r"unsaved-recordings\manual_1.luma"), "a recording");
    let buffer = put_buffer_in(&cache);
    let held = hold_open(&buffer);
    let missing = free_letter.map(|drive| format!("{drive}Buffer"));
    if let Some(folder) = &missing {
        write(settings, format!("[buffer]\nring_dir = '{folder}'\n"));
    }
    let notes = world.uninstall(&dir).unwrap();
    drop(held);

    let named = |path: &Path| notes.iter().any(|note| note.contains(&*path.to_string_lossy()));
    assert!(named(&buffer), "{notes:?}");
    assert!(named(&cache), "{notes:?}");
    assert!(recording.exists());
    if let Some(folder) = missing {
        assert!(notes.iter().any(|n| n.contains("not connected") && n.contains(&folder)), "{notes:?}");
    }
}

#[test]
fn the_buffers_folder_is_read_from_the_settings() {
    let read = buffer_dir_in_settings;
    assert_eq!(read("[buffer]\nring_dir = 'D:\\Fast'"), Some(PathBuf::from(r"D:\Fast")));
    assert_eq!(read("[buffer]\nring_dir = \"D:\\\\Fast\""), Some(PathBuf::from(r"D:\Fast")));
    assert_eq!(read("[buffer]\nduration = 60"), None);
    assert_eq!(read("[buffer]\nring_dir = ''"), None);
    assert_eq!(read("ring_dir = 'D:\\Fast'"), None);
    assert_eq!(read("not = [toml"), None);
}

/// The names are written down here a second time, since setup does not contain the recorder.
#[test]
fn the_recorder_still_uses_the_names_that_the_uninstaller_looks_for() {
    fn sources(folder: &Path, text: &mut String) {
        for entry in fs::read_dir(folder).unwrap().flatten() {
            if entry.path().is_dir() {
                sources(&entry.path(), text);
            } else if entry.path().extension().is_some_and(|e| e == "rs") {
                text.push_str(&fs::read_to_string(entry.path()).unwrap());
            }
        }
    }
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let magic = format!("b\"{}\"", String::from_utf8_lossy(BUFFER_BEGINS_WITH));
    let buffer_file = format!("\"{BUFFER_FILE}\"");
    for (name, texts) in [
        ("lumaclip-buffer", vec![magic.as_str()]),
        ("lumaclip-core", vec![&buffer_file, "\"proof\"", "ring_dir", "\"config.toml\""]),
        ("lumaclip-daemon", vec![&buffer_file, "\"unsaved-recordings\"", "\"manual_{}.luma\""]),
    ] {
        let mut text = String::new();
        sources(&crates.join(name).join("src"), &mut text);
        for wanted in texts {
            assert!(text.contains(wanted), "{name} no longer has {wanted}: change leftovers.rs too");
        }
    }
}

#[test]
fn self_delete_command_names_no_path() {
    let cmd = self_delete_command(false, 600);
    assert!(cmd.starts_with("/V:ON /C for /L %i in (1,1,600) do @("), "{cmd}");
    assert!(cmd.contains(r#""!LUMACLIP_PING!" 127.0.0.1"#), "{cmd}");
    assert!(cmd.contains(r#"del /F /Q "!LUMACLIP_REMOVE!" 2>nul"#), "{cmd}");
    assert!(cmd.ends_with(r#"if not exist "!LUMACLIP_REMOVE!" exit)"#), "{cmd}");
    let cmd = self_delete_command(true, 3);
    assert!(cmd.contains("(1,1,3) do @("), "{cmd}");
    assert!(
        cmd.ends_with(r#"if not exist "!LUMACLIP_REMOVE!" (rmdir "!LUMACLIP_REMOVE_DIR!" 2>nul & exit))"#),
        "{cmd}"
    );
    assert!(!cmd.contains("/S"), "the folder is never emptied: {cmd}");
}

/// Runs the real helper (`cmd`), on files in the temp folder.
#[test]
fn self_delete_removes_a_target_whose_path_cmd_would_rewrite() {
    let root = TestDir::new("selfdel");
    // Every character here is allowed in a Windows folder name and means something
    // to cmd: the loop variable, an environment variable, delayed expansion, command
    // separators, the brackets of the loop body, the escape character.
    let odd = root.join("odd %i %TEMP% !x! & (x86) ^ 100%");
    let exe = write(odd.join("u %i.exe"), "x");
    write(odd.join("other.txt"), "x");

    // The uninstaller's own file while other files remain: only that file goes.
    self_delete_helper(&exe, None, 5).status().unwrap();
    assert!(!exe.exists(), "the file was not removed");
    assert!(odd.join("other.txt").exists(), "nothing else was touched");

    // Only the uninstaller remains: it goes, then the empty folder, and nothing next
    // to that.
    fs::write(&exe, b"x").unwrap();
    fs::remove_file(odd.join("other.txt")).unwrap();
    let neighbour = write(root.join("neighbour.txt"), "x");
    self_delete_helper(&exe, Some(&odd), 5).status().unwrap();
    assert!(!odd.exists(), "the folder was not removed");
    assert!(neighbour.exists());
}

/// What the helper is for: the uninstaller's file cannot be deleted while it runs.
#[test]
fn self_delete_waits_for_a_file_that_is_in_use_and_spares_what_was_put_next_to_it() {
    let root = TestDir::new("selfwait");
    let dir = root.join("LumaClip");
    let exe = write(dir.join("Uninstall LumaClip.exe"), "x");
    let running = hold_open(&exe);
    let mut helper = self_delete_helper(&exe, Some(&dir), 30).spawn().unwrap();
    // While the "uninstaller" still runs, LumaClip is installed into the folder again.
    std::thread::sleep(Duration::from_millis(2500));
    assert!(exe.exists(), "it cannot be deleted while it is in use");
    assert!(helper.try_wait().unwrap().is_none(), "the helper keeps trying");
    let new = write(dir.join("LumaClip.exe"), "new install");
    drop(running);

    helper.wait().unwrap();
    assert!(!exe.exists(), "deleted once it was no longer in use");
    assert_eq!(
        fs::read(new).unwrap(),
        b"new install",
        "the folder is not empty, so it and its other files stay"
    );
}
