//! Copies of the catalogue file: made once a day, and the way back from one.

use crate::db::SCHEMA_VERSION;
use crate::ClipCatalog;
use anyhow::{anyhow, bail, Context, Result};
use chrono::{Datelike, Local, NaiveDateTime, TimeZone, Utc};
use rusqlite::backup::{Backup, StepResult};
use rusqlite::{ffi, Connection, ErrorCode, OpenFlags};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The last days that have a copy keep it, however long ago that is.
const DAYS_KEPT: usize = 7;
/// This month and the six before it keep their newest copy.
const MONTHS_KEPT: usize = 1 + 6;

/// The name says when the copy was made, by the clock on the wall.
const COPY_NAME: &str = "clips-%Y-%m-%d_%H-%M-%S.db";
const DAMAGED_NAME: &str = "clips.damaged-%Y-%m-%d_%H-%M-%S.db";

/// The files of a catalogue: two that SQLite keeps next to it, and the catalogue itself.
pub(crate) const PARTS: [&str; 3] = ["-wal", "-shm", ""];

/// What Windows says about a place on the disk that cannot be read any more:
/// ERROR_CRC and ERROR_FILE_CORRUPT.
const UNREADABLE: [i32; 2] = [23, 1392];

/// A copy of the catalogue.
#[derive(Debug, Clone, PartialEq)]
pub struct CopyFile {
    pub path: PathBuf,
    /// Local time.
    pub made_at: NaiveDateTime,
}

/// The copies in `dir`, the newest first.
pub fn copies_in(dir: &Path) -> Vec<CopyFile> {
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
    let mut copies: Vec<CopyFile> = entries.filter_map(|entry| CopyFile::at(entry.path())).collect();
    copies.sort_by(|a, b| b.made_at.cmp(&a.made_at));
    copies
}

/// Removes the copies that are no longer needed, and what a crash left half-written.
pub fn remove_old_copies(dir: &Path) {
    let copies = copies_in(dir);
    let half_written = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().contains(".db.tmp"))
        .map(|entry| entry.path());
    let old = no_longer_needed(&copies).into_iter().map(|copy| copy.path.clone());
    for path in old.chain(half_written) {
        if let Err(e) = std::fs::remove_file(&path) {
            tracing::warn!("Could not remove {}: {e}", path.display());
        }
    }
}

/// `copies`: the newest first.
fn no_longer_needed(copies: &[CopyFile]) -> Vec<&CopyFile> {
    let (mut days, mut months) = (Vec::new(), Vec::new());
    copies
        .iter()
        .filter(|copy| {
            let day = copy.made_at.date();
            let month = (day.year(), day.month());
            if !days.contains(&day) {
                days.push(day);
            }
            let newest_of_month = !months.contains(&month);
            if newest_of_month {
                months.push(month);
            }
            days.len() > DAYS_KEPT && !(newest_of_month && months.len() <= MONTHS_KEPT)
        })
        .collect()
}

/// The file itself is broken, and trying again will not change that. Not: it is locked, the
/// disk is full, a later version of LumaClip wrote it.
pub fn is_damaged(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        if let Some(rusqlite::Error::SqliteFailure(e, _)) = cause.downcast_ref() {
            return matches!(e.code, ErrorCode::NotADatabase | ErrorCode::DatabaseCorrupt);
        }
        let code = cause.downcast_ref().and_then(std::io::Error::raw_os_error);
        code.is_some_and(|code| UNREADABLE.contains(&code))
    })
}

/// Renames a catalogue that cannot be used any more, with the files that belong to it, and
/// returns its new name. Nothing is deleted: somebody may still get something out of it.
pub fn put_aside(db_file: &Path, now: NaiveDateTime) -> Result<PathBuf> {
    let aside = db_file.with_file_name(now.format(DAMAGED_NAME).to_string());
    for part in PARTS {
        let from = with_suffix(db_file, part);
        if from.exists() {
            std::fs::rename(&from, with_suffix(&aside, part))
                .with_context(|| format!("Could not rename the damaged {}", from.display()))?;
        }
    }
    Ok(aside)
}

