//! The folder "For Discord": copies that have been made to fit, and the small list by which
//! LumaClip knows its own. What is not on that list belongs to the user.

use super::files::{remove, rename, Unfinished};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Inside the exports folder.
const FOLDER: &str = "For Discord";
const LIST: &str = ".copies.json";
/// A copy is kept for this long after it was last copied or posted. The window's settings
/// name this number, too.
const KEPT_DAYS: u64 = 14;

/// One at a time: the list is read, changed and written.
static LIST_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Copy {
    /// Its name in the folder.
    file: String,
    pub(crate) file_size_bytes: u64,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) fps: u32,
    /// What there is to say about it, whenever it is used.
    #[serde(default)]
    pub(crate) notes: Vec<String>,
    /// The clip, the part of it and the size it was made to fit, as text. The same again
    /// takes this copy.
    made_of: String,
    used_ms: u64,
}

/// What came out: see [`Copy`].
pub(crate) struct Facts {
    pub(crate) file_size_bytes: u64,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) fps: u32,
    pub(crate) notes: Vec<String>,
}

pub(crate) struct Copies {
    folder: PathBuf,
}

impl Copies {
    pub(crate) fn within(exports_dir: &Path) -> Self {
        Self { folder: exports_dir.join(FOLDER) }
    }

    pub(crate) fn folder(&self) -> &Path {
        &self.folder
    }

    pub(crate) fn path(&self, copy: &Copy) -> PathBuf {
        self.folder.join(&copy.file)
    }

    /// Whether the file is still the one that was made.
    pub(crate) fn is_there(&self, copy: &Copy) -> bool {
        std::fs::metadata(self.path(copy)).is_ok_and(|meta| meta.is_file() && meta.len() == copy.file_size_bytes)
    }

    fn list(&self) -> Vec<Copy> {
        let list = std::fs::read(self.folder.join(LIST)).unwrap_or_default();
        let mut copies: Vec<Copy> = serde_json::from_slice(&list).unwrap_or_default();
        // The list only names files that lie beside it.
        copies.retain(|copy| Path::new(&copy.file).file_name().is_some_and(|name| name == copy.file.as_str()));
        copies
    }

    /// Changes the list. That this fails is no reason to fail a job: the copy is there.
    fn change<T>(&self, change: impl FnOnce(&mut Vec<Copy>) -> T) -> T {
        let _lock = LIST_LOCK.lock();
        let mut copies = self.list();
        let before = copies.clone();
        let done = change(&mut copies);
        if copies != before {
            let (new, list) = (self.folder.join(format!("{LIST}.new")), self.folder.join(LIST));
            let written = serde_json::to_vec_pretty(&copies)
                .map_err(std::io::Error::from)
                .and_then(|text| std::fs::write(&new, text))
                .and_then(|()| rename(&new, &list));
            if let Err(e) = written {
                tracing::warn!("The list of copies in '{}' could not be written: {e}", self.folder.display());
            }
        }
        done
    }

    /// The copy that was made of the same before, if it is still there.
    pub(crate) fn find(&self, made_of: &str) -> Option<Copy> {
        self.change(|copies| {
            let copy = copies.iter_mut().find(|copy| copy.made_of == made_of && self.is_there(copy))?;
            copy.used_ms = now_ms().max(copy.used_ms + 1);
            Some(copy.clone())
        })
    }

    /// Gives a finished copy its name (with its ending) and puts it on the list.
    pub(crate) fn keep(&self, file: Unfinished, name: &str, made_of: &str, facts: Facts) -> std::io::Result<Copy> {
        let place = file.keep_as(&self.folder, name)?;
        let copy = Copy {
            file: place.file_name().unwrap_or_default().to_string_lossy().into_owned(),
            file_size_bytes: facts.file_size_bytes,
            width: facts.width,
            height: facts.height,
            fps: facts.fps,
            notes: facts.notes,
            made_of: made_of.into(),
            used_ms: now_ms(),
        };
        self.change(|copies| {
            // Under this name the user had taken one away.
            copies.retain(|c| c.file != copy.file);
            copies.push(copy.clone());
        });
        Ok(copy)
    }

    /// Deletes a copy that was made for nothing, unless somebody has used it since: it can
    /// be on the clipboard.
    pub(crate) fn remove(&self, copy: &Copy) {
        self.change(|copies| {
            let known = copies.len();
            copies.retain(|c| c != copy);
            if copies.len() < known && self.is_there(copy) {
                remove(&self.path(copy));
            }
        });
    }

    /// Deletes the copies that nobody has copied or posted for [`KEPT_DAYS`], for the start
    /// of LumaClip. Only files from the list, and only if they are still as they were made.
    /// One that a job of this run has put on the clipboard was used just now, so it stays.
    pub(crate) fn remove_old(&self, now_ms: u64) {
        if !self.folder.join(LIST).is_file() {
            return;
        }
        let old = self.change(|copies| {
            let (old, kept): (Vec<_>, Vec<_>) = std::mem::take(copies)
                .into_iter()
                .filter(|copy| self.is_there(copy))
                .partition(|copy| copy.used_ms.saturating_add(KEPT_DAYS * 24 * 60 * 60 * 1000) <= now_ms);
            // Still under the lock: nobody can take one of them up again.
            old.iter().for_each(|copy| remove(&self.path(copy)));
            *copies = kept;
            copies.extend(old.iter().filter(|copy| self.is_there(copy)).cloned());
            old.len()
        });
        if old > 0 {
            tracing::info!("{old} copies for Discord were older than {KEPT_DAYS} days and are gone");
        }
    }
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    const DAY_MS: u64 = 24 * 60 * 60 * 1000;

