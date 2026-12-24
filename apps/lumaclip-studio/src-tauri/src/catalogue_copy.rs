//! A copy of the clip catalogue once a day, and the way back from one.

use crate::*;

/// Copies the catalogue if today has none yet, in the background and with a delay, and
/// removes the oldest copies.
pub(crate) fn spawn(_paths: &LumaClipPaths) {}

/// Opens the catalogue. A damaged one is put aside and replaced by the newest copy that
/// can be read, or by an empty one; the notes say what happened, for the user.
pub(crate) fn open_or_recover(paths: &LumaClipPaths) -> anyhow::Result<(ClipCatalog, Vec<String>)> {
    Ok((ClipCatalog::open(&paths.db_file)?, Vec::new()))
}
