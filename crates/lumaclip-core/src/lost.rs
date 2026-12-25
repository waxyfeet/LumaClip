//! Videos in the clips folder that the catalogue does not know, and clips whose file was
//! renamed or moved in Explorer.

use crate::ClipCatalog;
use anyhow::Result;
use chrono::{DateTime, Local, NaiveDateTime, TimeZone, Utc};
use rusqlite::params;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// The entry of a clip that was made smaller keeps the length from before, and a new
/// encode is up to a few frames longer or shorter.
const SAME_LENGTH_WITHIN_MS: u64 = 250;

/// A video in the clips folder that no clip names.
#[derive(Debug, Clone, PartialEq)]
pub struct UnlistedVideo {
    pub path: PathBuf,
    pub file_size_bytes: u64,
    pub modified: SystemTime,
}

/// What a file name says that LumaClip gave:
/// "Hades_II_2026-03-14_20-11-05_123_1a2b3c4d", with "_trim_5e6f7a8b" for a part of it.
#[derive(Debug, Clone, PartialEq)]
pub struct OwnFileName {
    /// The name of the game, as far as a file name can hold it.
    pub game: String,
    pub recorded_at: DateTime<Utc>,
    /// A part of a clip.
    pub trimmed: bool,
    /// Somebody added something to the name.
    pub extended: bool,
}

impl OwnFileName {
    /// `stem`: the file name without ".mp4". `None`: LumaClip did not name this file.
    pub fn read(stem: &str) -> Option<Self> {
        let is_id = |s: &str| s.len() == 8 && s.bytes().all(|b| b.is_ascii_hexdigit());
        stem.match_indices('_').filter(|&(at, _)| at > 0).find_map(|(at, _)| {
            let time = stem.get(at + 1..at + 24)?;
            let time = NaiveDateTime::parse_from_str(time, "%Y-%m-%d_%H-%M-%S_%3f").ok()?;
            stem.get(at + 24..at + 33)?.strip_prefix('_').filter(|id| is_id(id))?;
            let after = &stem[at + 33..];
            let mut rest = after;
            while let Some((id, more)) = rest.strip_prefix("_trim_").and_then(|r| r.split_at_checked(8)) {
                if !is_id(id) {
                    break;
                }
                rest = more;
            }
            Some(Self {
                game: stem[..at].to_string(),
                // The name has the time of the clock on the wall.
                recorded_at: Local.from_local_datetime(&time).earliest()?.to_utc(),
                trimmed: rest.len() < after.len(),
                extended: !rest.is_empty(),
            })
        })
    }
}

/// A clip whose file is not where it was.
struct Orphan {
    id: String,
    title: String,
    game_name: String,
    file_path: PathBuf,
    file_size_bytes: u64,
    duration_ms: u64,
}

impl Orphan {
    /// The name that was typed in Explorer, when the clip has none that was typed here.
    fn title_from(&self, found: &Path) -> Option<String> {
        let before = self.file_path.file_stem()?.to_string_lossy();
        let now = found.file_stem()?.to_string_lossy();
        let typed = now != before && OwnFileName::read(&now).is_none();
        let own_title = !is_automatic_title(&self.title, &self.game_name) && self.title != before;
        (typed && !own_title).then(|| now.trim().to_string())
    }
}

/// "Hades II — Mar 14 20:11", also as "… (Trim)", or nothing at all: the clip was never
/// given a name.
fn is_automatic_title(title: &str, game_name: &str) -> bool {
    let mut title = title.trim();
    while let Some(of) = title.strip_suffix("(Trim)") {
        title = of.trim_end();
    }
    title.is_empty()
        || title
            .strip_prefix(game_name)
            .and_then(|rest| rest.strip_prefix(" — "))
            // A leap year, so that every day of the calendar can be read.
            .is_some_and(|when| NaiveDateTime::parse_from_str(&format!("2024 {when}"), "%Y %b %d %H:%M").is_ok())
}

/// Asks Windows about each folder once: about a share that is offline, an answer can take
/// seconds.
#[derive(Default)]
struct Folders(HashMap<PathBuf, Option<PathBuf>>);

