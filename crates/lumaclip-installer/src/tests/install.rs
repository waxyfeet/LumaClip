//! Installing and updating, from the choice of the folder to the finished LumaClip.

use super::*;
use crate::files::{NewFiles, SetAside};
use crate::folders::is_path_inside_dir;
use crate::make_way::CalledOff;
use crate::registration::{autostart_command_line, shortcut_target, LEGACY_RUN_VALUE_NAME};

#[test]
fn a_first_install_puts_everything_in_place() {
    let mut world = World::new("first");
    let dir = world.usual_dir();
    let notes = world.install(&dir).unwrap();

    assert_eq!(notes, Vec::<String>::new());
    assert_is_new_lumaclip(&dir);
    let mut expected: Vec<&str> = PAYLOAD.to_vec();
    expected.extend(["LumaClipUninstaller.exe", "installed-files.txt"]);
    expected.sort();
    assert_eq!(names_in(&dir), expected, "nothing else is left there");
    assert_eq!(world.computer.registered_dir(), Some(dir.clone()));
    assert!(world.computer.autostart().is_empty());
    assert_eq!(shortcut_target(&world.desktop_shortcut()), Some(dir.join(APP_EXE_NAME)));
    let menu = world.dir.join(r"Programs\LumaClip");
    assert_eq!(names_in(&menu), ["LumaClip.lnk", "Uninstall LumaClip.lnk"]);
    assert_eq!(world.computer.done(), [format!("started {}", dir.join(APP_EXE_NAME).display())]);
}

#[test]
fn an_update_replaces_its_own_files_and_leaves_the_others() {
    let mut world = World::new("update");
    let dir = world.dir.join("Apps");
    world.put_old_lumaclip_in(&dir);
    *world.computer.registered.borrow_mut() = Some(dir.clone());
    world.computer.autostart.borrow_mut().push((LEGACY_RUN_VALUE_NAME, "old".into()));
    let running = world.computer.run_lumaclip(&dir);

    let mut cfg = world.config(&dir);
    cfg.autostart_app = true;
    assert_eq!(world.install_with(&cfg).unwrap(), Vec::<String>::new());

    assert_is_new_lumaclip(&dir);
    assert!(!dir.join("avcodec-62.dll").exists(), "a library of the FFmpeg before");
    for name in FOREIGN_FILES {
        assert_eq!(fs::read(dir.join(name)).unwrap(), b"not LumaClip's", "{name}");
    }
    let start = format!("started {}", dir.join(APP_EXE_NAME).display());
    assert_eq!(world.computer.done(), [format!("asked {running}"), start]);
    let command = format!("\"{}\" --minimized", dir.join(APP_EXE_NAME).display());
    assert_eq!(world.computer.autostart(), [("LumaClip", command)]);

    // The next one goes by the list this one wrote: a file that a later version no longer has
    // is removed, whatever its name is.
    let list = fs::read_to_string(dir.join("installed-files.txt")).unwrap();
    write(dir.join("extra.dll"), program("new"));
    write(dir.join("installed-files.txt"), format!("{list}extra.dll\r\n..\\outside.txt\r\nnotes\\..\\notes.txt\r\n"));
    let outside = write(world.dir.join("outside.txt"), "x");
    world.install(&dir).unwrap();
    assert!(!dir.join("extra.dll").exists());
    assert!(dir.join("mine.dll").exists() && dir.join("notes.txt").exists());
    assert!(outside.exists(), "a changed list does not lead out of the folder");
}

