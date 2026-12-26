//! Commands for the screenshots: the list, their names, the part that is kept, copying one,
//! and deleting with Undo. The picture file itself is never changed.

use super::exports::show_in_explorer;
use super::library::{in_background, with_catalogue};
use crate::events::RecorderEventPayload;
use crate::jobs::copies::{Copies, Facts};
use crate::jobs::files::Unfinished;
use crate::jobs::part::as_file_name;
use crate::*;
use anyhow::{anyhow, bail, Context};
use chrono::{DateTime, Local, Utc};
use lumaclip_core::{LibraryScreenshot, PictureCrop, ScreenshotDeletes, ScreenshotRecord, UNDO_SECS};
use lumaclip_daemon::recycle::{self, Bins};
use lumaclip_export::{copy_files_to_clipboard, copy_png_and_dib_to_clipboard, copy_to_share, SharedPicture};
use std::time::Duration;

/// A screenshot as the window shows it.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct Screenshot {
    #[serde(flatten)]
    pub(crate) screenshot: LibraryScreenshot,
    /// The size of the picture alone, without the HDR original.
    pub(crate) picture_bytes: u64,
    /// The HDR original is there.
    pub(crate) has_original: bool,
}

/// The screenshots, newest first. One whose drive is away, or whose file somebody has moved,
/// is left out, and is in the list again when the file is back.
#[tauri::command]
pub(crate) async fn list_screenshots(state: State<'_, StudioState>) -> Result<Vec<Screenshot>, String> {
    let listed = with_catalogue(&state, |db| db.library_screenshots()).await?;
    in_background(move || Ok(those_that_are_there(listed))).await
}

fn those_that_are_there(listed: Vec<LibraryScreenshot>) -> Vec<Screenshot> {
    let files: Vec<_> = listed.iter().map(|s| (s.shot.id.clone(), s.shot.file_path.clone())).collect();
    // Asks about each folder once: with a drive that is switched off every file takes long.
    let away = unreachable_clips(&files);
    let size = |file: &Path| std::fs::metadata(file).ok().filter(|meta| meta.is_file()).map(|meta| meta.len());
    listed
        .into_iter()
        .filter(|s| !away.contains_key(&s.shot.id))
        .filter_map(|screenshot| {
            Some(Screenshot {
                picture_bytes: size(&screenshot.shot.file_path)?,
                has_original: screenshot.shot.hdr_original_path.as_deref().is_some_and(|file| size(file).is_some()),
                screenshot,
            })
        })
        .collect()
}

/// An empty name takes the user's name back.
#[tauri::command]
pub(crate) async fn rename_screenshot(state: State<'_, StudioState>, id: String, title: String) -> Result<(), String> {
    validate_safe_id(&id, "screenshot id")?;
    with_catalogue(&state, move |db| db.rename_screenshot(&id, &title)).await
}

/// Remembers which part of the picture is kept; `null`: all of it.
#[tauri::command]
pub(crate) async fn crop_screenshot(
    state: State<'_, StudioState>,
    id: String,
    crop: Option<PictureCrop>,
) -> Result<(), String> {
    validate_safe_id(&id, "screenshot id")?;
    with_catalogue(&state, move |db| {
        // Also of one that has just been deleted: Undo brings it back as it was last.
        let Some(shot) = db.get_screenshot(&id)? else { return Ok(()) };
        db.crop_screenshot(&id, crop.and_then(|crop| crop.within(shot.width, shot.height)))
    })
    .await
}

async fn screenshot(state: &StudioState, id: String) -> Result<ScreenshotRecord, String> {
    validate_safe_id(&id, "screenshot id")?;
    let found = with_catalogue(state, move |db| db.library_screenshot(&id)).await?;
    found.map(|found| found.shot).ok_or_else(|| "This screenshot is not in the Library any more.".into())
}

/// What is on the clipboard now.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub(crate) struct CopiedPicture {
    pub(crate) bytes: u64,
    /// The PNG would not have fitted into Discord.
    pub(crate) as_jpeg: bool,
}

/// Puts a screenshot, or the part `crop` of it, on the clipboard: as it was taken if Discord
/// takes that much, otherwise as a file that fits.
#[tauri::command]
pub(crate) async fn copy_screenshot(
    state: State<'_, StudioState>,
    id: String,
    crop: Option<PictureCrop>,
) -> Result<CopiedPicture, String> {
    let shot = screenshot(&state, id).await?;
    let config = load_config_for(&state.paths)?;
    in_background(move || {
        let ready = ready_to_copy(&shot, crop, &config)?;
        let copied = match &ready {
            Ready::Picture { png, bmp } => copy_png_and_dib_to_clipboard(png, bmp),
            Ready::File { path, .. } => copy_files_to_clipboard(&[path]),
        };
        copied.map_err(|e| {
            tracing::warn!("A screenshot did not get onto the clipboard: {e:#}");
            anyhow!("Another program is using the clipboard. Try again.")
        })?;
        Ok(match ready {
            Ready::Picture { png, .. } => CopiedPicture { bytes: png.len() as u64, as_jpeg: false },
            Ready::File { bytes, .. } => CopiedPicture { bytes, as_jpeg: true },
        })
    })
    .await
}

