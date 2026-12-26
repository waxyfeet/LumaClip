//! What the user does with the screenshots in the Library: naming them, keeping a part of
//! one, and deleting them with Undo. The recorder adds them
//! ([`ClipCatalog::insert_screenshot`]). The picture file itself is never changed.

use crate::db::{is_automatic_title, one_removal_at_a_time, undo_is_over, ClipCatalog, ScreenshotRecord};
use anyhow::Result;
use chrono::{DateTime, Utc};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// The part of a screenshot that is kept, in pixels of the picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PictureCrop {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl PictureCrop {
    /// What of it lies in a picture of this size. `None`: that is all of the picture, or
    /// nothing at all.
    pub fn within(self, width: u32, height: u32) -> Option<Self> {
        let part = Self {
            width: self.width.min(width.saturating_sub(self.x)),
            height: self.height.min(height.saturating_sub(self.y)),
            ..self
        };
        let is_empty = part.width == 0 || part.height == 0;
        let is_all = (part.width, part.height) == (width, height);
        (!is_empty && !is_all).then_some(part)
    }
}

/// A screenshot with what the user did to it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LibraryScreenshot {
    #[serde(flatten)]
    pub shot: ScreenshotRecord,
    /// `None`: all of it.
    pub crop: Option<PictureCrop>,
}

/// Stands in `trashed_at` instead of a time once the files are being removed: Undo comes too
/// late then. If LumaClip ends in the middle of it, the next start goes on.
const GOING: &str = "going";

impl ScreenshotRecord {
    /// Whether the user named it, as with a clip.
    pub fn has_own_name(&self) -> bool {
        !is_automatic_title(&self.title, &self.game_name)
    }
}

/// A screenshot whose delete could not be carried out. It is in the Library again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KeptScreenshot {
    pub title: String,
    pub reason: String,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ScreenshotDeletes {
    /// Ids of those that are gone.
    pub gone: Vec<String>,
    pub kept: Vec<KeptScreenshot>,
}

impl ClipCatalog {
    /// Every one that is out of the Library, whatever became of its files. For a catalogue
    /// that was put back from a copy: that must not delete anything later.
    pub(crate) const SHOW_SCREENSHOTS_AGAIN: &'static str =
        "UPDATE screenshots SET trashed_at = NULL, trash_for_good = NULL WHERE trashed_at IS NOT NULL";

    fn row_to_library_screenshot(r: &rusqlite::Row<'_>) -> rusqlite::Result<LibraryScreenshot> {
        let shot = Self::row_to_screenshot(r)?;
        let crop: Option<String> = r.get("crop_json")?;
        let crop = crop
            .and_then(|json| serde_json::from_str::<PictureCrop>(&json).ok())
            .and_then(|crop| crop.within(shot.width, shot.height));
        Ok(LibraryScreenshot { shot, crop })
    }