/// The way most people get a new version: setup is opened and nothing is changed in it.
#[test]
fn an_update_from_1_2_1_keeps_settings_clips_and_the_choice_to_start_with_windows() {
    for starts_with_windows in [true, false] {
        let mut world = World::new(if starts_with_windows { "from-1.2.1-on" } else { "from-1.2.1-off" });
        let dir = world.usual_dir();
        let of_1_2_1 = [
            "LumaClip.exe", "LumaClipUninstaller.exe", "ffmpeg.exe", "ffprobe.exe", "avcodec-63.dll",
            "avdevice-63.dll", "swscale-10.dll", "FFMPEG-LICENSE.txt", "FFMPEG-README.txt",
        ];
        for name in of_1_2_1 {
            write(dir.join(name), program("old"));
        }
        // Most of it is inside the folder that setup changes.
        let of_the_user = [
            r"Roaming\LumaClip\LumaClip\config\config.toml",
            r"Local\LumaClip\LumaClip\data\clips.db",
            r"Local\LumaClip\LumaClip\data\cache\ring.luma",
            r"Local\LumaClip\LumaClip\data\thumbnails\1.jpg",
            r"Local\LumaClip\Clips\best.mp4",
            r"Videos\LumaClip\Clips\best.mp4",
        ]
        .map(|name| write(world.dir.join(name), "the user's"));
        *world.computer.registered.borrow_mut() = Some(dir.clone());
        if starts_with_windows {
            let command = autostart_command_line(&dir.join(APP_EXE_NAME));
            world.computer.autostart.borrow_mut().push(("LumaClip", command));
        }
        let choice = world.computer.autostart();
        world.computer.run_lumaclip(&dir);

        let other_dir = world.dir.join("elsewhere");
        let cfg = plan_install(&CliOptions::default(), world.computer.registered_dir(), !choice.is_empty(), other_dir.clone());
        assert_eq!(world.install_with(&cfg).unwrap(), Vec::<String>::new());

        assert_is_new_lumaclip(&dir);
        assert!(!other_dir.exists());
        for file in of_the_user {
            assert_eq!(fs::read(&file).unwrap(), b"the user's", "{}", file.display());
        }
        assert_eq!(world.computer.autostart(), choice);
        assert_eq!(world.computer.registered_dir(), Some(dir.clone()));
        let started = format!("started {}", dir.join(APP_EXE_NAME).display());
        assert_eq!(world.computer.done().last(), Some(&started));
    }
}

#[test]
fn a_lumaclip_that_cannot_be_closed_stays_as_it_is() {
    let mut world = World::new("stubborn");
    let dir = world.dir.join("LumaClip");
    world.put_old_lumaclip_in(&dir);
    let before = files_below(&dir);
    // Started as administrator: Windows neither lets setup ask it nor end it.
    world.computer.run(Some(&dir.join(APP_EXE_NAME)), APP_EXE_NAME);

    let error = world.install(&dir).unwrap_err().to_string();
    assert!(error.contains("Please quit LumaClip") && error.contains("try again"), "{error}");
    assert_eq!(files_below(&dir), before);
    assert_eq!(world.computer.registered_dir(), None);
    assert!(!world.computer.done().iter().any(|what| what.starts_with("started")));
}

/// Windows does not say where the file of such a program is. That it is in use shows it.
#[test]
fn a_lumaclip_that_windows_says_nothing_about_is_noticed_by_its_file() {
    let mut world = World::new("hidden");
    let dir = world.dir.join("LumaClip");
    world.put_old_lumaclip_in(&dir);
    world.computer.run(None, APP_EXE_NAME);
    let file = hold_open(&dir.join(APP_EXE_NAME));
    let error = world.install(&dir).unwrap_err().to_string();
    assert!(error.contains("Please quit LumaClip"), "{error}");

    // The LumaClip of somebody else on this PC, in their own folder, is not in the way.
    drop(file);
    world.install(&dir).unwrap();
    assert_is_new_lumaclip(&dir);
}

#[test]
fn a_folder_that_cannot_be_written_to_is_found_out_before_lumaclip_is_closed() {
    let mut world = World::new("no_access");
    let old = world.dir.join("LumaClip");
    world.put_old_lumaclip_in(&old);
    *world.computer.registered.borrow_mut() = Some(old.clone());
    world.computer.run_lumaclip(&old);
    let file = write(world.dir.join("a file"), "x");

    let error = world.install(&file.join("LumaClip")).unwrap_err().to_string();
    assert!(error.contains("cannot write to") && error.contains("another folder"), "{error}");
    assert!(world.computer.done().is_empty(), "LumaClip goes on running");
}

