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
/// The names it gets while a save still reads the buffer from before. After a power cut a file
/// can be left under each of them.
const MORE_BUFFER_FILES: [&str; 3] = ["ring-1.luma", "ring-2.luma", "ring-3.luma"];
pub(crate) const BUFFER_BEGINS_WITH: &[u8; 8] = b"LUMA_RNG";
/// The films of "Play the last 10 seconds" in LumaClip's cache folder. LumaClip itself empties
/// it at every start.
const SHORT_FILMS_DIR: &str = "proof";
/// In a folder that recordings are made in: those that LumaClip has given up on, and damaged
/// ones that it has read all it could from. They are the user's, like those that still wait in
/// the folder itself.
const UNSAVED_DIR: &str = "unsaved-recordings";
/// In LumaClip's cache folder: the other folders with recordings, which can have been chosen
/// in the settings before. One on each line.
const RECORDING_FOLDERS_FILE: &str = "unsaved-recordings-folders.txt";

/// Deletes the replay buffer, where the settings say it is and where it is without them, and
/// the short films made from it. Returns what the user should know.
pub(crate) fn remove_last_minutes(user: &UserFolders) -> Vec<String> {
    let mut notes = Vec::new();
    let own_caches = cache_dirs(user);
    let mut folders = own_caches.clone();
    folders.extend(chosen_buffer_dirs(user));

    for folder in &folders {
        let names = std::iter::once(BUFFER_FILE).chain(MORE_BUFFER_FILES);
        for file in names.map(|name| folder.join(name)).filter(|file| is_replay_buffer(file)) {
            if remove_file_with_retry(&file).is_err() {
                notes.push(format!(
                    "The replay buffer with the last minutes of your game could not be deleted: {}",
                    file.display()
                ));
            }
        }
        if is_on_missing_drive(folder) {
            notes.push(format!(
                "The replay buffer is on a drive that is not connected. You can delete it there yourself: {}",
                folder.join(BUFFER_FILE).display()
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
    notes.extend(about_unsaved_recordings(folders, &own_caches));
    notes
}

/// Says where recordings are that LumaClip has not saved, or not all of what is in them. They
/// are in folders that nobody looks into. `folders`: where recordings are made now.
fn about_unsaved_recordings(mut folders: Vec<PathBuf>, own_caches: &[PathBuf]) -> Vec<String> {
    let before: Vec<PathBuf> = own_caches.iter().flat_map(|cache| remembered_folders(cache)).collect();
    for folder in &before {
        if !folders.contains(folder) {
            folders.push(folder.clone());
        }
    }
    let places: Vec<PathBuf> =
        folders.iter().flat_map(|folder| [folder.clone(), folder.join(UNSAVED_DIR)]).collect();
    let places_with = |ending| in_words(places.iter().filter(|place| holds_recording(place, ending)));

    let mut notes = Vec::new();
    if let Some(places) = places_with(".luma") {
        notes.push(format!(
            "Recordings that are not saved yet are still in {places}. LumaClip can try again when you install it again."
        ));
    }
    if let Some(places) = places_with(".luma.damaged") {
        notes.push(format!(
            "Damaged recordings are still in {places}. What LumaClip could read from them is in your clips."
        ));
    }
    if let Some(places) = in_words(before.iter().filter(|folder| is_on_missing_drive(folder))) {
        notes.push(format!(
            "Recordings that are not saved yet may be on a drive that is not connected: {places}"
        ));
    }
    notes
}

/// "A, B and C". `None` when there are none.
fn in_words<'a>(folders: impl Iterator<Item = &'a PathBuf>) -> Option<String> {
    let mut names: Vec<String> = folders.map(|folder| folder.display().to_string()).collect();
    let last = names.pop()?;
    Some(if names.is_empty() { last } else { format!("{} and {last}", names.join(", ")) })
}

/// The folders in [`RECORDING_FOLDERS_FILE`]. Up to 1.2.1 it named the subfolder.
fn remembered_folders(cache: &Path) -> Vec<PathBuf> {
    let text = fs::read_to_string(cache.join(RECORDING_FOLDERS_FILE)).unwrap_or_default();
    text.lines()
        .map(|line| PathBuf::from(line.trim()))
        .filter(|folder| folder.is_absolute())
        .map(|folder| match folder.parent() {
            Some(parent) if folder.ends_with(UNSAVED_DIR) => parent.to_path_buf(),
            _ => folder,
        })
        .collect()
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

fn holds_recording(folder: &Path, ending: &str) -> bool {
    fs::read_dir(folder).into_iter().flatten().flatten().any(|e| {
        let name = e.file_name().to_string_lossy().to_ascii_lowercase();
        name.starts_with("manual_") && name.ends_with(ending)
    })
}
