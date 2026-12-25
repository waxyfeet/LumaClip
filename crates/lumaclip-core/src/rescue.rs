//! What can still be read of a damaged catalogue.

use crate::copies::{check, with_suffix, PARTS};
use crate::ClipCatalog;
use anyhow::{bail, Result};
use chrono::Utc;
use rusqlite::types::Value;
use rusqlite::{params_from_iter, Connection};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// LumaClip does not start before this is over. A drive that fails can take seconds for
/// every place that it cannot read.
const MAX_TIME: Duration = Duration::from_secs(15);
/// The page size of SQLite.
const PIECE: usize = 4096;

/// A new catalogue with every row that could be read of a damaged one. It is not in use yet:
/// [`Self::put_in_place`] does that, and otherwise it is removed again.
pub struct Rescued {
    file: PathBuf,
    /// How many clips the Library shows with it.
    pub clips: u32,
    /// How many could not be read. `None`: nobody knows how many there were.
    pub lost_clips: Option<u32>,
    pub lost_screenshots: Option<u32>,
}

impl Drop for Rescued {
    fn drop(&mut self) {
        remove(&self.file);
    }
}

fn remove(db_file: &Path) {
    for part in PARTS {
        let _ = std::fs::remove_file(with_suffix(db_file, part));
    }
}

impl Rescued {
    /// The damaged file is only read: somebody may still get more out of it.
    pub fn read_from(damaged: &Path) -> Result<Self> {
        Self::read_until(Instant::now() + MAX_TIME, damaged)
    }

    fn read_until(deadline: Instant, damaged: &Path) -> Result<Self> {
        // The work is done on a copy, so that a place that the drive cannot read is asked
        // for only once.
        let work = with_suffix(damaged, ".work.tmp");
        let rescued = Self::read(damaged, &work, deadline);
        remove(&work);
        rescued
    }

    fn read(damaged: &Path, work: &Path, deadline: Instant) -> Result<Self> {
        let file = with_suffix(damaged, ".rescued.tmp");
        // From an attempt that was cut short.
        remove(&file);
        remove(work);
        let mut rescued = Self { file, clips: 0, lost_clips: None, lost_screenshots: None };
        copy_with_holes(damaged, work, deadline)?;
        let wal = with_suffix(damaged, "-wal");
        if wal.exists() {
            copy_with_holes(&wal, &with_suffix(work, "-wal"), deadline)?;
        }

        let old = Connection::open(work)?;
        // With this, SQLite also reads a file that has lost its end.
        old.execute_batch("PRAGMA writable_schema = ON")?;
        let new = ClipCatalog::open(&rescued.file)?;
        new.conn.execute_batch("BEGIN")?;
        for table in names(&new.conn, "SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY rowid")? {
            let lost = copy_rows(&old, &new.conn, &table, deadline)?;
            tracing::warn!("Read what is left of the table {table}: rows lost: {lost:?}");
            match table.as_str() {
                "clips" => rescued.lost_clips = lost,
                "screenshots" => rescued.lost_screenshots = lost,
                _ => {}
            }
        }
        new.conn.execute_batch("COMMIT; PRAGMA wal_checkpoint(TRUNCATE)")?;
        check(&new.conn)?;
        rescued.clips = new.clip_count()?;
        if rescued.clips == 0 {
            bail!("No clip in it can be read");
        }
        Ok(rescued)
    }

    /// Makes this the catalogue, where there is none any more.
    pub fn put_in_place(self, db_file: &Path) -> Result<ClipCatalog> {
        if db_file.exists() {
            bail!("{} is still there", db_file.display());
        }
        std::fs::rename(&self.file, db_file)?;
        let catalog = ClipCatalog::open(db_file)?;
        // What was written last may be what could not be read: a star, or an Undo.
        catalog.settle_after_copy(Utc::now())?;
        Ok(catalog)
    }
}