#[test]
fn a_damaged_download_says_so_and_changes_nothing() {
    let mut world = World::new("damaged_install");
    let dir = world.dir.join("LumaClip");
    world.put_old_lumaclip_in(&dir);
    world.computer.run_lumaclip(&dir);
    let before = files_below(&dir);
    let setup = world.dir.join("LumaClipSetup.exe");
    let whole = fs::read(&setup).unwrap();

    // Cut off, and changed in the middle of the first file.
    let mut changed = whole.clone();
    changed[0x200 + 60] ^= 0x55;
    for damaged in [&whole[..whole.len() - 100], &changed] {
        fs::write(&setup, damaged).unwrap();
        let error = format!("{:#}", world.install(&dir).unwrap_err());
        assert_eq!(error, DAMAGED_DOWNLOAD);
        assert_eq!(files_below(&dir), before);
    }
    assert!(world.computer.done().is_empty(), "LumaClip goes on running");

    // A new folder that was made for it does not stay behind.
    let new = world.dir.join("New");
    world.install(&new).unwrap_err();
    assert!(!new.exists());
}

#[test]
fn a_file_that_cannot_be_replaced_brings_the_old_lumaclip_back() {
    let mut world = World::new("locked");
    let dir = world.dir.join("LumaClip");
    world.put_old_lumaclip_in(&dir);
    let before = files_below(&dir);
    world.computer.run_lumaclip(&dir);

    let held = hold_open(&dir.join("ffprobe.exe"));
    let error = world.install(&dir).unwrap_err().to_string();
    assert!(error.contains("ffprobe.exe is in use"), "{error}");
    drop(held);
    assert_eq!(files_below(&dir), before);
    let restarted = format!("started {} --minimized", dir.join(APP_EXE_NAME).display());
    assert_eq!(world.computer.done().last(), Some(&restarted));
}

#[test]
fn without_an_entry_in_settings_the_old_lumaclip_comes_back() {
    let mut world = World::new("unregistered");
    let dir = world.dir.join("LumaClip");
    world.put_old_lumaclip_in(&dir);
    let before = files_below(&dir);
    world.computer.registering_fails.set(true);
    world.install(&dir).unwrap_err();
    assert_eq!(files_below(&dir), before);
    assert!(!world.desktop_shortcut().exists());
}

#[test]
fn an_export_is_waited_for() {
    let mut world = World::new("export_wait");
    let dir = world.dir.join("LumaClip");
    world.put_old_lumaclip_in(&dir);
    let lumaclip = world.computer.run_lumaclip(&dir);
    world.computer.run_export(&dir, Duration::from_secs(90));

    world.install(&dir).unwrap();
    assert_eq!(world.front.was_asked, [Busy::Exporting]);
    assert!(world.computer.clock.get() >= Duration::from_secs(90));
    assert_eq!(world.computer.done()[0], format!("asked {lumaclip}"), "nothing was stopped");
    assert_is_new_lumaclip(&dir);
}

#[test]
fn an_export_is_stopped_only_when_the_user_says_so_and_only_that_one() {
    let mut world = World::new("export_stop");
    let dir = world.dir.join("LumaClip");
    world.put_old_lumaclip_in(&dir);
    let lumaclip = world.computer.run_lumaclip(&dir);
    let export = world.computer.run_export(&dir, Duration::from_secs(9999));
    // The user's own FFmpeg, which has nothing to do with LumaClip.
    let other = world.computer.run_export(&world.dir.join("Tools"), Duration::from_secs(9999));

    world.front.answers = Some((Duration::from_secs(10), Answer::StopIt));
    world.install(&dir).unwrap();
    let done = world.computer.done();
    assert_eq!(done[..2], [format!("ended {export}"), format!("asked {lumaclip}")]);
    assert!(!done.contains(&format!("ended {other}")));
    assert_is_new_lumaclip(&dir);
}