impl Folders {
    /// Where `folder` really is, `None` when it cannot be reached.
    fn real(&mut self, folder: &Path) -> Option<PathBuf> {
        self.0
            .entry(folder.to_path_buf())
            .or_insert_with(|| folder.canonicalize().ok())
            .clone()
    }

    fn has(&mut self, file: &Path) -> bool {
        file.parent().is_some_and(|folder| self.real(folder).is_some()) && file.exists()
    }
}

fn lower(path: impl AsRef<std::ffi::OsStr>) -> String {
    path.as_ref().to_string_lossy().to_lowercase()
}

/// Not what LumaClip and FFmpeg are writing, or have left half-written: ".shrink_….mp4",
/// "….tmp.mp4", "….mp4.tmp".
fn is_finished_video(file_name: &str) -> bool {
    let name = file_name.to_ascii_lowercase();
    name.ends_with(".mp4") && !name.ends_with(".tmp.mp4") && !name.starts_with('.')
}

/// The videos in `dir` and its folders. Sizes and times come with the listing, no file is
/// opened. Links are not followed: they lead somewhere else.
fn videos_below(dir: &Path) -> Vec<UnlistedVideo> {
    let mut videos = Vec::new();
    let mut folders = vec![dir.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let entries = match std::fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(e) => {
                tracing::warn!("Could not look for videos in '{}': {e}", folder.display());
                continue;
            }
        };
        for entry in entries.flatten() {
            let (Ok(kind), Ok(meta)) = (entry.file_type(), entry.metadata()) else {
                continue;
            };
            if kind.is_dir() {
                folders.push(entry.path());
            } else if kind.is_file() && meta.len() > 0 && is_finished_video(&entry.file_name().to_string_lossy()) {
                videos.push(UnlistedVideo {
                    path: entry.path(),
                    file_size_bytes: meta.len(),
                    modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                });
            }
        }
    }
    videos
}

impl ClipCatalog {
    /// Finds the files of clips that went missing among the videos in `clips_dir` that no
    /// clip names, and points the clips at them: name, star and pins stay. Says how many.
    pub fn reattach_moved_files(&self, clips_dir: &Path) -> Result<usize> {
        // This is asked after every save: with nothing missing, no folder is looked at.
        let orphans = self.clips_without_file("AND missing_since IS NOT NULL", |_| true)?;
        if orphans.is_empty() {
            return Ok(0);
        }
        let mut videos = videos_below(clips_dir);
        videos.retain(|v| orphans.iter().any(|o| o.file_size_bytes == v.file_size_bytes));
        self.leave_out_listed(&mut videos)?;
        Ok(self.give_back(&orphans, &videos)?.len())
    }

    /// The videos in `clips_dir` that no clip names.
    pub fn unlisted_videos(&self, clips_dir: &Path) -> Result<Vec<UnlistedVideo>> {
        let mut videos = videos_below(clips_dir);
        self.leave_out_listed(&mut videos)?;
        Ok(videos)
    }

    /// Before `videos` become new clips: points every clip whose file is gone, or in a
    /// place that cannot be reached, at the one that is its file. This is what brings a
    /// Library back whose whole folder was moved to another drive. Returns the clips and
    /// their files.
    pub fn reattach_videos(&self, videos: &[UnlistedVideo]) -> Result<Vec<(String, PathBuf)>> {
        let sizes: HashSet<u64> = videos.iter().map(|v| v.file_size_bytes).collect();
        let orphans = self.clips_without_file("", |size| sizes.contains(&size))?;
        self.give_back(&orphans, videos)
    }

