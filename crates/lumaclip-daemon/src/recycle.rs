//! Moving files to the Windows Recycle Bin.

use anyhow::Result;
use std::path::{Path, PathBuf};

/// What became of a file that was to be removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Removal {
    /// In the Recycle Bin, from where Windows can put it back.
    Recycled,
    /// Deleted for good: the drive has no Recycle Bin, or the caller asked for that.
    Deleted,
    /// It was not there any more.
    AlreadyGone,
}

/// Whether files on the drive of `path` go to a Recycle Bin when they are deleted (memory
/// cards, many USB drives and network shares have none, and the user can switch it off).
pub fn has_recycle_bin(_path: &Path) -> bool {
    false
}

/// Moves `path` to the Recycle Bin. A file that cannot go there is left alone and is an
/// error: deleting it for good is another decision ([`delete_for_good`]).
pub fn to_recycle_bin(_path: &Path) -> Result<Removal> {
    anyhow::bail!("the Recycle Bin is not connected yet")
}

/// Deletes `path` for good.
pub fn delete_for_good(path: &Path) -> Result<Removal> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(Removal::Deleted),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Removal::AlreadyGone),
        Err(e) => Err(e.into()),
    }
}

/// The files of a batch and what became of each.
pub type Removals = Vec<(PathBuf, Result<Removal>)>;