/// Up to 1.2.1 an export that fails on the graphics card is tried once more on the processor.
#[test]
fn an_export_that_is_tried_again_after_it_was_stopped_is_stopped_too() {
    let mut world = World::new("export_again");
    let dir = world.dir.join("LumaClip");
    world.put_old_lumaclip_in(&dir);
    let lumaclip = world.computer.run_lumaclip(&dir);
    let export = world.computer.run_export(&dir, Duration::from_secs(9999));
    world.computer.change(export, |p| (p.is.parent, p.tries_left) = (lumaclip, 2));

    world.front.answers = Some((Duration::ZERO, Answer::StopIt));
    world.install(&dir).unwrap();
    let (second, third) = (export + 1, export + 2);
    let expected = [
        format!("ended {export}"),
        format!("ended {second}"),
        format!("ended {third}"),
        format!("asked {lumaclip}"),
    ];
    assert_eq!(world.computer.done()[..4], expected);
    assert_eq!(world.front.was_asked, [Busy::Exporting]);
    assert_is_new_lumaclip(&dir);
}

#[test]
fn exports_that_never_stop_coming_do_not_hold_setup_up_for_ever() {
    let mut world = World::new("export_endless");
    let dir = world.dir.join("LumaClip");
    world.put_old_lumaclip_in(&dir);
    let lumaclip = world.computer.run_lumaclip(&dir);
    let export = world.computer.run_export(&dir, Duration::from_secs(9999));
    world.computer.change(export, |p| (p.is.parent, p.tries_left) = (lumaclip, u32::MAX));

    world.front.answers = Some((Duration::ZERO, Answer::StopIt));
    world.install(&dir).unwrap();
    assert!(world.computer.clock.get() < Duration::from_secs(30));
    assert!(world.computer.done().contains(&format!("asked {lumaclip}")));
    assert_eq!(world.front.was_asked, [Busy::Exporting], "the last one is not asked about again");
    assert_is_new_lumaclip(&dir);
}

/// The settings can name an FFmpeg that the user has.
#[test]
fn an_export_with_an_ffmpeg_from_another_folder_is_seen() {
    let mut world = World::new("export_own_ffmpeg");
    let dir = world.dir.join("LumaClip");
    world.put_old_lumaclip_in(&dir);
    let lumaclip = world.computer.run_lumaclip(&dir);
    let tools = world.dir.join("Tools");
    let long = Duration::from_secs(9999);
    let export = world.computer.run_export(&tools, long);
    world.computer.change(export, |p| p.is.parent = lumaclip);
    // Started by a program that had LumaClip's number before LumaClip got it.
    let older = world.computer.run_export(&tools, long);
    world.computer.change(older, |p| (p.is.parent, p.is.age) = (lumaclip, 2 * long));

    world.front.answers = Some((Duration::from_secs(10), Answer::StopIt));
    world.install(&dir).unwrap();
    assert_eq!(world.front.was_asked, [Busy::Exporting]);
    let done = world.computer.done();
    assert_eq!(done[..2], [format!("ended {export}"), format!("asked {lumaclip}")]);
    assert!(!done.contains(&format!("ended {older}")));
}

/// It cannot be seen from outside. Versions after 1.2.1 say how many jobs they have.
#[test]
fn a_post_is_waited_for_though_no_ffmpeg_runs_for_it() {
    let mut world = World::new("post");
    let dir = world.dir.join("LumaClip");
    world.put_old_lumaclip_in(&dir);
    let lumaclip = world.computer.run_lumaclip(&dir);
    world.computer.jobs.borrow_mut().push((lumaclip, Duration::from_secs(30)));

    world.install(&dir).unwrap();
    assert_eq!(world.front.was_asked, [Busy::Exporting]);
    assert!(world.computer.clock.get() >= Duration::from_secs(30));
    assert_is_new_lumaclip(&dir);
}