impl CopyFile {
    fn at(path: PathBuf) -> Option<Self> {
        let made_at = NaiveDateTime::parse_from_str(path.file_name()?.to_str()?, COPY_NAME).ok()?;
        Some(Self { path, made_at })
    }

    pub fn name(&self) -> String {
        self.path.file_name().unwrap_or_default().to_string_lossy().into_owned()
    }

    pub fn made_ms(&self) -> u64 {
        let local = Local.from_local_datetime(&self.made_at).earliest();
        // An hour that was skipped in the spring of another time zone.
        let at = local.map_or_else(|| self.made_at.and_utc(), |local| local.to_utc());
        at.timestamp_millis().max(0) as u64
    }

    /// How many clips the Library had. An error when the copy cannot be read.
    pub fn clips(&self) -> Result<u32> {
        Ok(count_clips(&self.open()?)?)
    }

    /// An error when the copy is damaged itself.
    pub fn check(&self) -> Result<()> {
        Ok(check(&self.open()?)?)
    }

    /// Makes this copy the catalogue, where there is none any more.
    pub fn put_in_place(&self, db_file: &Path) -> Result<ClipCatalog> {
        if db_file.exists() {
            bail!("{} is still there", db_file.display());
        }
        let unfinished = with_suffix(db_file, ".tmp");
        std::fs::copy(&self.path, &unfinished)?;
        std::fs::rename(&unfinished, db_file)?;
        let catalog = ClipCatalog::open(db_file)?;
        catalog.settle_after_copy(Utc::now())?;
        Ok(catalog)
    }

    fn open(&self) -> Result<Connection> {
        Ok(Connection::open_with_flags(&self.path, OpenFlags::SQLITE_OPEN_READ_ONLY)?)
    }
}

impl ClipCatalog {
    /// [`Self::open`] after a look at the whole file. What an error means, says
    /// [`is_damaged`]. `notes` gets what the user should know.
    pub fn open_checked(path: &Path, notes: &mut Vec<String>) -> Result<Self> {
        if let Err(e) = read_ahead(path) {
            if e.raw_os_error().is_some_and(|code| UNREADABLE.contains(&code)) {
                return Err(e).with_context(|| format!("A part of {} cannot be read", path.display()));
            }
        }
        let as_it_is = Self { conn: Connection::open(path)? };
        as_it_is.conn.busy_timeout(Duration::from_secs(5))?;
        // What a later version made of the file cannot be judged here.
        if version(&as_it_is.conn)? > SCHEMA_VERSION {
            return Self::open(path).map_err(|e| anyhow!("{e:#}"));
        }
        // Before anything is written: changing the form of a damaged file damages it more.
        check(&as_it_is.conn)?;
        if let Err(e) = as_it_is.keep_earlier_form(path) {
            tracing::warn!("Could not keep the catalogue as an earlier version left it: {e:#}");
            notes.push(
                "LumaClip could not keep a copy of the list of your clips as it was before this update. Your \
                 clips are all here. You would only need that copy to go back to the earlier version."
                    .into(),
            );
        }
        Self::open(path)
    }

    /// Keeps a copy of a catalogue that an earlier version of LumaClip wrote, before
    /// [`Self::open`] gives it the form of this one: for whoever goes back to that version.
    /// Each form has one, made the first time and never replaced. It lies with the daily
    /// copies, and is neither listed nor removed with them.
    pub(crate) fn keep_earlier_form(&self, db_file: &Path) -> Result<()> {
        let form = version(&self.conn)?;
        // A new file has the form 0. What `go_back_to` works on is a copy already.
        if !(1..SCHEMA_VERSION).contains(&form) || db_file.extension() != Some("db".as_ref()) {
            return Ok(());
        }
        let kept = db_file.with_file_name("catalogue-copies").join(format!("clips.schema-{form}.db"));
        if !kept.exists() {
            self.write_copy(&kept)?;
            tracing::info!("Kept the catalogue as an earlier version left it: {}", kept.display());
        }
        Ok(())
    }

    /// Writes a copy of the catalogue, as it is at this moment, into `dir`. Others can go on
    /// reading and writing meanwhile.
    pub fn copy_to(&self, dir: &Path, now: NaiveDateTime) -> Result<CopyFile> {
        let copy = CopyFile::at(dir.join(now.format(COPY_NAME).to_string())).context("No name for the copy")?;
        if copy.path.exists() {
            bail!("There is a copy from this moment already");
        }
        self.write_copy(&copy.path)?;
        Ok(copy)
    }

