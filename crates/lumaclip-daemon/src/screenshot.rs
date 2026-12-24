//! Saving a screenshot once its pixels are in memory: the files, the library entry and the
//! thumbnail. Runs on a worker thread; the recording loop only copies the frame out (see
//! `lumaclip_capture::frame_grab`) and hands it over.

use crate::pipeline::{sanitize_clip_stem, NotListed};
use anyhow::{Context, Result};
use chrono::Utc;
use lumaclip_core::{AppConfig, ClipCatalog, LumaClipPaths, RawFrame, ScreenshotRecord};
use lumaclip_export::{generate_image_thumbnail, write_still, ToneMapParams};
use std::path::PathBuf;
use uuid::Uuid;

/// What the recording loop knew about the frame when it was captured.
#[derive(Debug, Clone)]
pub(crate) struct ScreenshotMeta {
    /// The display was in HDR mode.
    pub captured_in_hdr: bool,
    /// Windows' "SDR content brightness" of that display in nits, when it was in HDR mode.
    pub sdr_white_nits: Option<f32>,
    pub game_name: String,
    pub game_exe: String,
}

/// Writes the screenshot's files into the `Screenshots` folder and adds it to the library.
/// When only the library cannot take it, the error says where the picture is ([`NotListed`]).
/// After any other error nothing is left behind.
pub(crate) fn save_screenshot(
    mut frame: RawFrame,
    meta: &ScreenshotMeta,
    cfg: &AppConfig,
    paths: &LumaClipPaths,
) -> Result<ScreenshotRecord> {
    let id = Uuid::new_v4().to_string();
    let now = Utc::now();
    let dir = lumaclip_core::resolve_storage_layout(&cfg.buffer.clips_dir).screenshots_dir;
    crate::pipeline::ensure_output_folder(&dir, "screenshots")?;

    // Same naming as clips: game, local time, start of the id.
    let stem = format!(
        "{}_{}_{}",
        sanitize_clip_stem(&meta.game_name),
        now.with_timezone(&chrono::Local).format("%Y-%m-%d_%H-%M-%S_%3f"),
        &id[..8]
    );
    let png_path = dir.join(format!("{stem}.png"));
    let original_path: Option<PathBuf> = (meta.captured_in_hdr
        && cfg.screenshots.keep_hdr_original)
        .then(|| dir.join(format!("{stem}.jxr")));

    let (width, height) = (frame.width, frame.height);
    let written = write_still(
        &mut frame,
        meta.captured_in_hdr,
        meta.sdr_white_nits,
        &ToneMapParams::default(),
        &png_path,
        original_path.as_deref(),
    )?;
    drop(frame);
    let original_path = original_path.filter(|_| written.hdr_original_bytes.is_some());

    let record = ScreenshotRecord {
        id,
        // Shown to the user, so local time (`created_at` stays UTC for ordering).
        title: format!(
            "{} — {}",
            meta.game_name,
            now.with_timezone(&chrono::Local).format("%b %d %H:%M:%S")
        ),
        game_name: meta.game_name.clone(),
        game_exe: meta.game_exe.clone(),
        file_path: png_path,
        hdr_original_path: original_path,
        thumbnail_path: None,
        created_at: now,
        width,
        height,
        is_hdr: written.is_hdr,
        peak_nits: written.peak_nits.unwrap_or(0),
        file_size_bytes: written.png_bytes + written.hdr_original_bytes.unwrap_or(0),
        starred: false,
    };

    let added = ClipCatalog::open(&paths.db_file).and_then(|catalog| catalog.insert_screenshot(&record));
    added.with_context(|| {
        let file = record.file_path.display();
        NotListed(format!("The picture is saved as {file}, but the Library could not take it in"))
    })?;
    Ok(record)
}

