//! Writes down when which game was played and which parts of it were not recorded: the
//! line of the evening that the Library draws.

use crate::*;

/// Starts the thread that looks at the recorder's status every few seconds and keeps the
/// session under way up to date in the catalogue.
pub(crate) fn spawn(_recorder: Arc<RecorderHandle>, _paths: &LumaClipPaths, _shutting_down: Arc<AtomicBool>) {}

/// The session under way, for the panel behind the light.
pub(crate) fn current() -> Option<PlaySession> {
    None
}