/// Ending the FFmpeg of one job would only let the next one begin.
#[test]
fn a_lumaclip_that_counts_its_jobs_ends_them_itself() {
    let mut world = World::new("jobs");
    let dir = world.dir.join("LumaClip");
    world.put_old_lumaclip_in(&dir);
    let lumaclip = world.computer.run_lumaclip(&dir);
    let long = Duration::from_secs(9999);
    let export = world.computer.run_export(&dir, long);
    world.computer.change(export, |p| p.is.parent = lumaclip);
    world.computer.jobs.borrow_mut().extend([(lumaclip, long), (lumaclip, long)]);

    world.front.answers = Some((Duration::from_secs(5), Answer::StopIt));
    world.install(&dir).unwrap();
    assert_eq!(world.front.was_asked, [Busy::Exporting]);
    let start = format!("started {}", dir.join(APP_EXE_NAME).display());
    assert_eq!(world.computer.done(), [format!("asked {lumaclip}"), start]);
    assert_is_new_lumaclip(&dir);
}

#[test]
fn calling_it_off_during_an_export_changes_nothing() {
    let mut world = World::new("export_cancel");
    let dir = world.dir.join("LumaClip");
    world.put_old_lumaclip_in(&dir);
    let before = files_below(&dir);
    world.computer.run_lumaclip(&dir);
    world.computer.run_export(&dir, Duration::from_secs(9999));

    world.front.answers = Some((Duration::ZERO, Answer::Cancel));
    let error = world.install(&dir).unwrap_err();
    assert_eq!(error.downcast_ref(), Some(&CalledOff(Busy::Exporting)));
    assert_eq!(files_below(&dir), before);
    assert!(world.computer.done().is_empty(), "LumaClip and its export go on");
}

/// Up to 1.2.1 LumaClip quits without its export, and the FFmpeg of it goes on.
#[test]
fn an_export_that_outlives_its_lumaclip_is_waited_for_too() {
    let mut world = World::new("export_orphan");
    let dir = world.dir.join("LumaClip");
    world.put_old_lumaclip_in(&dir);
    world.computer.run_export(&dir, Duration::from_secs(20));
    world.install(&dir).unwrap();
    assert!(world.computer.clock.get() >= Duration::from_secs(20));
    assert_is_new_lumaclip(&dir);
}

#[test]
fn a_thumbnail_being_made_is_no_reason_to_ask() {
    let mut world = World::new("thumbnail");
    let dir = world.dir.join("LumaClip");
    world.put_old_lumaclip_in(&dir);
    let ffmpeg = world.computer.run_export(&dir, Duration::from_secs(1));
    world.computer.change(ffmpeg, |p| p.is.age = Duration::ZERO);
    world.install(&dir).unwrap();
    assert!(world.front.was_asked.is_empty());
}

#[test]
fn a_long_save_is_waited_for_and_can_be_cut_short_by_the_user() {
    for (answers, ended) in [(None, false), (Some((Duration::from_secs(8), Answer::StopIt)), true)] {
        let mut world = World::new("long_save");
        let dir = world.dir.join("LumaClip");
        world.put_old_lumaclip_in(&dir);
        let lumaclip = world.computer.run_lumaclip(&dir);
        world.computer.change(lumaclip, |p| p.quits_after = Some(Duration::from_secs(40)));
        world.front.answers = answers;

        world.install(&dir).unwrap();
        assert_eq!(world.front.was_asked, [Busy::Saving]);
        assert_eq!(world.computer.done().contains(&format!("ended {lumaclip}")), ended);
        assert_eq!(world.computer.clock.get() >= Duration::from_secs(40), !ended);
        assert_is_new_lumaclip(&dir);
    }
}

/// Up to 0.2 LumaClip does not understand the request.
#[test]
fn a_lumaclip_that_cannot_be_asked_is_closed() {
    let mut world = World::new("cannot_ask");
    let dir = world.dir.join("LumaClip");
    world.put_old_lumaclip_in(&dir);
    let lumaclip = world.computer.run_lumaclip(&dir);
    world.computer.change(lumaclip, |p| p.quits_after = None);
    world.install(&dir).unwrap();
    let done = world.computer.done();
    assert_eq!(done[..2], [format!("closed the windows of {lumaclip}"), format!("ended {lumaclip}")]);
    assert_is_new_lumaclip(&dir);
}

