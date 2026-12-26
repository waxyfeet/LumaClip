use super::*;
use anyhow::bail;
use chrono::Duration;
use std::path::PathBuf;

struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("lumaclip_shots_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    /// A screenshot with its files.
    fn shot(&self, id: &str, minutes_ago: i64) -> ScreenshotRecord {
        let [picture, original] = ["png", "jxr"].map(|ext| self.0.join(format!("{id}.{ext}")));
        for file in [&picture, &original] {
            std::fs::write(file, id).unwrap();
        }
        ScreenshotRecord {
            id: id.into(),
            title: format!("Shot {id}"),
            game_name: "Neon Harbor".into(),
            game_exe: "neon.exe".into(),
            file_path: picture,
            hdr_original_path: Some(original),
            thumbnail_path: None,
            created_at: Utc::now() - Duration::minutes(minutes_ago),
            width: 2560,
            height: 1440,
            is_hdr: true,
            peak_nits: 900,
            file_size_bytes: 2,
            starred: false,
        }
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn library(shots: &[ScreenshotRecord]) -> ClipCatalog {
    let catalog = ClipCatalog::open_in_memory().unwrap();
    for shot in shots {
        catalog.insert_screenshot(shot).unwrap();
    }
    catalog
}

fn ids(catalog: &ClipCatalog) -> Vec<String> {
    catalog.library_screenshots().unwrap().into_iter().map(|s| s.shot.id).collect()
}

fn undo(catalog: &ClipCatalog, ids: &[&str]) -> usize {
    let ids: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
    catalog.undo_screenshot_delete(&ids).unwrap()
}

fn seconds(n: i64) -> Duration {
    Duration::seconds(n)
}

fn really(file: &Path, _: bool) -> Result<bool> {
    std::fs::remove_file(file)?;
    Ok(true)
}

const PART: PictureCrop = PictureCrop { x: 100, y: 50, width: 1280, height: 720 };

#[test]
fn a_part_lies_in_the_picture_and_is_not_all_of_it() {
    let part = |x, y, width, height| PictureCrop { x, y, width, height };
    assert_eq!(PART.within(2560, 1440), Some(PART));
    assert_eq!(part(2000, 0, 1000, 1440).within(2560, 1440), Some(part(2000, 0, 560, 1440)));
    assert_eq!(part(0, 0, 9000, 9000).within(2560, 1440), None, "all of it");
    assert_eq!(part(2560, 0, 10, 10).within(2560, 1440), None, "beside it");
    assert_eq!(part(5, 5, 0, 10).within(2560, 1440), None);
    assert_eq!(part(u32::MAX, 0, u32::MAX, 10).within(2560, 1440), None);
}

#[test]
fn a_name_and_a_part_are_kept_and_can_be_taken_back() {
    let folder = Folder::new();
    let catalog = library(&[folder.shot("a", 1), folder.shot("b", 2)]);
    let read = |id: &str| catalog.library_screenshot(id).unwrap().unwrap();
    assert_eq!(ids(&catalog), ["a", "b"]);
    assert_eq!(read("a").crop, None);

    let mut fresh = read("a").shot;
    fresh.title = "Neon Harbor — Dec 25 21:14:03".into();
    assert!(!fresh.has_own_name(), "as the recorder names them");
    catalog.rename_screenshot("a", "  Rooftop in the rain ").unwrap();
    assert!(read("a").shot.has_own_name());
    catalog.crop_screenshot("a", Some(PART)).unwrap();
    assert_eq!((read("a").shot.title.as_str(), read("a").crop), ("Rooftop in the rain", Some(PART)));
    assert_eq!((read("b").shot.title.as_str(), read("b").crop), ("Shot b", None));

    catalog.rename_screenshot("a", " ").unwrap();
    catalog.crop_screenshot("a", None).unwrap();
    let a = read("a");
    assert!(!a.shot.has_own_name());
    assert_eq!((a.shot.title, a.crop), (crate::automatic_title("Neon Harbor", a.shot.created_at), None));

    // The window gets all of it in one piece.
    catalog.crop_screenshot("b", Some(PART)).unwrap();
    let json = serde_json::to_value(read("b")).unwrap();
    assert_eq!((&json["id"], &json["crop"]["width"]), (&"b".into(), &1280.into()));
    // What cannot be read is no reason to hide the picture.
    catalog.conn.execute("UPDATE screenshots SET crop_json = '{'", []).unwrap();
    assert_eq!(read("b").crop, None);
}

#[test]
fn undo_brings_a_screenshot_back_as_it_was_and_after_that_its_files_go() {
    let folder = Folder::new();
    let shot = folder.shot("a", 1);
    let catalog = library(&[shot.clone(), folder.shot("b", 2)]);
    catalog.crop_screenshot("a", Some(PART)).unwrap();
    let before = catalog.library_screenshots().unwrap();
    let now = Utc::now();

    catalog.begin_screenshot_delete("a", true, now).unwrap();
    assert_eq!(ids(&catalog), ["b"]);
    let mut never = |_: &Path, _: bool| -> Result<bool> { panic!("Undo is still offered") };
    let done = catalog.finish_screenshot_deletes(now + seconds(5), &mut never).unwrap();
    assert_eq!(done, ScreenshotDeletes::default());
    assert_eq!(undo(&catalog, &["b", "nobody", "a"]), 1, "the others were not deleted");
    assert_eq!(catalog.library_screenshots().unwrap(), before);

    catalog.begin_screenshot_delete("a", true, now).unwrap();
    let mut removed = Vec::new();
    let mut remove = |file: &Path, for_good: bool| {
        removed.push((file.to_path_buf(), for_good));
        really(file, for_good)
    };
    let done = catalog.finish_screenshot_deletes(now + seconds(12), &mut remove).unwrap();
    assert_eq!((done.gone, done.kept.len()), (vec!["a".to_string()], 0));
    assert_eq!(removed, [(shot.file_path, true), (shot.hdr_original_path.unwrap(), true)]);
    assert_eq!(undo(&catalog, &["a"]), 0);
    assert_eq!(ids(&catalog), ["b"]);
}

#[test]
fn what_was_deleted_just_before_waits_as_long_and_comes_back_by_itself() {
    let folder = Folder::new();
    let catalog = library(&[folder.shot("a", 1), folder.shot("b", 2), folder.shot("c", 3)]);
    let now = Utc::now();
    catalog.begin_screenshot_delete("a", false, now).unwrap();
    catalog.begin_screenshot_delete("b", true, now + seconds(8)).unwrap();
    let done = catalog.finish_screenshot_deletes(now + seconds(12), &mut really).unwrap();
    assert_eq!(done, ScreenshotDeletes::default());
    assert_eq!(undo(&catalog, &["b"]), 1);
    assert_eq!(ids(&catalog), ["b", "c"], "one step back, the one before still goes");
    let done = catalog.finish_screenshot_deletes(now + seconds(20), &mut really).unwrap();
    assert_eq!(done.gone, ["a"]);
}

#[test]
fn a_delete_that_cannot_be_carried_out_is_called_off() {
    let folder = Folder::new();
    let elsewhere = Folder::new();
    let gone = folder.shot("gone", 1);
    std::fs::remove_file(&gone.file_path).unwrap();
    let catalog = library(&[gone, folder.shot("busy", 2), elsewhere.shot("away", 3), folder.shot("odd", 4)]);
    catalog.crop_screenshot("busy", Some(PART)).unwrap();
    drop(elsewhere);

    let now = Utc::now();
    for id in ["gone", "busy", "away", "odd"] {
        catalog.begin_screenshot_delete(id, false, now).unwrap();
    }
    let mut busy = |file: &Path, for_good: bool| {
        if file.ends_with("busy.png") {
            bail!("another program has it open");
        }
        really(file, for_good)?;
        if file.ends_with("odd.png") {
            bail!("an error, although it went");
        }
        Ok(true)
    };
    let done = catalog.finish_screenshot_deletes(now + seconds(12), &mut busy).unwrap();
    assert_eq!(done.gone, ["gone", "odd"], "the first was deleted by somebody else before");
    let kept: Vec<_> = done.kept.iter().map(|k| k.title.as_str()).collect();
    assert_eq!(kept, ["Shot busy", "Shot away"]);
    assert_eq!(done.kept[0].reason, "another program has it open");
    assert_eq!(ids(&catalog), ["busy", "away"]);
    assert_eq!(catalog.library_screenshot("busy").unwrap().unwrap().crop, Some(PART));
}

#[test]
fn two_rounds_at_the_same_time_do_not_take_the_same_screenshot() {
    let folder = Folder::new();
    let file = folder.0.join("clips.db");
    let open = || ClipCatalog::open(&file).unwrap();
    let now = Utc::now();
    open().insert_screenshot(&folder.shot("a", 1)).unwrap();
    open().begin_screenshot_delete("a", false, now).unwrap();
    let (under_way, wait) = std::sync::mpsc::channel();
    let (first, second) = std::thread::scope(|s| {
        let first = s.spawn(|| {
            let mut slowly = |file: &Path, for_good: bool| {
                under_way.send(()).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(200));
                really(file, for_good)
            };
            open().finish_screenshot_deletes(now + seconds(12), &mut slowly).unwrap()
        });
        wait.recv().unwrap();
        let second = open().finish_screenshot_deletes(now + seconds(12), &mut really).unwrap();
        (first.join().unwrap(), second)
    });
    assert_eq!((first.gone, first.kept), (vec!["a".to_string()], Vec::new()));
    assert_eq!(second, ScreenshotDeletes::default());
}

#[test]
fn undo_in_the_last_instant_is_in_time() {
    let folder = Folder::new();
    let shot = folder.shot("a", 1);
    let catalog = library(&[shot.clone()]);
    let now = Utc::now();
    catalog.begin_screenshot_delete("a", false, now).unwrap();
    // Between looking for the ones whose time is over and taking this one, it is brought back.
    let undone_just_then = "CREATE TEMP TRIGGER undone BEFORE UPDATE ON screenshots WHEN NEW.trashed_at = 'going' \
        BEGIN UPDATE screenshots SET trashed_at = NULL WHERE id = OLD.id; SELECT RAISE(IGNORE); END";
    catalog.conn.execute_batch(undone_just_then).unwrap();
    let mut never = |_: &Path, _: bool| -> Result<bool> { panic!("the user has it back") };
    let done = catalog.finish_screenshot_deletes(now + seconds(12), &mut never).unwrap();
    assert_eq!(done, ScreenshotDeletes::default());
    assert_eq!(ids(&catalog), ["a"]);
}

#[test]
fn a_delete_that_was_interrupted_goes_on_at_the_next_start_and_not_with_undo() {
    let folder = Folder::new();
    let catalog = library(&[folder.shot("a", 1)]);
    let now = Utc::now();
    catalog.begin_screenshot_delete("a", false, now).unwrap();
    catalog.conn.execute("UPDATE screenshots SET trashed_at = ?1", params![GOING]).unwrap();
    assert_eq!(undo(&catalog, &["a"]), 0);
    assert_eq!(catalog.finish_screenshot_deletes(now, &mut really).unwrap().gone, ["a"]);
}

#[test]
fn a_catalogue_that_was_put_back_from_a_copy_does_not_delete_screenshots_later() {
    let folder = Folder::new();
    let catalog = library(&[folder.shot("a", 1), folder.shot("b", 2)]);
    let now = Utc::now();
    catalog.begin_screenshot_delete("a", true, now).unwrap();
    catalog.begin_screenshot_delete("b", true, now).unwrap();
    catalog.conn.execute("UPDATE screenshots SET trashed_at = ?1 WHERE id = 'b'", params![GOING]).unwrap();
    catalog.settle_after_copy(now).unwrap();
    assert_eq!(ids(&catalog), ["a", "b"]);
    let mut never = |_: &Path, _: bool| -> Result<bool> { panic!("nobody asked for this any more") };
    let done = catalog.finish_screenshot_deletes(now + seconds(60), &mut never).unwrap();
    assert_eq!(done, ScreenshotDeletes::default());
}

#[test]
fn screenshots_from_before_are_taken_over_and_an_earlier_version_can_still_add_some() {
    let folder = Folder::new();
    let file = folder.0.join("clips.db");
    {
        let catalog = ClipCatalog::open(&file).unwrap();
        catalog.insert_screenshot(&folder.shot("old", 5)).unwrap();
        // As 2.0.0 left it.
        let back = "ALTER TABLE screenshots DROP COLUMN crop_json; \
            ALTER TABLE screenshots DROP COLUMN trashed_at; \
            ALTER TABLE screenshots DROP COLUMN trash_for_good; PRAGMA user_version = 4;";
        catalog.conn.execute_batch(back).unwrap();
    }
    let catalog = ClipCatalog::open(&file).unwrap();
    // It names its columns, as `insert_screenshot` does.
    catalog.insert_screenshot(&folder.shot("new", 1)).unwrap();
    let shots = catalog.library_screenshots().unwrap();
    assert_eq!(shots.iter().map(|s| (s.shot.id.as_str(), s.crop)).collect::<Vec<_>>(), [("new", None), ("old", None)]);
}