/// Copies a file, with zeros where it cannot be read.
fn copy_with_holes(from: &Path, to: &Path, deadline: Instant) -> Result<()> {
    let mut from = File::open(from)?;
    let mut to = std::io::BufWriter::new(File::create(to)?);
    let size = from.metadata()?.len();
    for at in (0..size).step_by(PIECE) {
        if Instant::now() > deadline {
            bail!("The drive takes too long to read it");
        }
        let mut piece = [0; PIECE];
        let piece = &mut piece[..(size - at).min(PIECE as u64) as usize];
        if from.seek(SeekFrom::Start(at)).and_then(|_| from.read_exact(piece)).is_err() {
            piece.fill(0);
        }
        to.write_all(piece)?;
    }
    to.flush()?;
    Ok(())
}

fn names(conn: &Connection, sql: &str) -> rusqlite::Result<Vec<String>> {
    conn.prepare(sql)?.query_map([], |r| r.get(0))?.collect()
}

/// Copies the rows of one table that can be read, whatever happens to the others. Returns
/// how many could not be; `None`: nobody knows how many there were.
fn copy_rows(old: &Connection, new: &Connection, table: &str, deadline: Instant) -> Result<Option<u32>> {
    // An earlier version may have made the file, with fewer columns.
    let columns = format!("SELECT name FROM pragma_table_info('{table}')");
    let had = names(old, &columns).unwrap_or_default();
    let mut columns = names(new, &columns)?;
    columns.retain(|column| had.contains(column));
    if columns.is_empty() {
        return Ok(None);
    }

    // Which rows there are, the table knows and each of its indexes. One of them that can
    // be read to its end is enough.
    let mut ways = vec!["NOT INDEXED".to_string()];
    let indexes = names(old, &format!("SELECT name FROM pragma_index_list('{table}')")).unwrap_or_default();
    ways.extend(indexes.iter().map(|index| format!("INDEXED BY \"{index}\"")));
    let mut rows = BTreeSet::new();
    let mut all_known = false;
    for way in ways {
        let read_to_the_end = (|| -> rusqlite::Result<()> {
            let mut stmt = old.prepare(&format!("SELECT rowid FROM {table} {way}"))?;
            for rowid in stmt.query_map([], |r| r.get::<_, i64>(0))? {
                rows.insert(rowid?);
            }
            Ok(())
        })();
        all_known |= read_to_the_end.is_ok();
    }
    let highest = rows.last().copied().unwrap_or(0);
    // Otherwise every number below the highest may be a row.
    let candidates: Box<dyn Iterator<Item = i64>> =
        if all_known { Box::new(rows.iter().copied()) } else { Box::new(1..=highest) };

    let list = columns.join(", ");
    let marks = vec!["?"; columns.len()].join(", ");
    let Ok(mut read) = old.prepare(&format!("SELECT {list} FROM {table} NOT INDEXED WHERE rowid = ?1")) else {
        return Ok(None);
    };
    let mut write = new.prepare(&format!("INSERT OR IGNORE INTO {table} ({list}) VALUES ({marks})"))?;
    let mut copied = 0;
    for rowid in candidates {
        if Instant::now() > deadline {
            return Ok(None);
        }
        let values = read.query_row([rowid], |r| {
            (0..columns.len()).map(|n| r.get(n)).collect::<rusqlite::Result<Vec<Value>>>()
        });
        if let Ok(values) = values {
            copied += write.execute(params_from_iter(values))?;
        }
    }
    Ok(all_known.then(|| (rows.len() - copied) as u32))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::copies::is_damaged;
    use crate::copies::tests::{add_clips, Place};
    use crate::{PlaySession, ScreenshotRecord};
    use std::os::windows::io::{AsRawHandle, RawHandle};

    extern "system" {
        fn LockFile(file: RawHandle, from: u32, from_high: u32, bytes: u32, bytes_high: u32) -> i32;
    }

    /// Where the `nth` page is that holds rows of this table or index.
    fn page(cat: &ClipCatalog, of: &str, nth: u32) -> u64 {
        let sql = "SELECT pageno FROM dbstat WHERE name = ?1 AND pagetype = 'leaf' ORDER BY path LIMIT 1 OFFSET ?2";
        let number: u64 = cat.conn.query_row(sql, (of, nth), |r| r.get(0)).unwrap();
        (number - 1) * PIECE as u64
    }

    fn overwrite(file: &Path, from: u64) {
        let mut file = File::options().write(true).open(file).unwrap();
        file.seek(SeekFrom::Start(from)).unwrap();
        file.write_all(&[0xAB; PIECE]).unwrap();
    }

    /// Every value of every row.
    fn everything(cat: &ClipCatalog) -> Vec<String> {
        let mut all = Vec::new();
        for table in ["clips", "screenshots", "play_sessions"] {
            let mut stmt = cat.conn.prepare(&format!("SELECT * FROM {table} ORDER BY id")).unwrap();
            let columns = stmt.column_count();
            let mut rows = stmt.query([]).unwrap();
            while let Some(row) = rows.next().unwrap() {
                let values: Vec<Value> = (0..columns).map(|n| row.get(n).unwrap()).collect();
                all.push(format!("{table} {values:?}"));
            }
        }
        all
    }

    /// 300 clips, one of them just deleted, and some of what else there can be.
    fn catalogue(place: &Place) -> ClipCatalog {
        let cat = ClipCatalog::open(&place.db_file()).unwrap();
        let now = Utc::now();
        add_clips(&cat, 0..300);
        cat.set_starred(&["clip-7".into(), "clip-250".into()], true).unwrap();
        cat.rename_clip("clip-8", "The last life").unwrap();
        cat.save_edit("clip-9", Some(&serde_json::json!({ "cuts": [1, 2] }))).unwrap();
        cat.begin_delete("evening", &[("clip-10".into(), false)], now).unwrap();
        cat.insert_screenshot(&ScreenshotRecord {
            id: "shot".into(),
            title: "Shot".into(),
            game_name: "Hades II".into(),
            game_exe: String::new(),
            file_path: "shot.png".into(),
            hdr_original_path: None,
            thumbnail_path: None,
            created_at: now,
            width: 1920,
            height: 1080,
            is_hdr: false,
            peak_nits: 0,
            file_size_bytes: 1,
            starred: true,
        })
        .unwrap();
        cat.save_session(&PlaySession {
            id: "session".into(),
            game_name: "Hades II".into(),
            game_exe: String::new(),
            started_at: now,
            ended_at: now,
            gaps: Vec::new(),
        })
        .unwrap();
        cat
    }

    fn is_seen(file: &Path) -> bool {
        ClipCatalog::open_checked(file, &mut Vec::new()).is_err_and(|e| is_damaged(&e))
    }

    #[test]
    fn a_catalogue_of_which_every_row_can_be_read_loses_nothing() {
        let place = Place::new("rescue_all");
        let cat = catalogue(&place);
        let before = everything(&cat);
        let index = page(&cat, "idx_clips_game_name", 0);
        drop(cat);
        overwrite(&place.db_file(), index);
        assert!(is_seen(&place.db_file()));

        let damaged = std::fs::read(place.db_file()).unwrap();
        let rescued = Rescued::read_from(&place.db_file()).unwrap();
        assert_eq!((rescued.clips, rescued.lost_clips, rescued.lost_screenshots), (299, Some(0), Some(0)));
        assert!(rescued.put_in_place(&place.db_file()).is_err(), "there is one already");
        assert_eq!(std::fs::read(place.db_file()).unwrap(), damaged, "it was only read");

        let rescued = Rescued::read_from(&place.db_file()).unwrap();
        assert_eq!(everything(&ClipCatalog::open(&rescued.file).unwrap()), before);
        std::fs::remove_file(place.db_file()).unwrap();
        let cat = rescued.put_in_place(&place.db_file()).unwrap();
        assert_eq!(cat.clip_count().unwrap(), 300, "nobody knows whether the last delete was undone");
        drop(cat);
        assert!(!is_seen(&place.db_file()));
        assert_eq!(place.files(&place.0), ["clips.db"]);
    }

    #[test]
    fn a_damaged_place_costs_only_the_clips_in_it() {
        let place = Place::new("rescue_place");
        let cat = catalogue(&place);
        let rows = page(&cat, "clips", 5);
        drop(cat);
        // The same place once with nonsense in it, and once so that Windows cannot read it.
        let unreadable = place.0.join("unreadable.db");
        std::fs::copy(place.db_file(), &unreadable).unwrap();
        let holder = File::options().read(true).write(true).open(&unreadable).unwrap();
        assert_ne!(unsafe { LockFile(holder.as_raw_handle(), rows as u32, 0, PIECE as u32, 0) }, 0);
        assert!(std::fs::read(&unreadable).is_err());
        overwrite(&place.db_file(), rows);

        for file in [place.db_file(), unreadable] {
            let rescued = Rescued::read_from(&file).unwrap();
            let lost = rescued.lost_clips.unwrap();
            assert!((1..20).contains(&lost) && rescued.clips == 299 - lost, "{lost}");
            assert_eq!(rescued.lost_screenshots, Some(0));
            let cat = rescued.put_in_place(&place.0.join("new.db")).unwrap();
            assert!(cat.get_clip("clip-250").unwrap().unwrap().starred);
            drop(cat);
            std::fs::remove_file(place.0.join("new.db")).unwrap();
        }
    }

    #[test]
    fn a_catalogue_that_lost_its_end_is_read_as_far_as_it_goes() {
        let place = Place::new("rescue_end");
        drop(catalogue(&place));
        let file = File::options().write(true).open(place.db_file()).unwrap();
        file.set_len(file.metadata().unwrap().len() / 2).unwrap();
        drop(file);
        let rescued = Rescued::read_from(&place.db_file()).unwrap();
        assert!(rescued.clips > 100, "{}", rescued.clips);
        assert!(rescued.lost_clips.is_none_or(|lost| rescued.clips + lost == 299), "{:?}", rescued.lost_clips);
    }

    #[test]
    fn what_was_written_last_is_read_too() {
        let place = Place::new("rescue_wal");
        let cat = catalogue(&place);
        cat.conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
        let rows = page(&cat, "clips", 5);
        // This is still in the file beside it.
        add_clips(&cat, 300..310);
        cat.set_starred(&["clip-305".into()], true).unwrap();
        let file = place.0.join("crashed.db");
        for part in ["", "-wal"] {
            std::fs::copy(with_suffix(&place.db_file(), part), with_suffix(&file, part)).unwrap();
        }
        overwrite(&file, rows);
        let rescued = Rescued::read_from(&file).unwrap();
        assert_eq!(rescued.clips + rescued.lost_clips.unwrap(), 309);
        let cat = rescued.put_in_place(&place.0.join("new.db")).unwrap();
        assert!(cat.get_clip("clip-305").unwrap().unwrap().starred);
    }

    #[test]
    fn what_an_earlier_version_wrote_gets_the_form_of_this_one() {
        let place = Place::new("rescue_earlier");
        let cat = catalogue(&place);
        let index = page(&cat, "idx_clips_created_at", 0);
        cat.conn
            .execute_batch(
                "DROP TABLE play_sessions; ALTER TABLE clips DROP COLUMN taken_back_at;
                 ALTER TABLE clips DROP COLUMN edit_json; PRAGMA user_version = 3;",
            )
            .unwrap();
        drop(cat);
        overwrite(&place.db_file(), index);
        let rescued = Rescued::read_from(&place.db_file()).unwrap();
        assert_eq!((rescued.clips, rescued.lost_clips), (299, Some(0)));
        let cat = rescued.put_in_place(&place.0.join("new.db")).unwrap();
        assert!(cat.get_clip("clip-7").unwrap().unwrap().starred);
        assert!(cat.sessions_since(Utc::now()).unwrap().is_empty());
    }

    #[test]
    fn a_file_that_cannot_be_read_in_time_or_at_all_leaves_nothing_behind() {
        let place = Place::new("rescue_none");
        drop(catalogue(&place));
        assert!(Rescued::read_until(Instant::now(), &place.db_file()).is_err());
        assert_eq!(place.files(&place.0), ["clips.db"]);
        std::fs::write(place.db_file(), "no catalogue at all").unwrap();
        assert!(Rescued::read_from(&place.db_file()).is_err());
        assert_eq!(place.files(&place.0), ["clips.db"]);
    }
}
