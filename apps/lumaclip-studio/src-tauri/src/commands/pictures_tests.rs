use super::*;
use lumaclip_core::{RawFrame, RawPixelFormat};
use lumaclip_export::write_still;

/// Everything LumaClip keeps, in a folder of its own for one test.
struct Home {
    paths: LumaClipPaths,
    config: AppConfig,
}

impl Home {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("lumaclip_pictures_{}", Uuid::new_v4()));
        for dir in ["clips", "small", "previews"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let paths = LumaClipPaths {
            config_dir: root.clone(),
            data_dir: root.clone(),
            cache_dir: root.clone(),
            default_clips_dir: root.join("clips"),
            config_file: root.join("config.toml"),
            db_file: root.join("clips.db"),
            ring_file: root.join("ring.luma"),
            thumbnails_dir: root.join("small"),
            previews_dir: root.join("previews"),
        };
        let mut config = AppConfig::load_or_create(&paths.config_file, paths.default_clips_dir.clone()).unwrap();
        config.buffer.clips_dir = paths.default_clips_dir.clone();
        Self { paths, config }
    }

    fn catalog(&self) -> ClipCatalog {
        ClipCatalog::open(&self.paths.db_file).unwrap()
    }

    /// A screenshot in the Library, with something in its two files.
    fn shot(&self, id: &str, folder: &str) -> ScreenshotRecord {
        let folder = self.paths.default_clips_dir.join(folder);
        std::fs::create_dir_all(&folder).unwrap();
        let shot = ScreenshotRecord {
            id: id.into(),
            title: format!("Neon Harbor — Dec 25 21:14:0{}", id.len() % 10),
            game_name: "Neon Harbor".into(),
            game_exe: "neon.exe".into(),
            file_path: folder.join(format!("{id}.png")),
            hdr_original_path: Some(folder.join(format!("{id}.jxr"))),
            thumbnail_path: None,
            created_at: Utc::now(),
            width: 700,
            height: 700,
            is_hdr: true,
            peak_nits: 800,
            file_size_bytes: 12,
            starred: false,
        };
        std::fs::write(&shot.file_path, "PNG").unwrap();
        std::fs::write(shot.hdr_original_path.as_ref().unwrap(), "original").unwrap();
        self.catalog().insert_screenshot(&shot).unwrap();
        shot
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.paths.data_dir);
    }
}

#[test]
fn only_screenshots_that_are_there_are_listed_and_the_window_knows_what_they_have() {
    let home = Home::new();
    home.shot("here", "Screenshots");
    let plain = home.shot("plain", "Screenshots");
    std::fs::remove_file(plain.hdr_original_path.unwrap()).unwrap();
    let moved = home.shot("moved", "Screenshots");
    std::fs::remove_file(&moved.file_path).unwrap();
    let away = home.shot("away", "a card");
    std::fs::rename(away.file_path.parent().unwrap(), home.paths.data_dir.join("in a drawer")).unwrap();
    let part = PictureCrop { x: 1, y: 2, width: 300, height: 200 };
    home.catalog().crop_screenshot("here", Some(part)).unwrap();

    let list = || those_that_are_there(home.catalog().library_screenshots().unwrap());
    let shown: Vec<_> = list().iter().map(|s| (s.screenshot.shot.id.clone(), s.picture_bytes, s.has_original)).collect();
    assert_eq!(shown, [("plain".to_string(), 3, false), ("here".to_string(), 3, true)]);

    // `Screenshot` in types.ts.
    let json = serde_json::to_value(&list()[1]).unwrap();
    assert_eq!(json["id"], "here");
    assert_eq!(json["crop"], serde_json::json!({ "x": 1, "y": 2, "width": 300, "height": 200 }));
    assert_eq!((&json["is_hdr"], &json["has_original"]), (&true.into(), &true.into()));

    // The card is in the reader again.
    std::fs::rename(home.paths.data_dir.join("in a drawer"), away.file_path.parent().unwrap()).unwrap();
    assert_eq!(list().len(), 3);
}

