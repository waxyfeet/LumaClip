//! Play sessions in the catalogue: when which game was played, and which parts were not
//! recorded.

use crate::{ClipCatalog, PlaySession};
use anyhow::Result;
use chrono::{DateTime, TimeDelta, Utc};
use rusqlite::params;

/// A shorter one is worth a line only with a clip: a game that was closed again at once, a
/// launcher that was taken for a game.
const SHORTEST_SESSION: TimeDelta = TimeDelta::seconds(60);
const KEPT_FOR: TimeDelta = TimeDelta::days(400);
/// What a game left in the replay buffer can still be saved after it has closed. A clip
/// from that time belongs to the session.
const SAVED_AFTERWARDS: TimeDelta = TimeDelta::minutes(10);

impl ClipCatalog {
    /// Writes a session, or what is new about one that is already there.
    pub fn save_session(&self, session: &PlaySession) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO play_sessions (id, game_name, game_exe, started_at, ended_at, gaps_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                session.id,
                session.game_name,
                session.game_exe,
                session.started_at.to_rfc3339(),
                session.ended_at.to_rfc3339(),
                serde_json::to_string(&session.gaps)?,
            ],
        )?;
        Ok(())
    }

    /// The sessions that had not ended before `since`, oldest first.
    pub fn sessions_since(&self, since: DateTime<Utc>) -> Result<Vec<PlaySession>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, game_name, game_exe, started_at, ended_at, gaps_json FROM play_sessions
             WHERE ended_at >= ?1 ORDER BY started_at",
        )?;
        let rows = stmt.query_map(params![since.to_rfc3339()], |r| {
            let text = |column| r.get::<_, String>(column);
            Ok((text(0)?, text(1)?, text(2)?, text(3)?, text(4)?, text(5)?))
        })?;
        let mut sessions = Vec::new();
        for row in rows {
            let (id, game_name, game_exe, started_at, ended_at, gaps) = row?;
            let (Ok(started_at), Ok(ended_at)) = (
                DateTime::parse_from_rfc3339(&started_at),
                DateTime::parse_from_rfc3339(&ended_at),
            ) else {
                tracing::warn!("Skipping an unreadable play session in the catalogue: {id}");
                continue;
            };
            sessions.push(PlaySession {
                id,
                game_name,
                game_exe,
                started_at: started_at.to_utc(),
                ended_at: ended_at.to_utc(),
                // A line without its gaps is better than none.
                gaps: serde_json::from_str(&gaps).unwrap_or_default(),
            });
        }
        Ok(sessions)
    }

    /// Writes a session for the last time, or forgets it when it was too short to be worth
    /// a line. Says whether it was kept.
    pub fn end_session(&self, session: &PlaySession) -> Result<bool> {
        self.save_session(session)?;
        let keep = self.is_worth_a_line(session)?;
        if !keep {
            self.forget_session(&session.id)?;
        }
        Ok(keep)
    }

    /// For the start of the program: forgets old sessions, and the short ones that nobody
    /// ended because LumaClip crashed or was quit. A longer one from then simply ended when
    /// it was last written. Says how many went.
    pub fn tidy_sessions(&self, now: DateTime<Utc>) -> Result<usize> {
        let mut forgotten = self.conn.execute(
            "DELETE FROM play_sessions WHERE ended_at < ?1",
            params![(now - KEPT_FOR).to_rfc3339()],
        )?;
        for session in self.sessions_since(DateTime::UNIX_EPOCH)? {
            if !self.is_worth_a_line(&session)? {
                self.forget_session(&session.id)?;
                forgotten += 1;
            }
        }
        Ok(forgotten)
    }

    fn forget_session(&self, id: &str) -> Result<()> {
        self.conn.execute("DELETE FROM play_sessions WHERE id = ?1", params![id])?;
        Ok(())
    }

    fn is_worth_a_line(&self, session: &PlaySession) -> Result<bool> {
        if session.ended_at - session.started_at >= SHORTEST_SESSION {
            return Ok(true);
        }
        // Not by the name alone: it can be the title of the window, which changes.
        let has_a_clip = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM clips
                 WHERE (game_exe = ?1 COLLATE NOCASE OR game_name = ?2)
                   AND COALESCE(recorded_at, created_at) BETWEEN ?3 AND ?4)",
            params![
                session.game_exe,
                session.game_name,
                session.started_at.to_rfc3339(),
                (session.ended_at + SAVED_AFTERWARDS).to_rfc3339(),
            ],
            |r| r.get(0),
        )?;
        Ok(has_a_clip)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClipRecord, SessionGap};

    fn at(minute: i64) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-03-14T20:00:00Z").unwrap().to_utc() + TimeDelta::minutes(minute)
    }

    fn session(id: &str, from: DateTime<Utc>, to: DateTime<Utc>) -> PlaySession {
        PlaySession {
            id: id.into(),
            game_name: "Hades II".into(),
            game_exe: "Hades2.exe".into(),
            started_at: from,
            ended_at: to,
            gaps: Vec::new(),
        }
    }

    fn clip(id: &str, game_exe: &str, recorded_at: DateTime<Utc>) -> ClipRecord {
        ClipRecord {
            id: id.into(),
            game_name: "a name of its own".into(),
            game_exe: game_exe.into(),
            created_at: recorded_at + TimeDelta::days(3),
            recorded_at: Some(recorded_at),
            ..Default::default()
        }
    }

    fn ids(sessions: &[PlaySession]) -> Vec<&str> {
        sessions.iter().map(|s| s.id.as_str()).collect()
    }

    #[test]
    fn a_session_is_brought_up_to_date_and_not_written_twice() {
        let cat = ClipCatalog::open_in_memory().unwrap();
        let mut s = session("a", at(0), at(1));
        cat.save_session(&s).unwrap();
        s.ended_at = at(90) + TimeDelta::milliseconds(20);
        s.gaps.push(SessionGap { from: at(30), to: at(41), reason: "1Password was on screen".into() });
        cat.save_session(&s).unwrap();
        assert_eq!(cat.sessions_since(at(0)).unwrap(), vec![s]);
    }

    #[test]
    fn sessions_come_oldest_first_and_from_when_they_ended() {
        let cat = ClipCatalog::open_in_memory().unwrap();
        for s in [
            session("evening", at(0), at(120)),
            session("noon", at(-480), at(-400)),
            session("afternoon", at(-120), at(-60)),
        ] {
            cat.save_session(&s).unwrap();
        }
        assert_eq!(ids(&cat.sessions_since(at(-1000)).unwrap()), ["noon", "afternoon", "evening"]);
        // One that is still going on at that moment belongs to it.
        assert_eq!(ids(&cat.sessions_since(at(-90)).unwrap()), ["afternoon", "evening"]);
        assert_eq!(ids(&cat.sessions_since(at(121)).unwrap()), Vec::<&str>::new());
    }

    #[test]
    fn a_session_of_less_than_a_minute_stays_only_with_a_clip_of_it() {
        let cat = ClipCatalog::open_in_memory().unwrap();
        let end = at(0) + TimeDelta::seconds(59);
        assert!(!cat.end_session(&session("short", at(0), end)).unwrap());
        assert!(cat.end_session(&session("a minute", at(0), at(1))).unwrap());

        cat.insert_clip(&clip("another game", "Other.exe", at(0) + TimeDelta::seconds(30))).unwrap();
        cat.insert_clip(&clip("from before", "Hades2.exe", at(-1))).unwrap();
        cat.insert_clip(&clip("much later", "Hades2.exe", at(30))).unwrap();
        assert!(!cat.end_session(&session("short", at(0), end)).unwrap());
        // Saved after the game had closed.
        cat.insert_clip(&clip("of it", "hades2.exe", at(3))).unwrap();
        assert!(cat.end_session(&session("short", at(0), end)).unwrap());
        assert_eq!(cat.sessions_since(at(-10)).unwrap().len(), 2);
    }

    #[test]
    fn what_a_crash_left_open_is_settled_at_the_next_start() {
        let cat = ClipCatalog::open_in_memory().unwrap();
        // Last written after 40 minutes, and again after 2 seconds.
        cat.save_session(&session("long", at(0), at(40))).unwrap();
        cat.save_session(&session("just begun", at(50), at(50) + TimeDelta::seconds(2))).unwrap();
        cat.save_session(&session("last year", at(-401 * 24 * 60), at(-401 * 24 * 60 + 90))).unwrap();
        cat.save_session(&session("a year ago", at(-365 * 24 * 60), at(-365 * 24 * 60 + 90))).unwrap();

        assert_eq!(cat.tidy_sessions(at(60)).unwrap(), 2);
        let left = cat.sessions_since(DateTime::UNIX_EPOCH).unwrap();
        assert_eq!(ids(&left), ["a year ago", "long"]);
        assert_eq!(left[1].ended_at, at(40));
        assert_eq!(cat.tidy_sessions(at(60)).unwrap(), 0);
    }

    #[test]
    fn a_damaged_row_costs_its_gaps_or_itself_but_not_the_list() {
        let cat = ClipCatalog::open_in_memory().unwrap();
        for (n, id) in ["a", "b", "c"].into_iter().enumerate() {
            cat.save_session(&session(id, at(n as i64), at(10))).unwrap();
        }
        cat.conn
            .execute_batch(
                "UPDATE play_sessions SET gaps_json = '[{' WHERE id = 'a';
                 UPDATE play_sessions SET started_at = 'soon' WHERE id = 'b';",
            )
            .unwrap();
        let left = cat.sessions_since(at(0)).unwrap();
        assert_eq!(ids(&left), ["a", "c"]);
        assert!(left[0].gaps.is_empty());
    }
}