/// Makes the Library thumbnail of a saved screenshot and records it. Needs FFmpeg, like a
/// clip's thumbnail; without it the screenshot simply has none.
pub(crate) fn make_screenshot_thumbnail(
    record: &ScreenshotRecord,
    cfg: &AppConfig,
    paths: &LumaClipPaths,
) -> Result<PathBuf> {
    let thumb_path = paths.thumbnails_dir.join(format!("{}.webp", record.id));
    generate_image_thumbnail(&record.file_path, &thumb_path, cfg.ffmpeg_path.as_deref())?;
    ClipCatalog::open(&paths.db_file)?.update_screenshot_thumbnail(&record.id, Some(&thumb_path))?;
    Ok(thumb_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumaclip_core::RawPixelFormat;

    fn test_env(tag: &str) -> (PathBuf, AppConfig, LumaClipPaths) {
        let root = std::env::temp_dir().join(format!("lumaclip_shotjob_{tag}_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let paths = LumaClipPaths {
            config_dir: root.clone(),
            data_dir: root.clone(),
            cache_dir: root.clone(),
            default_clips_dir: root.join("Videos"),
            config_file: root.join("config.toml"),
            db_file: root.join("clips.db"),
            ring_file: root.join("ring.luma"),
            thumbnails_dir: root.join("thumbs"),
            previews_dir: root.join("previews"),
        };
        let cfg = AppConfig::default_with_clips_dir(root.join("Videos"));
        (root, cfg, paths)
    }

    fn meta(hdr: bool) -> ScreenshotMeta {
        ScreenshotMeta {
            captured_in_hdr: hdr,
            sdr_white_nits: hdr.then_some(80.0),
            game_name: "Path of Exile 2!!".into(),
            game_exe: "PathOfExile.exe".into(),
        }
    }

    fn sdr_frame() -> RawFrame {
        RawFrame {
            width: 64,
            height: 36,
            format: RawPixelFormat::Bgra8,
            data: (0..64 * 36 * 4).map(|i| (i % 251) as u8).collect(),
        }
    }

    fn hdr_frame() -> RawFrame {
        // Half floats: 1.0, 4.0, 0.5, alpha 0.
        let px: [u8; 8] = [0x00, 0x3C, 0x00, 0x44, 0x00, 0x38, 0x00, 0x00];
        RawFrame {
            width: 16,
            height: 8,
            format: RawPixelFormat::RgbaF16,
            data: px.repeat(16 * 8),
        }
    }

    #[test]
    fn an_sdr_screenshot_lands_in_the_screenshots_folder_and_the_library() {
        let (root, cfg, paths) = test_env("sdr");
        let rec = save_screenshot(sdr_frame(), &meta(false), &cfg, &paths).unwrap();

        let dir = lumaclip_core::resolve_storage_layout(&cfg.buffer.clips_dir).screenshots_dir;
        assert_eq!(rec.file_path.parent().unwrap(), dir);
        assert!(dir.ends_with("LumaClip/Screenshots") || dir.ends_with("LumaClip\\Screenshots"));
        let name = rec.file_path.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("Path_of_Exile_2_") && name.ends_with(".png"), "{name}");
        assert!(name.contains(&rec.id[..8]));
        assert!(rec.file_path.is_file());
        assert_eq!((rec.width, rec.height, rec.is_hdr, rec.peak_nits), (64, 36, false, 0));
        assert!(rec.hdr_original_path.is_none());
        assert_eq!(rec.file_size_bytes, std::fs::metadata(&rec.file_path).unwrap().len());
        assert!(rec.title.starts_with("Path of Exile 2!! — "));

        let stored = ClipCatalog::open(&paths.db_file).unwrap().get_screenshot(&rec.id).unwrap().unwrap();
        assert_eq!(stored.file_path, rec.file_path);
        assert_eq!(stored.game_exe, "PathOfExile.exe");
        // Nothing but the PNG in the folder (no temporary file left).
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_hdr_screenshot_keeps_its_original_unless_the_setting_is_off() {
        let (root, mut cfg, paths) = test_env("hdr");
        let rec = save_screenshot(hdr_frame(), &meta(true), &cfg, &paths).unwrap();
        assert!(rec.is_hdr && rec.peak_nits >= 300, "{rec:?}");
        let original = rec.hdr_original_path.clone().expect("HDR original kept");
        assert_eq!(original.extension().unwrap(), "jxr");
        assert_eq!(original.with_extension("png"), rec.file_path);
        let both = std::fs::metadata(&rec.file_path).unwrap().len() + std::fs::metadata(&original).unwrap().len();
        assert_eq!(rec.file_size_bytes, both);

        cfg.screenshots.keep_hdr_original = false;
        let rec = save_screenshot(hdr_frame(), &meta(true), &cfg, &paths).unwrap();
        assert!(rec.is_hdr && rec.hdr_original_path.is_none());
        assert!(!rec.file_path.with_extension("jxr").exists());

        // The same pixels captured while the display was in SDR are an SDR screenshot.
        cfg.screenshots.keep_hdr_original = true;
        let rec = save_screenshot(hdr_frame(), &meta(false), &cfg, &paths).unwrap();
        assert!(!rec.is_hdr && rec.hdr_original_path.is_none());
        assert_eq!(ClipCatalog::open(&paths.db_file).unwrap().list_screenshots().unwrap().len(), 3);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_screenshot_the_library_cannot_take_keeps_its_files_and_says_where_they_are() {
        let (root, cfg, mut paths) = test_env("nodb");
        // A folder where the library file should be: opening it fails.
        paths.db_file = root.join("db_is_a_folder");
        std::fs::create_dir_all(&paths.db_file).unwrap();
        let err = save_screenshot(hdr_frame(), &meta(true), &cfg, &paths).unwrap_err();
        assert!(err.is::<NotListed>(), "{err:#}");
        let dir = lumaclip_core::resolve_storage_layout(&cfg.buffer.clips_dir).screenshots_dir;
        let files: Vec<PathBuf> =
            std::fs::read_dir(&dir).unwrap().map(|file| file.unwrap().path()).collect();
        assert_eq!(files.len(), 2, "the PNG and the original: {files:?}");
        let png = files.iter().find(|file| file.extension().unwrap() == "png").unwrap();
        assert!(err.to_string().contains(&png.display().to_string()), "{err:#}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_screenshot_gets_a_thumbnail_when_ffmpeg_is_there() {
        let (root, cfg, paths) = test_env("thumb");
        if lumaclip_export::resolve_ffmpeg_binary(cfg.ffmpeg_path.as_deref()).is_err() {
            eprintln!("skipped: no ffmpeg");
            let _ = std::fs::remove_dir_all(&root);
            return;
        }
        let rec = save_screenshot(sdr_frame(), &meta(false), &cfg, &paths).unwrap();
        let thumb = make_screenshot_thumbnail(&rec, &cfg, &paths).unwrap();
        assert!(thumb.is_file() && std::fs::metadata(&thumb).unwrap().len() > 0);
        assert_eq!(thumb.file_name().unwrap().to_string_lossy(), format!("{}.webp", rec.id));
        let stored = ClipCatalog::open(&paths.db_file).unwrap().get_screenshot(&rec.id).unwrap().unwrap();
        assert_eq!(stored.thumbnail_path, Some(thumb));
        let _ = std::fs::remove_dir_all(&root);
    }
}