    /// Whether a clip names one of [`Self::unlisted_videos`] by now.
    pub fn is_listed(&self, file: &Path) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM clips WHERE file_path = ?1 COLLATE NOCASE)",
            params![file.to_string_lossy()],
            |r| r.get(0),
        )?)
    }

    /// The games of the clips whose files LumaClip named, by the name they have there
    /// ([`OwnFileName::game`], in lower case): the game's real name and its program.
    pub fn games_by_file_name(&self) -> Result<HashMap<String, (String, String)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT file_path, game_name, game_exe FROM clips ORDER BY created_at")?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, (r.get::<_, String>(1)?, r.get::<_, String>(2)?)))
        })?;
        let mut games = HashMap::new();
        for row in rows {
            let (file, game) = row?;
            let stem = Path::new(&file).file_stem().map(|s| s.to_string_lossy().into_owned());
            if let Some(own) = stem.as_deref().and_then(OwnFileName::read) {
                games.insert(own.game.to_lowercase(), game);
            }
        }
        Ok(games)
    }

    fn clips_without_file(&self, which: &str, size: impl Fn(u64) -> bool) -> Result<Vec<Orphan>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT id, title, game_name, file_path, file_size_bytes, duration_ms FROM clips
             WHERE trashed_at IS NULL AND file_size_bytes > 0 {which}"
        ))?;
        let rows = stmt.query_map([], |r| {
            Ok(Orphan {
                id: r.get(0)?,
                title: r.get(1)?,
                game_name: r.get(2)?,
                file_path: PathBuf::from(r.get::<_, String>(3)?),
                file_size_bytes: r.get::<_, i64>(4)?.max(0) as u64,
                duration_ms: r.get::<_, i64>(5)?.max(0) as u64,
            })
        })?;
        let mut orphans = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        let mut folders = Folders::default();
        orphans.retain(|o| size(o.file_size_bytes) && !folders.has(&o.file_path));
        Ok(orphans)
    }

    /// Takes the videos out that a clip names, also one that is missing or in the bin.
    fn leave_out_listed(&self, videos: &mut Vec<UnlistedVideo>) -> Result<()> {
        if videos.is_empty() {
            return Ok(());
        }
        let mut stmt = self.conn.prepare("SELECT file_path FROM clips")?;
        let listed = stmt
            .query_map([], |r| Ok(PathBuf::from(r.get::<_, String>(0)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let paths: HashSet<String> = listed.iter().map(lower).collect();
        let mut by_name: HashMap<String, Vec<&Path>> = HashMap::new();
        for path in &listed {
            if let (Some(name), Some(folder)) = (path.file_name(), path.parent()) {
                by_name.entry(lower(name)).or_default().push(folder);
            }
        }
        let mut folders = Folders::default();
        videos.retain(|video| {
            if paths.contains(&lower(&video.path)) {
                return false;
            }
            // The same folder can be written in two ways: a second drive letter, a link.
            let (Some(name), Some(folder)) = (video.path.file_name(), video.path.parent()) else {
                return false;
            };
            !by_name.get(&lower(name)).is_some_and(|others| {
                others
                    .iter()
                    .any(|other| folders.real(other).is_some_and(|other| Some(other) == folders.real(folder)))
            })
        });
        Ok(())
    }

    /// Points clips at the videos that are theirs: the same size to the byte and the same
    /// length. Only when both are the only ones for each other: of two copies nobody can
    /// say which one is meant.
    fn give_back(&self, orphans: &[Orphan], videos: &[UnlistedVideo]) -> Result<Vec<(String, PathBuf)>> {
        let mut pairs: Vec<(usize, usize)> = Vec::new();
        for (v, video) in videos.iter().enumerate() {
            let same_size = |o: &&Orphan| o.file_size_bytes == video.file_size_bytes;
            if !orphans.iter().any(|o| same_size(&o)) {
                continue;
            }
            let Some(length) = mp4_length_ms(&video.path) else {
                continue;
            };
            pairs.extend(orphans.iter().enumerate().filter_map(|(o, orphan)| {
                let fits = same_size(&orphan) && orphan.duration_ms.abs_diff(length) <= SAME_LENGTH_WITHIN_MS;
                fits.then_some((o, v))
            }));
        }
        let mut given = Vec::new();
        // The storage rule spares what has just come back.
        let now = Utc::now().to_rfc3339();
        for &(o, v) in &pairs {
            if pairs.iter().filter(|(other_o, other_v)| *other_o == o || *other_v == v).count() > 1 {
                continue;
            }
            let (orphan, video) = (&orphans[o], &videos[v]);
            let changed = self.conn.execute(
                "UPDATE clips SET file_path = ?3, title = COALESCE(?4, title), missing_since = NULL,
                 taken_back_at = ?5 WHERE id = ?1 AND file_path = ?2 AND trashed_at IS NULL",
                params![
                    orphan.id,
                    orphan.file_path.to_string_lossy(),
                    video.path.to_string_lossy(),
                    orphan.title_from(&video.path),
                    now,
                ],
            )?;
            if changed > 0 {
                tracing::info!("Clip {} has its file again under another name or in another folder", orphan.id);
                given.push((orphan.id.clone(), video.path.clone()));
            }
        }
        Ok(given)
    }
}

/// The length of an MP4 file, from its header (`moov`, `mvhd`).
fn mp4_length_ms(path: &Path) -> Option<u64> {
    let mut file = File::open(path).ok()?;
    let end = file.metadata().ok()?.len();
    let (from, to) = find_box(&mut file, 0, end, b"moov")?;
    let (from, _) = find_box(&mut file, from, to, b"mvhd")?;
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut head = [0u8; 32];
    file.read_exact(&mut head).ok()?;
    let number = |at: usize, bytes: usize| head[at..at + bytes].iter().fold(0u64, |n, &b| n << 8 | u64::from(b));
    // Version 1 has its times in 64 bits.
    let (timescale, duration) = match head[0] {
        0 => (number(12, 4), number(16, 4)),
        _ => (number(20, 4), number(24, 8)),
    };
    (timescale > 0).then(|| (u128::from(duration) * 1000 / u128::from(timescale)) as u64)
}

/// Where the contents of the box `name` begin and end, among the boxes between `from` and
/// `to`.
fn find_box(file: &mut File, from: u64, to: u64, name: &[u8; 4]) -> Option<(u64, u64)> {
    let mut at = from;
    // Far more boxes than there are at one level: in a damaged file this is no video.
    for _ in 0..1000 {
        file.seek(SeekFrom::Start(at)).ok()?;
        let mut head = [0u8; 8];
        file.read_exact(&mut head).ok()?;
        let mut contents = at + 8;
        let mut size = u64::from(u32::from_be_bytes(head[..4].try_into().ok()?));
        if size == 1 {
            let mut large = [0u8; 8];
            file.read_exact(&mut large).ok()?;
            size = u64::from_be_bytes(large);
            contents += 8;
        } else if size == 0 {
            size = to - at;
        }
        let end = at.checked_add(size).filter(|&end| end >= contents && end <= to)?;
        if &head[4..] == name {
            return Some((contents, end));
        }
        at = end;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClipRecord, TidyRules};

    /// A clips folder of its own, and a catalogue.
    struct Library {
        dir: PathBuf,
        cat: ClipCatalog,
    }

    impl Drop for Library {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    const OWN_NAME: &str = "Hades_II_2026-03-14_20-11-05_123_1a2b3c4d";

    /// A file that is an MP4 as far as its header goes.
    fn mp4(length_ms: u32, bytes: usize) -> Vec<u8> {
        let atom = |name: &[u8; 4], contents: &[u8]| {
            let mut b = (contents.len() as u32 + 8).to_be_bytes().to_vec();
            b.extend_from_slice(name);
            b.extend_from_slice(contents);
            b
        };
        let mut mvhd = vec![0u8; 12];
        mvhd.extend_from_slice(&1000u32.to_be_bytes());
        mvhd.extend_from_slice(&length_ms.to_be_bytes());
        mvhd.extend_from_slice(&[0u8; 80]);
        let mut file = atom(b"ftyp", b"isom0000");
        file.extend(atom(b"mdat", &vec![7u8; bytes]));
        file.extend(atom(b"moov", &atom(b"mvhd", &mvhd)));
        file
    }

    impl Library {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("lumaclip_lost_{label}_{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self { dir, cat: ClipCatalog::open_in_memory().unwrap() }
        }

        fn path(&self, name: &str) -> PathBuf {
            self.dir.join(name)
        }

        fn write(&self, name: &str, contents: &[u8]) {
            std::fs::create_dir_all(self.path(name).parent().unwrap()).unwrap();
            std::fs::write(self.path(name), contents).unwrap();
        }

        /// A clip with a star and a file.
        fn clip(&self, id: &str, file: &str, title: &str, length_ms: u32, bytes: usize) {
            let contents = mp4(length_ms, bytes);
            self.write(file, &contents);
            self.cat
                .insert_clip(&ClipRecord {
                    id: id.into(),
                    title: title.into(),
                    game_name: "Hades II".into(),
                    game_exe: "Hades2.exe".into(),
                    file_path: self.path(file),
                    duration_ms: length_ms.into(),
                    file_size_bytes: contents.len() as u64,
                    starred: true,
                    ..Default::default()
                })
                .unwrap();
        }

        /// The user does something in Explorer and the clip is found to be missing.
        fn rename(&self, id: &str, from: &str, to: &str) {
            std::fs::create_dir_all(self.path(to).parent().unwrap()).unwrap();
            std::fs::rename(self.path(from), self.path(to)).unwrap();
            self.set(id, "missing_since");
        }

        fn set(&self, id: &str, column: &str) {
            self.cat
                .conn
                .execute(&format!("UPDATE clips SET {column} = '2026-03-15T00:00:00Z' WHERE id = ?1"), [id])
                .unwrap();
        }

        fn is_missing(&self, id: &str) -> bool {
            self.cat
                .conn
                .query_row("SELECT missing_since IS NOT NULL FROM clips WHERE id = ?1", [id], |r| r.get(0))
                .unwrap()
        }

        fn get(&self, id: &str) -> ClipRecord {
            self.cat.get_clip(id).unwrap().unwrap()
        }

        fn unlisted(&self) -> Vec<String> {
            let mut names: Vec<String> = self
                .cat
                .unlisted_videos(&self.dir)
                .unwrap()
                .iter()
                .map(|v| v.path.strip_prefix(&self.dir).unwrap().to_string_lossy().replace('\\', "/"))
                .collect();
            names.sort();
            names
        }
    }

    /// As after a new drive: the folder of the older clips was moved into the clips folder,
    /// and "Look for lost clips" finds it.
    #[test]
    fn a_clip_that_has_its_file_again_is_not_the_first_to_go() {
        let lib = Library::new("spared");
        lib.clip("old", "old drive/old.mp4", "Old", 60_000, 500);
        lib.set("old", "created_at");
        lib.clip("just-saved", "Clips/new.mp4", "New", 30_000, 900);
        // As large as the limit by itself.
        lib.cat
            .conn
            .execute_batch(
                "UPDATE clips SET starred = 0;
                 UPDATE clips SET file_size_bytes = 1 << 30 WHERE id = 'just-saved';",
            )
            .unwrap();
        std::fs::rename(lib.path("old drive"), lib.path("Clips/old drive")).unwrap();
        let clips_dir = lib.path("Clips");
        let videos = lib.cat.unlisted_videos(&clips_dir).unwrap();
        assert_eq!(lib.cat.reattach_videos(&videos).unwrap()[0].0, "old");
        let rules =
            TidyRules { max_gb: 1, keep: &|id| id == "just-saved", clips_dir: &clips_dir, now: Utc::now() };
        let receipt = lib.cat.tidy(&rules, &mut |file| panic!("{}", file.display())).unwrap();
        assert!(receipt.over_bytes > 0, "over the limit, and still it stays");
    }

    const AUTOMATIC: &str = "Hades II — Mar 14 20:11";

    #[test]
    fn a_clip_renamed_in_explorer_keeps_everything_and_takes_the_name() {
        let lib = Library::new("renamed");
        lib.clip("a", &format!("{OWN_NAME}.mp4"), AUTOMATIC, 60_000, 500);
        lib.rename("a", &format!("{OWN_NAME}.mp4"), "First win.mp4");
        assert_eq!(lib.cat.reattach_moved_files(&lib.dir).unwrap(), 1);
        let clip = lib.get("a");
        assert_eq!((clip.file_path, clip.title.as_str(), clip.starred), (lib.path("First win.mp4"), "First win", true));
        assert!(!lib.is_missing("a"));
        // Again, by another name: the name of the clip was the name of the file.
        lib.rename("a", "First win.mp4", "First win ever.mp4");
        assert_eq!(lib.cat.reattach_moved_files(&lib.dir).unwrap(), 1);
        assert_eq!(lib.get("a").title, "First win ever");
    }

    #[test]
    fn a_clip_moved_to_a_folder_below_keeps_its_name() {
        let lib = Library::new("moved");
        lib.clip("a", &format!("{OWN_NAME}.mp4"), AUTOMATIC, 60_000, 500);
        lib.rename("a", &format!("{OWN_NAME}.mp4"), &format!("Hades II/2026/{OWN_NAME}.mp4"));
        assert_eq!(lib.cat.reattach_moved_files(&lib.dir).unwrap(), 1);
        let clip = lib.get("a");
        assert_eq!(clip.file_path, lib.dir.join("Hades II").join("2026").join(format!("{OWN_NAME}.mp4")));
        assert_eq!(clip.title, AUTOMATIC);
    }

    #[test]
    fn a_name_given_in_the_library_is_not_replaced_by_the_name_of_a_file() {
        let lib = Library::new("titled");
        lib.clip("a", "a.mp4", "The good one", 60_000, 500);
        lib.rename("a", "a.mp4", "b.mp4");
        // Something added to LumaClip's own name is no name for a clip.
        lib.clip("c", &format!("{OWN_NAME}.mp4"), AUTOMATIC, 60_000, 700);
        lib.rename("c", &format!("{OWN_NAME}.mp4"), &format!("{OWN_NAME} - Copy.mp4"));
        assert_eq!(lib.cat.reattach_moved_files(&lib.dir).unwrap(), 2);
        assert_eq!(lib.get("a").title, "The good one");
        assert_eq!(lib.get("c").title, AUTOMATIC);
    }

    #[test]
    fn of_two_that_fit_neither_is_taken() {
        let lib = Library::new("two");
        // One clip and two copies of its file.
        lib.clip("a", "a.mp4", "A", 60_000, 500);
        lib.write("copy.mp4", &mp4(60_000, 500));
        lib.rename("a", "a.mp4", "b.mp4");
        // Two clips and one file that could be either's.
        lib.clip("c", "c.mp4", "C", 30_000, 900);
        lib.clip("d", "d.mp4", "D", 30_000, 900);
        lib.rename("c", "c.mp4", "e.mp4");
        std::fs::remove_file(lib.path("d.mp4")).unwrap();
        lib.set("d", "missing_since");
        assert_eq!(lib.cat.reattach_moved_files(&lib.dir).unwrap(), 0);
        assert!(["a", "c", "d"].iter().all(|id| lib.is_missing(id)));
        // With one of the copies gone it is clear.
        std::fs::remove_file(lib.path("copy.mp4")).unwrap();
        assert_eq!(lib.cat.reattach_moved_files(&lib.dir).unwrap(), 1);
        assert_eq!(lib.get("a").file_path, lib.path("b.mp4"));
    }

    #[test]
    fn the_same_size_is_not_enough() {
        let lib = Library::new("length");
        lib.clip("a", "a.mp4", "A", 60_000, 500);
        std::fs::remove_file(lib.path("a.mp4")).unwrap();
        lib.set("a", "missing_since");
        lib.write("another.mp4", &mp4(61_000, 500));
        lib.write("no video.mp4", &vec![0u8; mp4(60_000, 500).len()]);
        assert_eq!(lib.cat.reattach_moved_files(&lib.dir).unwrap(), 0);
        // Made smaller once: the entry still has the length from before.
        lib.write("another.mp4", &mp4(60_034, 500));
        assert_eq!(lib.cat.reattach_moved_files(&lib.dir).unwrap(), 1);
    }

    #[test]
    fn a_file_that_belongs_to_a_clip_is_left_to_it() {
        let lib = Library::new("taken");
        lib.clip("a", "a.mp4", "A", 60_000, 500);
        lib.clip("its twin", "b.mp4", "B", 60_000, 500);
        lib.clip("in the bin", "c.mp4", "C", 60_000, 500);
        lib.set("in the bin", "trashed_at");
        std::fs::remove_file(lib.path("a.mp4")).unwrap();
        lib.set("a", "missing_since");
        assert_eq!(lib.cat.reattach_moved_files(&lib.dir).unwrap(), 0);
        assert_eq!(lib.unlisted(), Vec::<String>::new());
        // Its own file is back and there is a copy: the clip stays with its own.
        lib.write("a.mp4", &mp4(60_000, 500));
        lib.write("copy.mp4", &mp4(60_000, 500));
        assert_eq!(lib.cat.reattach_moved_files(&lib.dir).unwrap(), 0);
        assert_eq!(lib.unlisted(), ["copy.mp4"]);
    }

    #[test]
    fn a_library_whose_folder_was_moved_comes_back_with_its_stars() {
        let lib = Library::new("drive");
        lib.clip("a", "old drive/a.mp4", "A", 60_000, 500);
        lib.clip("b", "old drive/b.mp4", "B", 30_000, 900);
        std::fs::rename(lib.path("old drive"), lib.path("Clips")).unwrap();
        // Its folder is away, so nobody has called these clips missing.
        assert_eq!(lib.cat.reattach_moved_files(&lib.path("Clips")).unwrap(), 0);
        let found = lib.cat.unlisted_videos(&lib.path("Clips")).unwrap();
        assert_eq!(found.len(), 2);
        let mut back = lib.cat.reattach_videos(&found).unwrap();
        back.sort();
        assert_eq!(
            back,
            [("a".to_string(), lib.path("Clips").join("a.mp4")), ("b".to_string(), lib.path("Clips").join("b.mp4"))]
        );
        assert_eq!(lib.get("a").file_path, lib.path("Clips").join("a.mp4"));
        assert!(lib.cat.unlisted_videos(&lib.path("Clips")).unwrap().is_empty());
    }

    #[test]
    fn only_finished_videos_in_the_clips_folder_are_found() {
        let lib = Library::new("find");
        lib.clip("known", "Known.mp4", "K", 1000, 10);
        for name in [
            "lost.mp4",
            "Hades II/deeper/LOST TOO.MP4",
            "empty.mp4",
            "notes.txt",
            "a.mp4.tmp",
            "a.tmp.mp4",
            ".overwrite_1.mp4",
            ".shrink_1.try2.mp4",
            "a.mp4.lumaclip-old",
        ] {
            lib.write(name, if name == "empty.mp4" { b"" } else { b"something" });
        }
        assert_eq!(lib.unlisted(), ["Hades II/deeper/LOST TOO.MP4", "lost.mp4"]);
        // The same folder, written in another way.
        let respelled = lib.dir.join("Hades II").join("..");
        let found = lib.cat.unlisted_videos(&respelled).unwrap();
        assert!(!found.iter().any(|v| v.path.ends_with("Known.mp4")), "{found:?}");
        assert!(lib.cat.is_listed(&lib.path("kNOWN.mp4")).unwrap());
        assert!(!lib.cat.is_listed(&lib.path("lost.mp4")).unwrap());
        // A folder that is not there holds nothing.
        assert!(lib.cat.unlisted_videos(&lib.path("nowhere")).unwrap().is_empty());
    }

    #[test]
    fn a_link_does_not_lead_out_of_the_clips_folder() {
        let lib = Library::new("link");
        lib.write("outside/private.mp4", b"something");
        lib.write("Clips/inside.mp4", b"something");
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(lib.path("Clips").join("link"))
            .arg(lib.path("outside"))
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        assert!(lib.path("Clips").join("link").join("private.mp4").is_file());
        let found = lib.cat.unlisted_videos(&lib.path("Clips")).unwrap();
        assert_eq!(found.iter().map(|v| v.path.clone()).collect::<Vec<_>>(), [lib.path("Clips").join("inside.mp4")]);
    }

    #[test]
    fn a_file_name_says_which_game_and_when() {
        let local = |text| {
            let time = NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S%.3f").unwrap();
            Local.from_local_datetime(&time).earliest().unwrap().to_utc()
        };
        let recorded_at = local("2026-03-14 20:11:05.123");
        let named = |game: &str, trimmed, extended| {
            Some(OwnFileName { game: game.into(), recorded_at, trimmed, extended })
        };
        let own = OwnFileName::read;
        assert_eq!(own(OWN_NAME), named("Hades_II", false, false));
        assert_eq!(own(&format!("{OWN_NAME}_trim_5e6f7a8b")), named("Hades_II", true, false));
        assert_eq!(own(&format!("{OWN_NAME}_trim_5e6f7a8b_trim_00000000")), named("Hades_II", true, false));
        assert_eq!(own(&format!("{OWN_NAME} the boss")), named("Hades_II", false, true));
        assert_eq!(own(&format!("{OWN_NAME}_trim_5e6f")), named("Hades_II", false, true));
        assert_eq!(own("ドラゴン_2026-03-14_20-11-05_123_1a2b3c4d"), named("ドラゴン", false, false));
        for other in [
            "",
            "First win",
            "2026-03-14_20-11-05_123_1a2b3c4d",
            "Hades_II_2026-03-14_20-11-05_123_not-hexa",
            "Hades_II_2026-13-14_20-11-05_123_1a2b3c4d",
            "Hades_II_2026-03-14_20-11-05",
            "Hades II 2026.03.14 - 20.11.05.04.DVR",
            "_ドラゴンクエスト_ドラゴンクエスト_ドラゴンクエスト",
        ] {
            assert_eq!(own(other), None, "{other}");
        }
    }

    #[test]
    fn the_name_of_a_game_is_the_one_its_other_clips_have() {
        let lib = Library::new("games");
        lib.clip("a", &format!("{OWN_NAME}.mp4"), AUTOMATIC, 1000, 10);
        lib.clip("b", "First win.mp4", "First win", 1000, 20);
        let games = lib.cat.games_by_file_name().unwrap();
        assert_eq!(games.len(), 1);
        assert_eq!(games["hades_ii"], ("Hades II".to_string(), "Hades2.exe".to_string()));
    }

    #[test]
    fn a_title_that_lumaclip_gave_is_told_from_one_that_was_typed() {
        for title in [AUTOMATIC, "Hades II — Mar 14 20:11 (Trim)", "Hades II — Feb 29 00:00 (Trim) (Trim)", "", " "] {
            assert!(is_automatic_title(title, "Hades II"), "{title}");
        }
        for title in ["Hades II", "Hades II — the first win", "Other — Mar 14 20:11", "First win (Trim)"] {
            assert!(!is_automatic_title(title, "Hades II"), "{title}");
        }
    }

    #[test]
    fn the_length_is_read_from_the_header_and_garbage_has_none() {
        let lib = Library::new("header");
        let length = |contents: &[u8]| {
            lib.write("a.mp4", contents);
            mp4_length_ms(&lib.path("a.mp4"))
        };
        let plain = mp4(61_234, 300);
        assert_eq!(length(&plain), Some(61_234));
        assert_eq!(length(&plain[..plain.len() - 20]), None);
        assert_eq!(length(b""), None);
        assert_eq!(length(&[0u8; 64]), None);
        assert_eq!(length(&[0xff; 64]), None);

        // As LumaClip writes it: the footage first with a size in 64 bits, times in 64 bits.
        let mut large = 40u64.to_be_bytes().to_vec();
        large.extend_from_slice(&[1; 24]);
        let mut file = 1u32.to_be_bytes().to_vec();
        file.extend_from_slice(b"mdat");
        file.extend(large);
        let mut mvhd = 112u32.to_be_bytes().to_vec();
        mvhd.extend_from_slice(b"mvhd");
        mvhd.extend_from_slice(&[1, 0, 0, 0]);
        mvhd.extend_from_slice(&[0; 16]);
        mvhd.extend_from_slice(&90_000u32.to_be_bytes());
        mvhd.extend_from_slice(&(90_000u64 * 7200).to_be_bytes());
        mvhd.resize(112, 0);
        file.extend_from_slice(&120u32.to_be_bytes());
        file.extend_from_slice(b"moov");
        file.extend(mvhd);
        assert_eq!(length(&file), Some(7_200_000));
    }
}
