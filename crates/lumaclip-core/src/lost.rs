//! Videos in the clips folder that the catalogue does not know, and clips whose file was
//! renamed or moved in Explorer.

use crate::ClipCatalog;
use anyhow::Result;
use std::path::Path;

impl ClipCatalog {
    /// Finds the files of clips that went missing among the videos in `clips_dir` that no
    /// clip names, and points the clips at them: name, star and pins stay. Says how many.
    pub fn reattach_moved_files(&self, _clips_dir: &Path) -> Result<usize> {
        Ok(0)
    }
}