#[test]
fn a_copy_is_the_picture_itself_or_a_file_that_fits_and_is_made_once() {
    let mut home = Home::new();
    let Ok(ffmpeg) = resolve_ffmpeg_binary(None) else { return };
    if !std::process::Command::new(&ffmpeg).arg("-version").output().is_ok_and(|out| out.status.success()) {
        eprintln!("skipping: ffmpeg not found");
        return;
    }
    let mut shot = home.shot("noise", "Screenshots");
    let mut number = 1u32;
    let data = std::iter::repeat_with(|| {
        number = number.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (number >> 24) as u8
    });
    let mut frame = RawFrame {
        width: shot.width,
        height: shot.height,
        format: RawPixelFormat::Bgra8,
        data: data.take(700 * 700 * 4).collect(),
    };
    write_still(&mut frame, false, None, &ToneMapParams::default(), &shot.file_path, None).unwrap();
    let copies = resolve_storage_layout(&home.config.buffer.clips_dir).exports_dir.join("For Discord");

    home.config.upload.default_discord_limit_mb = 2;
    let Ready::Picture { png, .. } = ready_to_copy(&shot, None, &home.config).unwrap() else { panic!("it fits") };
    assert_eq!(png, std::fs::read(&shot.file_path).unwrap());
    assert!(png.len() > 1_000_000 && !copies.exists());

    home.config.upload.default_discord_limit_mb = 1;
    let as_file = |shot: &ScreenshotRecord, crop, config: &AppConfig| match ready_to_copy(shot, crop, config).unwrap() {
        Ready::File { path, bytes } => (path, bytes),
        Ready::Picture { .. } => panic!("the PNG is too large"),
    };
    let (path, bytes) = as_file(&shot, None, &home.config);
    assert_eq!(path.parent().unwrap(), copies);
    assert!(path.file_name().unwrap().to_string_lossy().starts_with("Neon Harbor 20"), "{}", path.display());
    let jpeg = std::fs::read(&path).unwrap();
    assert!(jpeg.starts_with(&[0xFF, 0xD8, 0xFF]) && jpeg.len() as u64 == bytes && bytes <= 1_000_000);

    // The same again is there already: this FFmpeg could not make it.
    let mut without = home.config.clone();
    without.ffmpeg_path = Some(home.paths.config_file.clone());
    assert_eq!(as_file(&shot, None, &without), (path.clone(), bytes));

    // Another part is another copy, and so is another name.
    let part = PictureCrop { x: 5, y: 5, width: 650, height: 650 };
    shot.title = "Roof: in the rain?".into();
    let (named, _) = as_file(&shot, Some(part), &home.config);
    assert_eq!(named, copies.join("Roof in the rain.jpg"));
    let small = PictureCrop { x: 5, y: 5, width: 100, height: 100 };
    assert!(matches!(ready_to_copy(&shot, Some(small), &home.config), Ok(Ready::Picture { .. })));

    std::fs::remove_file(&shot.file_path).unwrap();
    assert!(ready_to_copy(&shot, None, &home.config).is_err());
}

#[test]
fn the_files_of_a_deleted_screenshot_go_with_all_that_was_made_of_it() {
    let home = Home::new();
    let shot = home.shot("a", "Screenshots");
    home.shot("b", "Screenshots");
    let small = |id: &str| home.paths.thumbnails_dir.join(format!("{id}.webp"));
    for id in ["a", "b"] {
        std::fs::write(small(id), "small").unwrap();
    }
    let mut asked = Vec::new();
    let going = begin_delete(&home.paths, &shot, &mut |file| {
        asked.push(file.to_path_buf());
        file.ends_with("a.jxr")
    });
    assert_eq!(going.unwrap(), ScreenshotGoing { undo_secs: 10, for_good: true });
    assert_eq!(asked, [shot.file_path.clone(), shot.hdr_original_path.clone().unwrap()]);
    let mut never = |_: &Path, _: bool| -> anyhow::Result<bool> { panic!("Undo is still offered") };
    let later = |secs: i64| Utc::now() + chrono::Duration::seconds(secs);
    assert_eq!(finish_deletes(&home.paths, later(8), &mut never).unwrap(), ScreenshotDeletes::default());

    let mut remove = |file: &Path, _: bool| Ok(std::fs::remove_file(file).map(|()| true)?);
    assert_eq!(finish_deletes(&home.paths, later(11), &mut remove).unwrap().gone, ["a"]);
    assert!(!shot.file_path.exists() && !shot.hdr_original_path.unwrap().exists() && !small("a").exists());
    assert!(small("b").exists());
    assert_eq!(home.catalog().library_screenshots().unwrap().len(), 1);
}

#[test]
fn one_whose_card_is_away_is_not_deleted() {
    let home = Home::new();
    let shot = home.shot("a", "a card");
    std::fs::rename(shot.file_path.parent().unwrap(), home.paths.data_dir.join("in a drawer")).unwrap();
    assert!(begin_delete(&home.paths, &shot, &mut |_| false).is_err());
    assert_eq!(home.catalog().library_screenshots().unwrap().len(), 1);
}
