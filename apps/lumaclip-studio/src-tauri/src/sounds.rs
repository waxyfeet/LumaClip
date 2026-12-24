//! The three sounds of a save: a low note when the key is pressed, a higher one when the
//! clip is safe, two knocks when there was nothing to save.

use crate::commands::shell::SoundKind;

/// Plays a sound without waiting for it. `volume`: 0 to 100.
pub(crate) fn play(_kind: SoundKind, _volume: u8) {}