#[test]
fn moving_to_another_folder_takes_the_old_copy_away() {
    let mut world = World::new("move");
    let old = world.dir.join("Old");
    world.install(&old).unwrap();
    write(old.join("mine.dll"), "mine");
    // A second shortcut that the user made is not setup's to remove.
    let own_shortcut = world.dir.join(r"Desktop\My LumaClip.lnk");
    fs::copy(world.desktop_shortcut(), &own_shortcut).unwrap();
    let running = world.computer.run_lumaclip(&old);

    let new = world.dir.join("New");
    let mut cfg = world.config(&new);
    cfg.autostart_app = true;
    cfg.create_desktop_shortcut = false;
    assert_eq!(world.install_with(&cfg).unwrap(), Vec::<String>::new());

    assert_is_new_lumaclip(&new);
    assert_eq!(names_in(&old), ["mine.dll"]);
    assert_eq!(world.computer.registered_dir(), Some(new.clone()));
    assert!(world.computer.done().contains(&format!("asked {running}")));
    assert!(world.computer.autostart()[0].1.contains(&*new.to_string_lossy()));
    assert!(!world.desktop_shortcut().exists(), "it led to the old copy");
    assert!(own_shortcut.exists());
    let menu = world.dir.join(r"Programs\LumaClip\LumaClip.lnk");
    assert!(is_path_inside_dir(&shortcut_target(&menu).unwrap(), &new));
}

#[test]
fn a_move_that_fails_keeps_the_old_copy() {
    let mut world = World::new("move_fails");
    let old = world.dir.join("Old");
    world.install(&old).unwrap();
    let before = files_below(&old);
    world.computer.registering_fails.set(true);
    let new = world.dir.join("New");
    world.install(&new).unwrap_err();
    assert_eq!(files_below(&old), before);
    assert!(!new.exists());
    assert_eq!(world.computer.registered_dir(), Some(old));
}

#[test]
fn a_setup_that_was_cut_off_is_mended_by_the_next_one() {
    let mut world = World::new("cut_off");
    let dir = world.dir.join("Apps");
    world.put_old_lumaclip_in(&dir);
    let before = files_below(&dir);

    // The power went while the files were being swapped: the old ones are set aside, one new
    // one is in place already.
    let new = NewFiles::prepare(&dir).unwrap();
    write(new.dir().join("ffmpeg.exe"), program("new"));
    let names = ["LumaClip.exe".to_string(), "ffmpeg.exe".to_string()];
    let mut aside = SetAside::new(&dir, &names).unwrap();
    aside.bring_in(&new).unwrap();
    std::mem::forget(aside);
    std::mem::forget(new);
    assert!(!dir.join("LumaClip.exe").exists());

    // It still counts as the folder LumaClip is in.
    let chosen = choose_install_dir(None, Some(dir.clone()), world.usual_dir());
    assert_eq!(chosen, dir);
    // Another setup that fails puts back what was there before the first.
    world.computer.registering_fails.set(true);
    world.install(&dir).unwrap_err();
    assert_eq!(files_below(&dir), before);
    world.computer.registering_fails.set(false);
    world.install(&dir).unwrap();
    assert_is_new_lumaclip(&dir);
    assert!(!names_in(&dir).iter().any(|name| name.starts_with(".setup")));
}

/// The window does not let Windows end setup in between.
#[test]
fn setup_says_from_when_to_when_it_must_not_be_cut_off() {
    for (fails, after) in [(false, "new"), (true, "old")] {
        let mut world = World::new("swap");
        let dir = world.dir.join("LumaClip");
        world.put_old_lumaclip_in(&dir);
        world.front.watched = dir.join(APP_EXE_NAME);
        world.computer.registering_fails.set(fails);
        assert_eq!(world.install(&dir).is_err(), fails);
        assert_eq!(world.front.swaps, [(true, program("old")), (false, program(after))]);
    }
}

