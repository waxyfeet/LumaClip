//! What LumaClip must not leave behind when it goes: the last minutes of picture and
//! microphone. Clips, settings and the catalogue stay.

use crate::files::{remove_file_if_exists, remove_file_with_retry};
use crate::folders::UserFolders;
use crate::*;
use std::fs;
use std::io::Read;

/// The replay buffer's file and how it begins, as `lumaclip-buffer` writes it. A file of that
/// name with something else in it is not LumaClip's.
pub(crate) const BUFFER_FILE: &str = "ring.luma";
pub(crate) const BUFFER_BEGINS_WITH: &[u8; 8] = b"LUMA_RNG";
/// The films of "Play the last 10 seconds" in LumaClip's cache folder. LumaClip itself empties
/// it at every start.
const SHORT_FILMS_DIR: &str = "proof";
/// Recordings that were cut off, or that could not be saved yet. They are the user's.
const UNSAVED_DIR: &str = "unsaved-recordings";

/// Deletes the replay buffer, where the settings say it is and where it is without them, and
/// the short films made from it. Returns what the user should know.
pub(crate) fn remove_last_minutes(user: &UserFolders) -> Vec<String> {
    let mut notes = Vec::new();
    let own_caches = cache_dirs(user);
    let mut folders = own_caches.clone();
    folders.extend(chosen_buffer_dirs(user));

    for folder in &folders {
        let file = folder.join(BUFFER_FILE);
        if is_replay_buffer(&file) {
            if remove_file_with_retry(&file).is_err() {
                notes.push(format!(
                    "The replay buffer with the last minutes of your game could not be deleted: {}",
                    file.display()
                ));
            }
        } else if is_on_missing_drive(folder) {
            notes.push(format!(
                "The replay buffer is on a drive that is not connected. You can delete it there yourself: {}",
                file.display()
            ));
        }
    }
    for cache in &own_caches {
        let films = cache.join(SHORT_FILMS_DIR);
        for entry in fs::read_dir(&films).into_iter().flatten().flatten() {
            if entry.file_type().is_ok_and(|t| t.is_file()) {
                let _ = remove_file_if_exists(&entry.path());
            }
        }
        let _ = fs::remove_dir(&films);
    }
    if let Some(folder) = folders.iter().find(|folder| holds_unsaved_recording(folder)) {
        notes.push(format!(
            "A recording that was not saved yet is still in {}. LumaClip can save it if you install it again.",
            folder.display()
        ));
    }
    notes
}

/// LumaClip's cache folder, and the one it uses when that cannot be written to.
fn cache_dirs(user: &UserFolders) -> Vec<PathBuf> {
    let Some(local) = &user.local else { return Vec::new() };
    let base = local.join(r"LumaClip\LumaClip");
    vec![base.join("cache"), base.join(r"data\cache")]
}

/// The folder picked for the buffer in LumaClip's settings, if one was.
fn chosen_buffer_dirs(user: &UserFolders) -> Vec<PathBuf> {
    let files = [
        user.roaming.as_ref().map(|dir| dir.join(r"LumaClip\LumaClip\config\config.toml")),
        user.local.as_ref().map(|dir| dir.join(r"LumaClip\LumaClip\data\config\config.toml")),
    ];
    let mut dirs: Vec<PathBuf> = Vec::new();
    for file in files.into_iter().flatten() {
        let dir = fs::read_to_string(file).ok().and_then(|text| buffer_dir_in_settings(&text));
        dirs.extend(dir.filter(|dir| dir.is_absolute() && !dirs.contains(dir)));
    }
    dirs
}

pub(crate) fn buffer_dir_in_settings(text: &str) -> Option<PathBuf> {
    let settings: toml::Table = text.parse().ok()?;
    let dir = settings.get("buffer")?.get("ring_dir")?.as_str()?;
    (!dir.is_empty()).then(|| PathBuf::from(dir))
}

fn is_replay_buffer(file: &Path) -> bool {
    let mut begins_with = [0u8; 8];
    fs::File::open(file)
        .and_then(|mut f| f.read_exact(&mut begins_with))
        .is_ok_and(|()| &begins_with == BUFFER_BEGINS_WITH)
}

fn is_on_missing_drive(folder: &Path) -> bool {
    folder.ancestors().last().is_some_and(|drive| !drive.exists())
}

fn holds_unsaved_recording(folder: &Path) -> bool {
    [folder.to_path_buf(), folder.join(UNSAVED_DIR)].iter().any(|dir| {
        fs::read_dir(dir).into_iter().flatten().flatten().any(|e| {
            let name = e.file_name().to_string_lossy().to_ascii_lowercase();
            name.starts_with("manual_") && name.ends_with(".luma")
        })
    })
}