    fn screenshots_where(&self, what: &str, id: Option<&str>) -> Result<Vec<LibraryScreenshot>> {
        let columns = Self::SCREENSHOT_COLUMNS;
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {columns}, crop_json FROM screenshots WHERE {what} AND (?1 IS NULL OR id = ?1) \
             ORDER BY created_at DESC"
        ))?;
        let found = stmt.query_map(params![id], Self::row_to_library_screenshot)?;
        Ok(found.collect::<std::result::Result<_, _>>()?)
    }

    /// The screenshots of the Library, newest first.
    pub fn library_screenshots(&self) -> Result<Vec<LibraryScreenshot>> {
        self.screenshots_where("trashed_at IS NULL", None)
    }

    pub fn library_screenshot(&self, id: &str) -> Result<Option<LibraryScreenshot>> {
        Ok(self.screenshots_where("trashed_at IS NULL", Some(id))?.pop())
    }

    /// An empty name takes the user's name back, as with a clip ([`Self::rename_clip`]).
    pub fn rename_screenshot(&self, id: &str, title: &str) -> Result<()> {
        let title = match title.trim() {
            "" => {
                let Some(shot) = self.get_screenshot(id)? else { return Ok(()) };
                crate::db::automatic_title(&shot.game_name, shot.created_at)
            }
            own => own.to_string(),
        };
        self.conn.execute("UPDATE screenshots SET title = ?2 WHERE id = ?1", params![id, title])?;
        Ok(())
    }

    /// Remembers which part of a screenshot is kept (`None`: all of it).
    pub fn crop_screenshot(&self, id: &str, crop: Option<PictureCrop>) -> Result<()> {
        let crop = crop.map(|crop| serde_json::to_string(&crop)).transpose()?;
        self.conn.execute("UPDATE screenshots SET crop_json = ?2 WHERE id = ?1", params![id, crop])?;
        Ok(())
    }

    /// Takes a screenshot out of the Library. Its files stay where they are until
    /// [`Self::finish_screenshot_deletes`]. `for_good`: the user is told that they will not
    /// be in the Recycle Bin. The ones deleted just before wait as long as this one does.
    pub fn begin_screenshot_delete(&self, id: &str, for_good: bool, now: DateTime<Utc>) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        let now = now.to_rfc3339();
        tx.execute(
            "UPDATE screenshots SET trashed_at = ?2, trash_for_good = ?3 WHERE id = ?1 AND trashed_at IS NULL",
            params![id, now, for_good],
        )?;
        tx.execute("UPDATE screenshots SET trashed_at = ?1 WHERE trashed_at <> ?2", params![now, GOING])?;
        tx.commit()?;
        Ok(())
    }

    /// Brings these back, as far as their files are still there. Says how many it brought.
    pub fn undo_screenshot_delete(&self, ids: &[String]) -> Result<usize> {
        self.surely_written(|| {
            let tx = self.conn.unchecked_transaction()?;
            let mut back = 0;
            for id in ids {
                back += tx.execute(
                    "UPDATE screenshots SET trashed_at = NULL, trash_for_good = NULL \
                     WHERE id = ?1 AND trashed_at <> ?2",
                    params![id, GOING],
                )?;
            }
            tx.commit()?;
            Ok(back)
        })
    }

    /// Removes the files of the screenshots whose time for Undo is over. `remove` takes one
    /// file away and is told whether the user knows that it is deleted for good.
    ///
    /// A delete that cannot be carried out is called off, as with a clip: the screenshot is in
    /// the Library again.
    pub fn finish_screenshot_deletes(
        &self,
        now: DateTime<Utc>,
        remove: &mut dyn FnMut(&Path, bool) -> Result<bool>,
    ) -> Result<ScreenshotDeletes> {
        let mut done = ScreenshotDeletes::default();
        for LibraryScreenshot { shot, .. } in self.screenshots_where("trashed_at IS NOT NULL", None)? {
            // The row is read again after that: another round may just have taken this one.
            let _one_at_a_time = one_removal_at_a_time();
            let waiting: Option<(String, Option<bool>)> = self
                .conn
                .query_row(
                    "SELECT trashed_at, trash_for_good FROM screenshots WHERE id = ?1 AND trashed_at IS NOT NULL",
                    params![shot.id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((since, for_good)) = waiting else { continue };
            if !undo_is_over(Self::optional_time(Some(since.clone())), now) {
                continue;
            }
            let taken = self.conn.execute(
                "UPDATE screenshots SET trashed_at = ?3 WHERE id = ?1 AND trashed_at = ?2",
                params![shot.id, since, GOING],
            )?;
            if taken == 0 {
                // The user was faster: it is back already.
                continue;
            }
            match take_files_away(&shot, for_good.unwrap_or(false), remove) {
                Ok(()) => {
                    self.conn.execute("DELETE FROM screenshots WHERE id = ?1", params![shot.id])?;
                    done.gone.push(shot.id);
                }
                Err(reason) => {
                    self.conn.execute(
                        "UPDATE screenshots SET trashed_at = NULL, trash_for_good = NULL WHERE id = ?1",
                        params![shot.id],
                    )?;
                    done.kept.push(KeptScreenshot { title: shot.title, reason });
                }
            }
        }
        Ok(done)
    }
}

/// The picture first: while that is there, the screenshot is. What stays of the rest after
/// that is not worth bringing it back for.
fn take_files_away(
    shot: &ScreenshotRecord,
    for_good: bool,
    remove: &mut dyn FnMut(&Path, bool) -> Result<bool>,
) -> std::result::Result<(), String> {
    let away = || ClipCatalog::unreachable_location(&shot.file_path).map(|place| place.in_words());
    if let Some(away) = away() {
        return Err(away);
    }
    if !ClipCatalog::file_is_gone(&shot.file_path) {
        match remove(&shot.file_path, for_good) {
            Ok(_) => {}
            Err(e) if ClipCatalog::file_is_gone(&shot.file_path) => {
                tracing::warn!("Removed all the same: {} ({e:#})", shot.file_path.display());
            }
            // A drive that was pulled out a moment ago gives all sorts of errors.
            Err(e) => return Err(away().unwrap_or_else(|| format!("{e:#}"))),
        }
    }
    if let Some(original) = shot.hdr_original_path.as_deref().filter(|file| !ClipCatalog::file_is_gone(file)) {
        if let Err(e) = remove(original, for_good) {
            tracing::warn!("The HDR original of a deleted screenshot stays: {e:#}");
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "screenshots_tests.rs"]
mod tests;