enum Ready {
    Picture { png: Vec<u8>, bmp: Vec<u8> },
    /// In the folder of the copies for Discord, which are deleted some time after their
    /// last use.
    File { path: PathBuf, bytes: u64 },
}

fn ready_to_copy(shot: &ScreenshotRecord, crop: Option<PictureCrop>, config: &AppConfig) -> anyhow::Result<Ready> {
    if !shot.file_path.is_file() {
        match ClipCatalog::unreachable_location(&shot.file_path) {
            Some(place) => bail!("{}", place.in_words()),
            None => bail!("The file is not there any more: {}", shot.file_path.display()),
        }
    }
    let limit_mb = config.upload.default_discord_limit_mb;
    let crop = crop.and_then(|crop| crop.within(shot.width, shot.height));
    let name = file_name_of(shot);
    let copies = Copies::within(&resolve_storage_layout(&config.buffer.clips_dir).exports_dir);
    let made_of = serde_json::json!(["screenshot", shot.id, name, crop, limit_mb]).to_string();
    let copy = match copies.find(&made_of) {
        Some(copy) => copy,
        None => {
            let most = u64::from(limit_mb.max(1)) * 1_000_000;
            let jpeg = match copy_to_share(&shot.file_path, crop, most, config.ffmpeg_path.as_deref())? {
                SharedPicture::AsTaken { png, bmp } => return Ok(Ready::Picture { png, bmp }),
                SharedPicture::Jpeg(jpeg) => jpeg,
            };
            let no_place = || format!("The copy could not be written to {}", copies.folder().display());
            std::fs::create_dir_all(copies.folder()).with_context(no_place)?;
            let file = Unfinished::making(copies.folder());
            std::fs::write(file.path(), &jpeg).with_context(no_place)?;
            let (width, height) = crop.map_or((shot.width, shot.height), |crop| (crop.width, crop.height));
            let facts = Facts {
                file_size_bytes: jpeg.len() as u64,
                width,
                height,
                fps: 0,
                notes: Vec::new(),
            };
            copies.keep(file, &format!("{name}.jpg"), &made_of, facts).with_context(no_place)?
        }
    };
    Ok(Ready::File { path: copies.path(&copy), bytes: copy.file_size_bytes })
}

/// The name that the user gave it, else the game and when it was, as for a clip.
fn file_name_of(shot: &ScreenshotRecord) -> String {
    let own = if shot.has_own_name() { as_file_name(&shot.title) } else { String::new() };
    if !own.is_empty() {
        return own;
    }
    let game = as_file_name(&shot.game_name);
    let at = shot.created_at.with_timezone(&Local).format("%Y-%m-%d %H-%M-%S");
    format!("{} {at}", if game.is_empty() { "Screenshot" } else { &game })
}

#[tauri::command]
pub(crate) async fn show_screenshot_in_folder(state: State<'_, StudioState>, id: String) -> Result<(), String> {
    let shot = screenshot(&state, id).await?;
    tokio::task::spawn_blocking(move || show_in_explorer(&existing_file(&shot.file_path.to_string_lossy())?))
        .await
        .map_err(|e| e.to_string())?
}