/// The old files are only deleted after the new ones are in place. Being cut off there must
/// not bring them back.
#[test]
fn old_files_that_were_only_left_to_be_deleted_stay_away() {
    let mut world = World::new("cut_off_late");
    let dir = world.dir.join("LumaClip");
    world.install(&dir).unwrap();
    write(dir.join(r".setup-old\LumaClip.exe"), program("old"));
    write(dir.join(r".setup-old\ffmpeg.exe"), program("old"));
    write(dir.join(r".setup-old\finished"), "");
    world.computer.registering_fails.set(true);
    world.install(&dir).unwrap_err();
    assert_is_new_lumaclip(&dir);
    assert!(!dir.join(".setup-old").exists());
}

/// A virus scanner may keep an old file for longer than setup waits.
#[test]
fn an_old_file_that_is_kept_by_something_is_deleted_the_next_time() {
    let mut world = World::new("kept_file");
    let dir = world.dir.join("LumaClip");
    world.put_old_lumaclip_in(&dir);
    let aside = SetAside::new(&dir, &["ffprobe.exe".into(), "ffmpeg.exe".into()]).unwrap();
    let held = hold_open(&dir.join(r".setup-old\ffprobe.exe"));
    assert!(!aside.finish());
    let error = world.install(&dir).unwrap_err().to_string();
    assert!(error.contains("restart the PC"), "{error}");
    drop(held);
    world.install(&dir).unwrap();
    assert_is_new_lumaclip(&dir);
    assert!(!dir.join(".setup-old").exists());
}

#[test]
fn a_lumaclip_that_does_not_start_is_a_note_and_not_a_failure() {
    let mut world = World::new("no_start");
    let dir = world.dir.join("LumaClip");
    world.computer.starting_fails.set(true);
    let notes = world.install(&dir).unwrap();
    assert_eq!(notes.len(), 1);
    assert!(notes[0].contains("could not be started"), "{}", notes[0]);
    assert_is_new_lumaclip(&dir);
    assert_eq!(world.computer.registered_dir(), Some(dir));
}

#[test]
fn a_copy_for_tests_leaves_the_installed_lumaclip_alone() {
    let mut world = World::new("portable");
    let installed = world.dir.join("Installed");
    world.install(&installed).unwrap();
    let before = files_below(&world.dir.0);
    let running = world.computer.run_lumaclip(&installed);
    world.computer.done.borrow_mut().clear();

    let copy = world.dir.join("Copy");
    let mut cfg = world.config(&copy);
    (cfg.portable_test, cfg.launch_app) = (true, false);
    world.install_with(&cfg).unwrap();
    assert_is_new_lumaclip(&copy);
    assert_eq!(world.computer.registered_dir(), Some(installed));
    assert!(world.computer.done().is_empty(), "{running} was not asked for anything");
    fs::remove_dir_all(&copy).unwrap();
    assert_eq!(files_below(&world.dir.0), before);
}

/// Setup must not ask for a folder and then use another one.
#[test]
fn no_folder_is_refused() {
    let mut world = World::new("no_folder");
    let error = world.install(Path::new("")).unwrap_err().to_string();
    assert!(error.contains("choose a folder"), "{error}");

    let error = world.install(Path::new("lumaclip-setup-test")).unwrap_err().to_string();
    assert!(error.contains("with its drive"), "{error}");
    assert!(!Path::new("lumaclip-setup-test").exists());
}

/// Files that came out of an archive or a backup often have the attribute.
#[test]
fn files_that_are_read_only_are_replaced_like_the_others() {
    let mut world = World::new("read_only");
    let dir = world.dir.join("LumaClip");
    world.put_old_lumaclip_in(&dir);
    for file in fs::read_dir(&dir).unwrap().flatten().filter(|e| e.path().is_file()) {
        let mut permissions = file.metadata().unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(file.path(), permissions).unwrap();
    }
    assert_eq!(world.install(&dir).unwrap(), Vec::<String>::new());
    assert_is_new_lumaclip(&dir);
    assert!(!dir.join(".setup-old").exists());
}