    /// The new file gets its name only after it was read again.
    fn write_copy(&self, to: &Path) -> Result<()> {
        std::fs::create_dir_all(to.parent().context("No folder for the copy")?)?;
        let unfinished = with_suffix(to, ".tmp");
        // From an attempt that was cut short.
        let _ = std::fs::remove_file(&unfinished);
        let written = (|| -> Result<()> {
            self.conn.execute("VACUUM INTO ?1", [unfinished.to_string_lossy()])?;
            let file = Connection::open_with_flags(&unfinished, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            check(&file)?;
            drop(file);
            File::options().write(true).open(&unfinished)?.sync_all()?;
            std::fs::rename(&unfinished, to)?;
            Ok(())
        })();
        if written.is_err() {
            let _ = std::fs::remove_file(&unfinished);
        }
        written
    }

    /// Goes back to `copy` on this open connection: every other connection sees it with its
    /// next question, and nothing has to be started again. The catalogue as it is now stays
    /// next to it as a copy of its own.
    pub fn go_back_to(&mut self, copy: &CopyFile, now: NaiveDateTime) -> Result<()> {
        // An earlier version may have made the copy. A copy of it gets the form of this
        // version, so that it stays as it is.
        let work = with_suffix(&copy.path, ".tmp");
        std::fs::copy(&copy.path, &work)?;
        let done = Self::open_checked(&work, &mut Vec::new()).and_then(|source| {
            source.settle_after_copy(Utc::now())?;
            self.copy_to(copy.path.parent().unwrap_or(Path::new("")), now)?;
            match Backup::new(&source.conn, &mut self.conn)?.step(-1)? {
                StepResult::Done => Ok(()),
                _ => bail!("Another part of LumaClip is using the list of your clips. Try again in a moment."),
            }
        });
        for part in PARTS {
            let _ = std::fs::remove_file(with_suffix(&work, part));
        }
        done
    }

    /// How many clips the Library shows.
    pub fn clip_count(&self) -> Result<u32> {
        Ok(count_clips(&self.conn)?)
    }
}

pub(crate) fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut path = path.as_os_str().to_owned();
    path.push(suffix);
    path.into()
}

fn version(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row("PRAGMA user_version", [], |r| r.get(0))
}

fn count_clips(conn: &Connection) -> rusqlite::Result<u32> {
    let count = |which: &str| conn.query_row(&format!("SELECT COUNT(*) FROM clips {which}"), [], |r| r.get(0));
    // An earlier version had no such columns.
    count("WHERE trashed_at IS NULL AND missing_since IS NULL").or_else(|_| count(""))
}

/// Whether every page of the file is what it should be.
pub(crate) fn check(conn: &Connection) -> rusqlite::Result<()> {
    let answer: String = conn.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
    // Damage to the file comes first and has this heading. The other answers are about values
    // that do not belong in their column: those keep nobody from reading the rest.
    if answer.starts_with("*** in database") {
        return Err(rusqlite::Error::SqliteFailure(ffi::Error::new(ffi::SQLITE_CORRUPT), Some(answer)));
    }
    Ok(())
}