    struct Exports(PathBuf);

    impl Exports {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("lumaclip_copies_{}", Uuid::new_v4()));
            std::fs::create_dir_all(dir.join(FOLDER)).unwrap();
            Self(dir)
        }

        fn copies(&self) -> Copies {
            Copies::within(&self.0)
        }

        fn make(&self, name: &str, made_of: &str) -> Copy {
            let copies = self.copies();
            let file = Unfinished::making(copies.folder());
            std::fs::write(file.path(), made_of).unwrap();
            let facts = Facts {
                file_size_bytes: made_of.len() as u64,
                width: 1920,
                height: 1080,
                fps: 60,
                notes: Vec::new(),
            };
            copies.keep(file, &format!("{name}.mp4"), made_of, facts).unwrap()
        }

        fn files(&self) -> Vec<String> {
            let mut files: Vec<String> = std::fs::read_dir(self.0.join(FOLDER))
                .unwrap()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|name| name != LIST)
                .collect();
            files.sort();
            files
        }
    }

    impl Drop for Exports {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_same_again_takes_the_copy_that_is_there() {
        let exports = Exports::new();
        let copy = exports.make("Boss", "clip a, 20 MB");
        let found = exports.copies().find("clip a, 20 MB").unwrap();
        assert_eq!((found.file.as_str(), found.width), ("Boss.mp4", 1920));
        assert!(found.used_ms >= copy.used_ms);
        assert_eq!(exports.copies().find("clip a, 50 MB"), None);
        // Another copy of the clip gets a name of its own.
        assert_eq!(exports.make("Boss", "clip a, 50 MB").file, "Boss (2).mp4");

        // Somebody has put another file in its place, or taken it away.
        std::fs::write(exports.copies().path(&copy), "something else entirely").unwrap();
        assert_eq!(exports.copies().find("clip a, 20 MB"), None);
        std::fs::remove_file(exports.copies().path(&copy)).unwrap();
        assert_eq!(exports.copies().find("clip a, 20 MB"), None);
    }

    #[test]
    fn copies_go_after_fourteen_days_without_use_and_nothing_else_does() {
        let exports = Exports::new();
        exports.make("Old", "old");
        exports.make("Used again", "used again");
        exports.make("Changed", "changed");
        let folder = exports.0.join(FOLDER);
        std::fs::write(folder.join("Mine.mp4"), "the user's own").unwrap();
        std::fs::write(folder.join("Changed.mp4"), "cut with another program").unwrap();

        let made = now_ms();
        exports.copies().change(|copies| copies.iter_mut().for_each(|c| c.used_ms = made - 13 * DAY_MS));
        exports.copies().remove_old(made);
        assert_eq!(exports.files(), ["Changed.mp4", "Mine.mp4", "Old.mp4", "Used again.mp4"]);

        exports.copies().find("used again").unwrap();
        exports.copies().remove_old(made + DAY_MS);
        assert_eq!(exports.files(), ["Changed.mp4", "Mine.mp4", "Used again.mp4"]);
        let left: Vec<String> = exports.copies().list().into_iter().map(|c| c.file).collect();
        assert_eq!(left, ["Used again.mp4"], "what is no longer ours is off the list");
    }

    #[test]
    fn a_list_that_is_broken_or_names_other_folders_deletes_nothing() {
        let exports = Exports::new();
        std::fs::write(exports.0.join("Important.mp4"), "outside").unwrap();
        let list = exports.0.join(FOLDER).join(LIST);
        std::fs::write(&list, "{ half").unwrap();
        exports.copies().remove_old(u64::MAX);
        let copy = |file: &str| Copy {
            file: file.into(),
            file_size_bytes: "outside".len() as u64,
            width: 0,
            height: 0,
            fps: 0,
            notes: Vec::new(),
            made_of: String::new(),
            used_ms: 0,
        };
        let evil = [copy("../Important.mp4"), copy(exports.0.join("Important.mp4").to_str().unwrap()), copy("..")];
        std::fs::write(&list, serde_json::to_vec(&evil).unwrap()).unwrap();
        exports.copies().remove_old(u64::MAX);
        assert!(exports.0.join("Important.mp4").is_file());
        // No list, no folder: nothing to do, and nothing is made.
        let elsewhere = Copies::within(&exports.0.join("not there"));
        elsewhere.remove_old(u64::MAX);
        assert!(!elsewhere.folder().exists());
    }

    #[test]
    fn a_copy_that_was_made_for_nothing_goes_unless_somebody_has_used_it() {
        let exports = Exports::new();
        let copy = exports.make("Boss", "clip a");
        exports.copies().remove(&copy);
        assert!(exports.files().is_empty() && exports.copies().list().is_empty());

        let copy = exports.make("Boss", "clip a");
        exports.copies().find("clip a").unwrap();
        exports.copies().remove(&copy);
        assert_eq!(exports.files(), ["Boss.mp4"]);
    }
}
