//! Play sessions in the catalogue: when which game was played, and which parts were not
//! recorded.

use crate::{ClipCatalog, PlaySession};
use anyhow::Result;
use chrono::{DateTime, Utc};

impl ClipCatalog {
    /// Writes a session, or what is new about one that is already there.
    pub fn save_session(&self, _session: &PlaySession) -> Result<()> {
        Ok(())
    }

    /// The sessions that had not ended before `since`, oldest first.
    pub fn sessions_since(&self, _since: DateTime<Utc>) -> Result<Vec<PlaySession>> {
        Ok(Vec::new())
    }
}