/// Opens the untouched HDR capture with whatever program Windows has for it.
#[tauri::command]
pub(crate) async fn open_hdr_original(state: State<'_, StudioState>, id: String) -> Result<(), String> {
    let shot = screenshot(&state, id).await?;
    tokio::task::spawn_blocking(move || {
        let original = shot.hdr_original_path.ok_or("This screenshot has no HDR original.")?;
        let file = original.to_string_lossy();
        existing_file(&file)?;
        // Nothing but a picture is opened, whatever the catalogue says.
        if !original.extension().is_some_and(|ending| ending.eq_ignore_ascii_case("jxr")) {
            return Err(format!("{file} is not an HDR original."));
        }
        open_url_shell(&file).map_err(|e| {
            tracing::warn!("The HDR original did not open: {e:#}");
            "No program on this PC opens JPEG XR pictures (.jxr). The Photos app of Windows 11 does.".to_string()
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// For the notice with Undo.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct ScreenshotGoing {
    /// How long Undo is offered, for the ones deleted just before as well; then the files go.
    pub(crate) undo_secs: u32,
    /// It will not be in the Recycle Bin.
    pub(crate) for_good: bool,
}

/// Takes a screenshot out of the Library now, and moves its files to the Recycle Bin when
/// the time for Undo is over.
#[tauri::command]
pub(crate) async fn delete_screenshot(
    app: AppHandle,
    state: State<'_, StudioState>,
    id: String,
) -> Result<ScreenshotGoing, String> {
    let shot = screenshot(&state, id).await?;
    let paths = state.paths.clone();
    in_background(move || {
        let mut bins = Bins::default();
        let going = begin_delete(&paths, &shot, &mut |file| bins.turns_away(file).is_some())?;
        finish_when_undo_is_over(app, paths);
        Ok(going)
    })
    .await
}

fn begin_delete(
    paths: &LumaClipPaths,
    shot: &ScreenshotRecord,
    goes_for_good: &mut dyn FnMut(&Path) -> bool,
) -> anyhow::Result<ScreenshotGoing> {
    if let Some(place) = ClipCatalog::unreachable_location(&shot.file_path) {
        bail!("{}", place.in_words());
    }
    let files = std::iter::once(&shot.file_path).chain(&shot.hdr_original_path).filter(|file| file.is_file());
    // Both are asked about: they go into the same bin.
    let for_good = files.fold(false, |for_good, file| goes_for_good(file) || for_good);
    let catalog = ClipCatalog::open(&paths.db_file)?;
    catalog.begin_screenshot_delete(&shot.id, for_good, Utc::now())?;
    Ok(ScreenshotGoing { undo_secs: UNDO_SECS, for_good })
}

/// As with clips: when LumaClip is quit before that, or the catalogue cannot be written, the
/// next start does it ([`finish_old_deletes`]).
fn finish_when_undo_is_over(app: AppHandle, paths: LumaClipPaths) {
    // The window counts from when it has the answer, and its Undo takes a moment to arrive.
    const TRIES: [u32; 3] = [UNDO_SECS + 2, 30, 300];
    // One that was deleted a little later has a try of its own, a little later: this one
    // leaves it alone, or its files would go in the moment in which Undo ends.
    const NOT_THE_NEXT: chrono::Duration = chrono::Duration::seconds(1);
    let finish = move || {
        for secs in TRIES {
            std::thread::sleep(Duration::from_secs(secs.into()));
            match finish_deletes(&paths, Utc::now() - NOT_THE_NEXT, &mut recycle::remove_as_told) {
                Ok(done) => {
                    if !done.kept.is_empty() {
                        let _ = app.emit("recorder-event", RecorderEventPayload::ScreenshotsKept { kept: done.kept });
                    }
                    return;
                }
                Err(e) => tracing::warn!("Could not finish the delete of a screenshot: {e:#}"),
            }
        }
    };
    if let Err(e) = std::thread::Builder::new().name("lumaclip-delete".into()).spawn(finish) {
        tracing::warn!("The files of deleted screenshots go at the next start: {e}");
    }
}

/// Those whose time for Undo is over by `now`. What the Library had made of them goes, too.
fn finish_deletes(
    paths: &LumaClipPaths,
    now: DateTime<Utc>,
    remove: &mut dyn FnMut(&Path, bool) -> anyhow::Result<bool>,
) -> anyhow::Result<ScreenshotDeletes> {
    let done = ClipCatalog::open(&paths.db_file)?.finish_screenshot_deletes(now, remove)?;
    for id in done.gone.iter().filter(|id| is_safe_id(id)) {
        let _ = std::fs::remove_file(paths.thumbnails_dir.join(format!("{id}.webp")));
    }
    Ok(done)
}

/// Deletes whose time for Undo ended while LumaClip was not running.
pub(super) fn finish_old_deletes(paths: &LumaClipPaths) {
    match finish_deletes(paths, Utc::now(), &mut recycle::remove_as_told) {
        Ok(done) if done == ScreenshotDeletes::default() => {}
        Ok(done) => tracing::info!(
            "Deletes from before this start: {} screenshot(s) gone, {} back in the Library",
            done.gone.len(),
            done.kept.len()
        ),
        Err(e) => tracing::warn!("Could not finish deletes of screenshots from before this start: {e:#}"),
    }
}

/// Brings these back, unless their time for Undo is over; says how many it brought.
#[tauri::command]
pub(crate) async fn undo_delete_screenshots(state: State<'_, StudioState>, ids: Vec<String>) -> Result<u32, String> {
    with_catalogue(&state, move |db| Ok(db.undo_screenshot_delete(&ids)? as u32)).await
}

#[cfg(test)]
#[path = "pictures_tests.rs"]
mod tests;