/// Reads the file once from front to back. The check reads small pieces from all over the
/// file: with 5,000 clips and nothing of it in memory that took 260 ms, and takes less than
/// 30 ms together with this.
fn read_ahead(path: &Path) -> std::io::Result<()> {
    let mut file = std::io::BufReader::with_capacity(1 << 20, File::open(path)?);
    std::io::copy(&mut file, &mut std::io::sink())?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{ClipRecord, TidyRules};
    use std::io::{Seek, SeekFrom, Write};

    /// A folder of its own with a catalogue and copies.
    pub(crate) struct Place(pub(crate) PathBuf);

    impl Drop for Place {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    impl Place {
        pub(crate) fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("lumaclip_copies_{label}_{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        pub(crate) fn db_file(&self) -> PathBuf {
            self.0.join("clips.db")
        }

        fn copies(&self) -> PathBuf {
            self.0.join("copies")
        }

        /// The names of all files next to the catalogue, or in the folder of the copies.
        pub(crate) fn files(&self, dir: &Path) -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(dir)
                .unwrap()
                .flatten()
                .filter(|entry| entry.path().is_file())
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }
    }

    fn at(text: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M").unwrap()
    }

    pub(crate) fn add_clips(cat: &ClipCatalog, ids: std::ops::Range<u32>) {
        for id in ids {
            let clip = ClipRecord {
                id: format!("clip-{id}"),
                title: format!("Clip number {id} {}", "with a long name ".repeat(20)),
                file_path: PathBuf::from(format!(r"D:\Clips\{id}.mp4")),
                ..Default::default()
            };
            cat.insert_clip(&clip).unwrap();
        }
    }

    /// Writes nonsense over a part of a file.
    fn damage(file: &Path, from: u64) {
        let mut file = File::options().write(true).open(file).unwrap();
        file.seek(SeekFrom::Start(from)).unwrap();
        file.write_all(&[0xAB; 6000]).unwrap();
    }

    #[test]
    fn a_copy_holds_what_the_catalogue_held() {
        let place = Place::new("make");
        let cat = ClipCatalog::open(&place.db_file()).unwrap();
        add_clips(&cat, 0..30);
        let copy = cat.copy_to(&place.copies(), at("2026-03-14 20:11")).unwrap();
        assert_eq!(copy.name(), "clips-2026-03-14_20-11-00.db");
        assert_eq!(copies_in(&place.copies()), [copy.clone()]);
        add_clips(&cat, 30..40);
        assert_eq!((copy.clips().unwrap(), cat.clip_count().unwrap()), (30, 40));
        // One file, and no other copy of the same moment in its place.
        assert_eq!(place.files(&place.copies()), ["clips-2026-03-14_20-11-00.db"]);
        assert!(cat.copy_to(&place.copies(), at("2026-03-14 20:11")).is_err());
        assert_eq!(copy.clips().unwrap(), 30);
    }

    #[test]
    fn the_last_seven_days_and_the_last_copy_of_six_months_stay() {
        let copies = |days: &mut dyn Iterator<Item = NaiveDateTime>| -> Vec<CopyFile> {
            let mut copies: Vec<CopyFile> = days
                .map(|day| CopyFile::at(PathBuf::from(day.format(COPY_NAME).to_string())).unwrap())
                .collect();
            copies.sort_by(|a, b| b.made_at.cmp(&a.made_at));
            copies
        };
        let kept = |copies: &[CopyFile]| -> Vec<String> {
            let old = no_longer_needed(copies);
            copies
                .iter()
                .filter(|copy| !old.contains(copy))
                .map(|copy| copy.made_at.format("%m-%d").to_string())
                .collect()
        };
        let newest = at("2026-12-25 18:00");
        let daily = copies(&mut (0..400).map(|n| newest - chrono::TimeDelta::days(n)));
        assert_eq!(
            kept(&daily),
            [
                "12-25", "12-24", "12-23", "12-22", "12-21", "12-20", "12-19", "11-30", "10-31", "09-30", "08-31",
                "07-31", "06-30"
            ]
        );
        // After a long break the last copies from before it are still there.
        let rare = copies(&mut [0, 100, 101, 102, 103, 104, 105, 106, 107].map(|n| newest - chrono::TimeDelta::days(n)).into_iter());
        assert_eq!(kept(&rare).len(), 7);
        // Two copies of one day do not push another day out.
        let twice = copies(&mut (0..14).map(|n| newest - chrono::TimeDelta::hours(12 * n)));
        assert!(no_longer_needed(&twice).is_empty());
    }

    #[test]
    fn only_the_copies_and_what_was_never_finished_are_cleared_away() {
        let place = Place::new("clear");
        std::fs::create_dir_all(place.copies()).unwrap();
        for day in 1..=20 {
            std::fs::write(place.copies().join(format!("clips-2026-03-{day:02}_12-00-00.db")), "").unwrap();
        }
        for name in ["clips-2026-03-01_12-00-00.db.tmp", "clips-2026-03-01_12-00-00.db.tmp-wal", "my own.db", "clips.db"] {
            std::fs::write(place.copies().join(name), "").unwrap();
        }
        remove_old_copies(&place.copies());
        let days = (14..=20).map(|day| format!("clips-2026-03-{day}_12-00-00.db"));
        let mut expected: Vec<String> = days.chain(["clips.db".into(), "my own.db".into()]).collect();
        expected.sort();
        assert_eq!(place.files(&place.copies()), expected);
        // A folder that is not there is no reason to fail.
        remove_old_copies(&place.0.join("nowhere"));
        assert!(copies_in(&place.0.join("nowhere")).is_empty());
    }

    #[test]
    fn a_damaged_catalogue_is_told_from_one_that_works() {
        let place = Place::new("damaged");
        // None yet: that is a new one.
        assert_eq!(ClipCatalog::open_checked(&place.db_file(), &mut Vec::new()).unwrap().clip_count().unwrap(), 0);
        let cat = ClipCatalog::open_checked(&place.db_file(), &mut Vec::new()).unwrap();
        add_clips(&cat, 0..200);
        drop(cat);
        let size = std::fs::metadata(place.db_file()).unwrap().len();
        assert!(size > 60_000, "{size}");
        assert_eq!(ClipCatalog::open_checked(&place.db_file(), &mut Vec::new()).unwrap().clip_count().unwrap(), 200);

        let file = |name: &str| {
            let path = place.0.join(name);
            std::fs::copy(place.db_file(), &path).unwrap();
            path
        };
        let is_seen = |path: &Path| ClipCatalog::open_checked(path, &mut Vec::new()).is_err_and(|e| is_damaged(&e));
        // At the very beginning, and somewhere in the middle: that one opens without a word.
        let head = file("head.db");
        damage(&head, 0);
        assert!(is_seen(&head));
        let middle = file("middle.db");
        damage(&middle, size / 2);
        assert!(ClipCatalog::open(&middle).is_ok());
        assert!(is_seen(&middle));
        let cut = file("cut.db");
        File::options().write(true).open(&cut).unwrap().set_len(size / 2).unwrap();
        assert!(is_seen(&cut));
        let other = place.0.join("other.db");
        std::fs::write(&other, "This is a letter and not a catalogue. ".repeat(50)).unwrap();
        assert!(is_seen(&other));
    }

    #[test]
    fn an_odd_value_in_a_row_is_no_damage() {
        let place = Place::new("odd");
        let cat = ClipCatalog::open(&place.db_file()).unwrap();
        add_clips(&cat, 0..5);
        for (value, column) in [("NULL", "a TEXT NOT NULL"), ("5", "a TEXT"), ("'5'", "a INTEGER"), ("5", "a CHECK (a > 6)")] {
            cat.conn
                .execute_batch(&format!(
                    "DROP TABLE IF EXISTS odd; CREATE TABLE odd (a); INSERT INTO odd VALUES ({value});
                     PRAGMA writable_schema = ON;
                     UPDATE sqlite_master SET sql = 'CREATE TABLE odd ({column})' WHERE name = 'odd';
                     PRAGMA writable_schema = RESET;"
                ))
                .unwrap();
            let answer: String = cat.conn.query_row("PRAGMA quick_check(1)", [], |r| r.get(0)).unwrap();
            assert_ne!(answer, "ok", "{column}");
            let opened = ClipCatalog::open_checked(&place.db_file(), &mut Vec::new()).map_err(|e| format!("{e:#}"));
            assert_eq!(opened.map(|cat| cat.clip_count().unwrap()), Ok(5), "{answer}");
        }
        // Such a catalogue is copied as well.
        assert_eq!(cat.copy_to(&place.copies(), at("2026-03-14 20:11")).unwrap().clips().unwrap(), 5);
    }

    #[test]
    fn what_an_earlier_version_wrote_is_kept_once_as_it_was() {
        let place = Place::new("earlier_form");
        let dir = place.0.join("catalogue-copies");
        let mut notes = Vec::new();
        // The first start, and one with a catalogue of this version.
        for _ in 0..2 {
            ClipCatalog::open_checked(&place.db_file(), &mut notes).unwrap();
        }
        assert!(!dir.exists());

        // As much of the form of 1.2.1 as the step to the next one needs.
        let earlier = |ids: &str| {
            for part in PARTS {
                let _ = std::fs::remove_file(with_suffix(&place.db_file(), part));
            }
            let sql = format!(
                "CREATE TABLE clips (id TEXT, created_at TEXT); INSERT INTO clips (id) VALUES {ids}; \
                 CREATE TABLE screenshots (id TEXT);"
            );
            let conn = Connection::open(place.db_file()).unwrap();
            conn.execute_batch(&format!("{sql} PRAGMA user_version = 3;")).unwrap();
        };
        let kept = || Connection::open(dir.join("clips.schema-3.db")).unwrap();
        earlier("('a'), ('b')");
        let cat = ClipCatalog::open_checked(&place.db_file(), &mut notes).unwrap();
        assert_eq!((cat.clip_count().unwrap(), version(&cat.conn).unwrap()), (2, SCHEMA_VERSION));
        assert_eq!((count_clips(&kept()).unwrap(), version(&kept()).unwrap()), (2, 3));
        assert!(kept().prepare("SELECT trashed_at FROM clips").is_err(), "that came later");
        drop(cat);

        // It is no daily copy, and the first one stays.
        assert_eq!(copies_in(&dir), []);
        remove_old_copies(&dir);
        earlier("('c')");
        ClipCatalog::open_checked(&place.db_file(), &mut notes).unwrap();
        assert_eq!(place.files(&dir), ["clips.schema-3.db"]);
        assert_eq!(count_clips(&kept()).unwrap(), 2);
        assert!(notes.is_empty());

        // LumaClip starts without it as well, and says so.
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::write(&dir, "no folder").unwrap();
        earlier("('a'), ('b')");
        let cat = ClipCatalog::open_checked(&place.db_file(), &mut notes).unwrap();
        assert_eq!((cat.clip_count().unwrap(), notes.len()), (2, 1));
    }

    #[test]
    fn what_can_pass_is_no_damage() {
        let sqlite = |code: i32| anyhow::Error::new(rusqlite::Error::SqliteFailure(ffi::Error::new(code), None));
        for code in [ffi::SQLITE_CORRUPT, ffi::SQLITE_NOTADB] {
            assert!(is_damaged(&sqlite(code).context("Failed to open")), "{code}");
        }
        for code in [
            ffi::SQLITE_BUSY,
            ffi::SQLITE_LOCKED,
            ffi::SQLITE_FULL,
            ffi::SQLITE_CANTOPEN,
            ffi::SQLITE_IOERR,
            ffi::SQLITE_READONLY,
            ffi::SQLITE_PERM,
            ffi::SQLITE_ERROR,
        ] {
            assert!(!is_damaged(&sqlite(code).context("Failed to open")), "{code}");
        }
        let windows = |code: i32| anyhow::Error::new(std::io::Error::from_raw_os_error(code));
        // A place on the disk that cannot be read; a file that another program has open.
        assert!(is_damaged(&windows(23)));
        assert!(!is_damaged(&windows(32)));

        let place = Place::new("folder");
        std::fs::create_dir_all(place.db_file()).unwrap();
        assert!(ClipCatalog::open_checked(&place.db_file(), &mut Vec::new()).is_err_and(|e| !is_damaged(&e)));
    }

    #[test]
    fn the_catalogue_of_a_later_version_is_not_damaged() {
        let place = Place::new("later");
        let cat = ClipCatalog::open(&place.db_file()).unwrap();
        add_clips(&cat, 0..5);
        cat.conn.pragma_update(None, "user_version", 999).unwrap();
        drop(cat);
        assert_eq!(ClipCatalog::open_checked(&place.db_file(), &mut Vec::new()).unwrap().clip_count().unwrap(), 5);
        // One that this version cannot read at all.
        let conn = Connection::open(place.db_file()).unwrap();
        conn.execute_batch(
            "PRAGMA writable_schema = ON;
             UPDATE sqlite_master SET sql = 'CREATE TABLE clips (id IN A NEW WAY)' WHERE name = 'clips';",
        )
        .unwrap();
        drop(conn);
        let opened = ClipCatalog::open_checked(&place.db_file(), &mut Vec::new()).and_then(|cat| cat.clip_count());
        assert!(opened.is_err());
        if let Err(e) = ClipCatalog::open_checked(&place.db_file(), &mut Vec::new()) {
            assert!(!is_damaged(&e), "{e:#}");
        }
    }

    #[test]
    fn a_damaged_catalogue_is_kept_under_another_name() {
        let place = Place::new("aside");
        for part in PARTS {
            std::fs::write(with_suffix(&place.db_file(), part), format!("content{part}")).unwrap();
        }
        let aside = put_aside(&place.db_file(), at("2026-03-14 20:11")).unwrap();
        assert_eq!(
            place.files(&place.0),
            [
                "clips.damaged-2026-03-14_20-11-00.db",
                "clips.damaged-2026-03-14_20-11-00.db-shm",
                "clips.damaged-2026-03-14_20-11-00.db-wal"
            ]
        );
        assert_eq!(std::fs::read_to_string(aside).unwrap(), "content");
    }

    #[test]
    fn a_copy_takes_the_place_of_a_catalogue() {
        let place = Place::new("place");
        let cat = ClipCatalog::open(&place.db_file()).unwrap();
        add_clips(&cat, 0..200);
        let good = cat.copy_to(&place.copies(), at("2026-03-13 20:11")).unwrap();
        let bad = cat.copy_to(&place.copies(), at("2026-03-14 20:11")).unwrap();
        drop(cat);
        let size = std::fs::metadata(&bad.path).unwrap().len();
        damage(&bad.path, size / 2);
        assert!(bad.check().is_err() && good.check().is_ok());
        assert!(good.put_in_place(&place.db_file()).is_err(), "there is one already");
        put_aside(&place.db_file(), at("2026-03-15 08:00")).unwrap();
        let cat = good.put_in_place(&place.db_file()).unwrap();
        assert_eq!(cat.clip_count().unwrap(), 200);
        // The copy is still there, and does not change with the catalogue.
        add_clips(&cat, 200..210);
        assert_eq!(good.clips().unwrap(), 200);
    }

    #[test]
    fn going_back_keeps_the_state_of_today_and_needs_no_new_start() {
        let place = Place::new("back");
        let mut cat = ClipCatalog::open(&place.db_file()).unwrap();
        // The recorder has a connection of its own.
        let recorder = ClipCatalog::open(&place.db_file()).unwrap();
        add_clips(&cat, 0..50);
        let monday = cat.copy_to(&place.copies(), at("2026-03-09 12:00")).unwrap();
        cat.conn.execute("DELETE FROM clips WHERE id <> 'clip-7'", []).unwrap();
        add_clips(&cat, 100..103);
        assert_eq!(recorder.clip_count().unwrap(), 4);

        cat.go_back_to(&monday, at("2026-03-14 20:11")).unwrap();
        assert_eq!((cat.clip_count().unwrap(), recorder.clip_count().unwrap()), (50, 50));
        assert!(cat.get_clip("clip-49").unwrap().is_some());
        add_clips(&recorder, 200..201);
        assert_eq!(cat.clip_count().unwrap(), 51);
        assert_eq!(monday.clips().unwrap(), 50);

        // And from there to where it was.
        let copies = copies_in(&place.copies());
        assert_eq!(copies.len(), 2);
        assert_eq!(copies[0].clips().unwrap(), 4);
        cat.go_back_to(&copies[0], at("2026-03-14 20:15")).unwrap();
        assert_eq!(recorder.clip_count().unwrap(), 4);
        assert_eq!(copies_in(&place.copies()).len(), 3);
        // Nothing is left of the work.
        assert_eq!(place.files(&place.copies()).len(), 3);
        let mode: String = cat.conn.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        assert_eq!(mode, "wal");
    }

    #[test]
    fn a_delete_that_was_going_on_when_a_copy_was_made_is_not_carried_out_later() {
        let place = Place::new("deletes");
        let mut cat = ClipCatalog::open(&place.db_file()).unwrap();
        add_clips(&cat, 0..5);
        let now = Local::now().to_utc();
        let taken_out = [("clip-1".to_string(), false), ("clip-2".to_string(), true)];
        assert_eq!(cat.begin_delete("evening", &taken_out, now).unwrap().taken_out.len(), 2);
        let copy = cat.copy_to(&place.copies(), at("2026-03-13 20:11")).unwrap();
        let waiting = |cat: &ClipCatalog| -> i64 {
            let sql = "SELECT COUNT(*) FROM clips WHERE trash_batch IS NOT NULL";
            cat.conn.query_row(sql, [], |r| r.get(0)).unwrap()
        };
        assert_eq!((waiting(&cat), cat.clip_count().unwrap()), (2, 3));

        cat.go_back_to(&copy, at("2026-03-14 20:11")).unwrap();
        assert_eq!((waiting(&cat), cat.clip_count().unwrap()), (0, 5));

        drop(cat);
        put_aside(&place.db_file(), at("2026-03-15 08:00")).unwrap();
        let cat = copy.put_in_place(&place.db_file()).unwrap();
        assert_eq!((waiting(&cat), cat.clip_count().unwrap()), (0, 5));
    }

    #[test]
    fn going_back_to_a_copy_does_not_cost_the_clips_that_got_a_star_since() {
        let place = Place::new("stars");
        let mut cat = ClipCatalog::open(&place.db_file()).unwrap();
        let now = Utc::now();
        for (id, days) in [("starred-since", 40), ("just-saved", 0)] {
            let file = place.0.join(format!("{id}.mp4"));
            std::fs::write(&file, "video").unwrap();
            let clip = ClipRecord {
                id: id.into(),
                file_path: file,
                file_size_bytes: 700 << 20,
                created_at: now - chrono::TimeDelta::days(days),
                ..Default::default()
            };
            cat.insert_clip(&clip).unwrap();
        }
        let copy = cat.copy_to(&place.copies(), at("2026-03-13 20:11")).unwrap();
        cat.set_starred(&["starred-since".into()], true).unwrap();
        let next_save = |cat: &ClipCatalog| {
            let rules = TidyRules { max_gb: 1, keep: &|id| id == "just-saved", clips_dir: &place.0, now };
            cat.tidy(&rules, &mut |file| panic!("{}", file.display())).unwrap().over_bytes
        };
        assert_eq!(next_save(&cat), 0);
        cat.go_back_to(&copy, at("2026-03-14 20:11")).unwrap();
        assert!(next_save(&cat) > 0, "over the limit, and still nothing goes");

        // And when the copy takes the place of a catalogue that was damaged.
        drop(cat);
        put_aside(&place.db_file(), at("2026-03-15 08:00")).unwrap();
        assert!(next_save(&copy.put_in_place(&place.db_file()).unwrap()) > 0);
    }

    #[test]
    fn a_copy_that_cannot_be_read_changes_nothing() {
        let place = Place::new("bad");
        let mut cat = ClipCatalog::open(&place.db_file()).unwrap();
        add_clips(&cat, 0..200);
        let copy = cat.copy_to(&place.copies(), at("2026-03-09 12:00")).unwrap();
        damage(&copy.path, std::fs::metadata(&copy.path).unwrap().len() / 2);
        add_clips(&cat, 200..210);
        let error = cat.go_back_to(&copy, at("2026-03-14 20:11")).unwrap_err();
        assert!(is_damaged(&error), "{error:#}");
        assert_eq!(cat.clip_count().unwrap(), 210);
        assert_eq!(place.files(&place.copies()), [copy.name()]);
    }

    #[test]
    fn a_copy_from_an_earlier_version_gets_the_form_of_this_one() {
        let place = Place::new("earlier");
        let mut cat = ClipCatalog::open(&place.db_file()).unwrap();
        add_clips(&cat, 0..5);
        std::fs::create_dir_all(place.copies()).unwrap();
        // From before there was a table for anything.
        let old = place.copies().join("clips-2026-03-09_12-00-00.db");
        Connection::open(&old).unwrap().execute_batch("CREATE TABLE something (else_)").unwrap();
        let old = CopyFile::at(old).unwrap();
        cat.go_back_to(&old, at("2026-03-14 20:11")).unwrap();
        assert_eq!(cat.clip_count().unwrap(), 0);
        add_clips(&cat, 5..8);
        assert_eq!(cat.clip_count().unwrap(), 3);
    }
}
