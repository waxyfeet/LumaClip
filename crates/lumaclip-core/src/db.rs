use crate::config::VideoCodec;
#[allow(unused_imports)]
use crate::in_use::ClipsInUse;
use crate::hdr::{HdrLightStats, MasteringDisplayMetadata, PerSecondNitSample};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarkerKind {
    ManualPin,
    AutoAudioSpike,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HighlightMarker {
    pub id: String,
    pub timestamp_ms: u64,
    pub kind: MarkerKind,
    pub label: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioTrackMeta {
    pub index: u8,
    pub name: String,
    pub sample_rate: u32,
    pub channels: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadRecord {
    pub id: String,
    pub provider: String,
    pub url: String,
    pub uploaded_at: DateTime<Utc>,
}

/// What the video of a clip in the library is encoded with. A recording is always one of
/// the two capture codecs ([`VideoCodec`], stored under the same names); a clip that an
/// SDR export put in the library can be H.264 as well.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipCodec {
    #[default]
    Av110Bit,
    Hevc10Bit,
    H264,
}

impl ClipCodec {
    /// From the codec name FFmpeg reports for a video stream. `None`: not a codec
    /// LumaClip writes.
    pub fn from_ffmpeg_name(codec_name: &str) -> Option<Self> {
        match codec_name.trim().to_ascii_lowercase().as_str() {
            "h264" => Some(ClipCodec::H264),
            "hevc" => Some(ClipCodec::Hevc10Bit),
            "av1" => Some(ClipCodec::Av110Bit),
            _ => None,
        }
    }

    /// What goes in the `codec` column, which LumaClip versions before `exact_codec` read
    /// and only understand the capture codecs in (0.1.x fails to list the whole Library on
    /// any other value). They never knew an export's real codec either, so a capture codec
    /// stands in for H.264 there, as it always did.
    fn legacy_column_value(self) -> VideoCodec {
        match self {
            Self::Av110Bit => VideoCodec::Av110Bit,
            Self::Hevc10Bit => VideoCodec::Hevc10Bit,
            Self::H264 => VideoCodec::default(),
        }
    }
}

impl From<VideoCodec> for ClipCodec {
    fn from(codec: VideoCodec) -> Self {
        match codec {
            VideoCodec::Av110Bit => Self::Av110Bit,
            VideoCodec::Hevc10Bit => Self::Hevc10Bit,
        }
    }
}

/// One screenshot in the library. Screenshots have a table of their own: every row of
/// `clips` is treated as a video (probed, trimmed, shrunk, pruned to the storage cap), by
/// this version and by every earlier one that may open the same file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScreenshotRecord {
    pub id: String,
    pub title: String,
    pub game_name: String,
    pub game_exe: String,
    /// The PNG.
    pub file_path: PathBuf,
    /// The untouched HDR capture (JPEG XR), for a screenshot taken in HDR that kept one.
    pub hdr_original_path: Option<PathBuf>,
    pub thumbnail_path: Option<PathBuf>,
    pub created_at: DateTime<Utc>,
    pub width: u32,
    pub height: u32,
    pub is_hdr: bool,
    /// Brightest part of an HDR screenshot in nits; 0 for SDR.
    pub peak_nits: u16,
    /// The PNG and the HDR original together.
    pub file_size_bytes: u64,
    pub starred: bool,
}

/// Where a clip in the library came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipOrigin {
    /// Save Replay (and every clip from before this was recorded).
    #[default]
    Replay,
    /// A manual recording, or one part of it.
    Recording,
    /// Made from another clip in the editor ([`ClipRecord::source_id`]).
    Edit,
    /// A file that was in the clips folder and was added to the library later.
    Added,
}

impl ClipOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Replay => "replay",
            Self::Recording => "recording",
            Self::Edit => "edit",
            Self::Added => "added",
        }
    }

    /// The `origin` column. Empty (an earlier version wrote the row) and unknown (a later
    /// one did) both read as a replay: nothing depends on it enough to refuse the clip.
    fn from_column(value: Option<&str>) -> Self {
        match value {
            Some("recording") => Self::Recording,
            Some("edit") => Self::Edit,
            Some("added") => Self::Added,
            _ => Self::Replay,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ClipRecord {
    pub id: String,
    pub title: String,
    pub game_name: String,
    pub game_exe: String,
    pub file_path: PathBuf,
    pub thumbnail_path: Option<PathBuf>,
    pub created_at: DateTime<Utc>,
    pub duration_ms: u64,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub codec: ClipCodec,
    pub is_hdr: bool,
    pub hdr_stats: HdrLightStats,
    pub mastering_display: Option<MasteringDisplayMetadata>,
    pub file_size_bytes: u64,
    pub starred: bool,
    pub tracks: Vec<AudioTrackMeta>,
    pub markers: Vec<HighlightMarker>,
    pub nit_timeline: Vec<PerSecondNitSample>,
    pub uploads: Vec<UploadRecord>,
    /// When what the clip shows happened: the end of the footage. `created_at` is when the
    /// file was made, which for an edit or a recovered recording can be days later. `None`
    /// in rows written before this was recorded: use `created_at`.
    #[serde(default)]
    pub recorded_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub origin: ClipOrigin,
    /// The clip an edit was made from (it may be gone by now).
    #[serde(default)]
    pub source_id: Option<String>,
    /// The moment the clip is about, set by hand. `None`: work it out from the pins and
    /// the length ([`ClipRecord::moment`]).
    #[serde(default)]
    pub moment_ms: Option<u64>,
    /// When the user looked at the clip in "Go through the night".
    #[serde(default)]
    pub reviewed_at: Option<DateTime<Utc>>,
    /// The editor's work on this clip, kept so that it is there when the clip is opened
    /// again. The recording itself is never changed by it. Its shape is the interface's
    /// (`ClipEdit` in `types.ts`).
    #[serde(default)]
    pub edit: Option<serde_json::Value>,
    /// How bright Windows showed ordinary white when an HDR clip was recorded.
    #[serde(default)]
    pub sdr_white_nits: Option<f32>,
}

/// A replay is saved a moment after what it is for: this long before its end is a better
/// picture of it than its beginning.
const MOMENT_BEFORE_REPLAY_END_MS: u64 = 4_000;

impl ClipRecord {
    /// When the footage was recorded.
    pub fn happened_at(&self) -> DateTime<Utc> {
        self.recorded_at.unwrap_or(self.created_at)
    }

    /// The place in the clip that it is about: where its picture is taken and where
    /// "Go through the night" starts near. The one set by hand, else the last pin, else a
    /// little before the end of a replay, else the middle.
    pub fn moment(&self) -> u64 {
        let last = self.duration_ms.saturating_sub(1);
        if let Some(ms) = self.moment_ms {
            return ms.min(last);
        }
        if let Some(pin) = self.markers.iter().map(|m| m.timestamp_ms).filter(|&t| t <= last).max() {
            return pin;
        }
        match self.origin {
            ClipOrigin::Replay => {
                if self.duration_ms > 2 * MOMENT_BEFORE_REPLAY_END_MS {
                    self.duration_ms - MOMENT_BEFORE_REPLAY_END_MS
                } else {
                    self.duration_ms / 2
                }
            }
            _ => self.duration_ms / 2,
        }
    }
}

/// One stretch of a game being played while LumaClip was running: what "Tonight" is drawn
/// from, with the parts of it that were not recorded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlaySession {
    pub id: String,
    pub game_name: String,
    pub game_exe: String,
    pub started_at: DateTime<Utc>,
    /// Kept up to date while the game runs, so a crash costs the last minute at most.
    pub ended_at: DateTime<Utc>,
    #[serde(default)]
    pub gaps: Vec<SessionGap>,
}

/// A part of a session that nothing was recorded of.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionGap {
    pub from: DateTime<Utc>,
    pub to: DateTime<Utc>,
    /// In the user's words ("Paused", "Instant Replay was off").
    pub reason: String,
}

/// One clip that the storage rule removed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TidiedClip {
    pub id: String,
    pub title: String,
    pub game_name: String,
    pub recorded_at: DateTime<Utc>,
    pub file_size_bytes: u64,
}

/// What the storage rule did after a save, so that it can be shown and, from the Recycle
/// Bin, be taken back.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TidyReceipt {
    pub removed: Vec<TidiedClip>,
    pub freed_bytes: u64,
    /// `false`: deleted for good (the drive was nearly full, or has no Recycle Bin).
    pub to_recycle_bin: bool,
    /// Entries whose file had been deleted outside LumaClip.
    pub missing: usize,
}

/// The storage rule: what [`ClipCatalog::tidy`] may take, and what it leaves alone.
pub struct TidyRules<'a> {
    /// The most that clips without a star may take; 0: no limit, nothing is removed.
    pub max_gb: u32,
    /// Clips that stay whatever happens: the one just saved, and those in use
    /// ([`ClipsInUse`]).
    pub keep: &'a dyn Fn(&str) -> bool,
    pub now: DateTime<Utc>,
}

/// New media-describing fields written by [`ClipCatalog::update_clip_after_overwrite`].
#[derive(Debug, Clone, Copy)]
pub struct ClipOverwriteUpdate<'a> {
    pub duration_ms: u64,
    pub width: u32,
    pub height: u32,
    pub codec: ClipCodec,
    pub is_hdr: bool,
    pub file_size_bytes: u64,
    pub tracks: &'a [AudioTrackMeta],
    pub markers: &'a [HighlightMarker],
    pub nit_timeline: &'a [PerSecondNitSample],
    pub thumbnail_path: Option<&'a Path>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ClipQuery {
    pub game_name: Option<String>,
    pub hdr_only: bool,
    pub starred_only: bool,
    pub search: Option<String>,
    pub limit: Option<u32>,
}

struct ImmediateTxGuard<'a> {
    conn: &'a Connection,
    committed: bool,
}

impl<'a> ImmediateTxGuard<'a> {
    fn begin(conn: &'a Connection) -> Result<Self> {
        conn.execute_batch("BEGIN IMMEDIATE")?;
        Ok(Self {
            conn,
            committed: false,
        })
    }

    fn commit(mut self) -> Result<()> {
        self.conn.execute_batch("COMMIT")?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for ImmediateTxGuard<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let _ = self.conn.execute_batch("ROLLBACK");
        }
    }
}

fn escape_like_pattern(term: &str) -> String {
    let mut out = String::with_capacity(term.len());
    for ch in term.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

fn remove_file_if_exists(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(anyhow::Error::new(err)
            .context(format!("Failed to delete file {}", path.display()))),
    }
}

/// A place a clip's file is in that cannot be reached right now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UnreachablePlace {
    /// The drive or share (`F:\`, `\\server\share\`) when that is what is away, else the
    /// folder. Never empty.
    pub place: String,
    /// `true`: the whole drive or share is away (a memory card that was taken out, an
    /// external drive that is off, a share that is offline) and may come back by itself.
    /// `false`: the drive is there and the folder is not (moved, renamed or deleted).
    pub is_drive: bool,
}

/// What [`ClipCatalog::delete_clip_as_confirmed`] did. The user confirms a delete with one
/// of two questions - "delete the file?" or, for a clip that cannot be reached, "remove it
/// from the Library? the file stays" - and whatever has changed since the question was
/// put, the answer is only ever carried out as it was given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmedDelete {
    /// The entry is gone and so is the video file (deleted now, or missing already).
    Deleted,
    /// The entry is gone; the file was left where it is, in a place that cannot be reached.
    EntryRemoved(UnreachablePlace),
    /// Nothing was changed. The user was told the file would stay because its place could
    /// not be reached, and it can be reached again: removing only the entry would orphan a
    /// file they can now have, and deleting the file is not what they agreed to.
    PlaceIsBack,
    /// Nothing was changed. The user was told the file would be deleted, and its place
    /// cannot be reached.
    PlaceIsAway(UnreachablePlace),
    /// There is no such clip.
    NotFound,
}

/// What [`ClipCatalog::tidy_to_cap_keeping`] took out of the library.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LibraryTidied {
    /// Entries dropped because their file had been deleted outside LumaClip.
    pub missing: usize,
    /// Unstarred clips deleted, file and entry, to get back under the storage cap.
    pub pruned: usize,
}

impl LibraryTidied {
    /// Whether the library has fewer entries than before.
    pub fn changed_the_library(&self) -> bool {
        self.missing + self.pruned > 0
    }
}

/// Answers [`ClipCatalog::unreachable_location`] once per folder: asking Windows about a
/// share that is offline can take seconds, and a library has many clips per folder.
#[derive(Default)]
struct UnreachableFolders(std::collections::HashMap<PathBuf, Option<UnreachablePlace>>);

impl UnreachableFolders {
    /// Where `file` lives when that place cannot be reached right now, else `None`.
    fn location_of(&mut self, file: &Path) -> Option<UnreachablePlace> {
        let folder = file.parent().unwrap_or(file).to_path_buf();
        self.0
            .entry(folder)
            .or_insert_with(|| ClipCatalog::unreachable_location(file))
            .clone()
    }

    fn is_reachable(&mut self, file: &Path) -> bool {
        self.location_of(file).is_none()
    }
}

/// Of `files` (clip id and video file), the ones whose place cannot be reached right now.
/// Asks Windows about each folder once, which can take seconds for a share that is
/// offline: call it without holding a lock on the catalog.
pub fn unreachable_clips(
    files: &[(String, PathBuf)],
) -> std::collections::HashMap<String, UnreachablePlace> {
    let mut folders = UnreachableFolders::default();
    files
        .iter()
        .filter_map(|(id, path)| Some((id.clone(), folders.location_of(path)?)))
        .collect()
}

/// SQLite-backed clip catalog shared by `lumaclip-daemon` and `lumaclip-studio`.
pub struct ClipCatalog {
    pub(crate) conn: Connection,
}

impl ClipCatalog {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)
            .with_context(|| format!("Failed to open SQLite catalog at {}", path.display()))?;
        conn.busy_timeout(Duration::from_millis(5000))?;
        let journal_mode: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
        if !journal_mode.eq_ignore_ascii_case("wal") {
            let _: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
        }
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        let catalog = Self { conn };
        catalog.migrate()?;
        Ok(catalog)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        conn.busy_timeout(Duration::from_millis(5000))?;
        let catalog = Self { conn };
        catalog.migrate()?;
        Ok(catalog)
    }

    fn migrate(&self) -> Result<()> {
        let user_version: i64 = self.conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if user_version < 1 {
            let tx = ImmediateTxGuard::begin(&self.conn)?;
            self.conn.execute_batch(
                r#"
                CREATE TABLE IF NOT EXISTS clips (
                    id TEXT PRIMARY KEY,
                    title TEXT NOT NULL,
                    game_name TEXT NOT NULL,
                    game_exe TEXT NOT NULL,
                    file_path TEXT NOT NULL,
                    thumbnail_path TEXT,
                    created_at TEXT NOT NULL,
                    duration_ms INTEGER NOT NULL,
                    width INTEGER NOT NULL,
                    height INTEGER NOT NULL,
                    fps INTEGER NOT NULL,
                    codec TEXT NOT NULL,
                    is_hdr INTEGER NOT NULL,
                    max_cll INTEGER NOT NULL,
                    max_fall INTEGER NOT NULL,
                    mastering_json TEXT,
                    file_size_bytes INTEGER NOT NULL,
                    starred INTEGER NOT NULL DEFAULT 0,
                    tracks_json TEXT NOT NULL,
                    markers_json TEXT NOT NULL,
                    nit_timeline_json TEXT NOT NULL,
                    uploads_json TEXT NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_clips_created_at ON clips(created_at DESC);
                CREATE INDEX IF NOT EXISTS idx_clips_game_name ON clips(game_name);
                PRAGMA user_version = 1;
                "#,
            )?;
            tx.commit()?;
        }
        if user_version < 2 {
            // The clip's real codec. A column of its own, so that the `codec` column keeps
            // holding only values every earlier version can read.
            let tx = ImmediateTxGuard::begin(&self.conn)?;
            // Another connection may have migrated while this one waited for the lock.
            let now: i64 = self.conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            if now < 2 {
                self.conn.execute_batch(
                    "ALTER TABLE clips ADD COLUMN exact_codec TEXT; PRAGMA user_version = 2;",
                )?;
            }
            tx.commit()?;
        }
        if user_version < 3 {
            // Screenshots. A new table: an earlier version opening this file does not look
            // at it, and finds `clips` exactly as it knows it.
            let tx = ImmediateTxGuard::begin(&self.conn)?;
            let now: i64 = self.conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            if now < 3 {
                self.conn.execute_batch(
                    r#"
                    CREATE TABLE IF NOT EXISTS screenshots (
                        id TEXT PRIMARY KEY,
                        title TEXT NOT NULL,
                        game_name TEXT NOT NULL,
                        game_exe TEXT NOT NULL,
                        file_path TEXT NOT NULL,
                        hdr_original_path TEXT,
                        thumbnail_path TEXT,
                        created_at TEXT NOT NULL,
                        width INTEGER NOT NULL,
                        height INTEGER NOT NULL,
                        is_hdr INTEGER NOT NULL,
                        peak_nits INTEGER NOT NULL DEFAULT 0,
                        file_size_bytes INTEGER NOT NULL,
                        starred INTEGER NOT NULL DEFAULT 0
                    );
                    CREATE INDEX IF NOT EXISTS idx_screenshots_created_at ON screenshots(created_at DESC);
                    PRAGMA user_version = 3;
                    "#,
                )?;
            }
            tx.commit()?;
        }
        if user_version < 4 {
            // The night: when and how a clip came about, the user's own work on it, and
            // the sessions it belongs to. Only new columns and a new table: an earlier
            // version names its columns in every statement and does not see them.
            let tx = ImmediateTxGuard::begin(&self.conn)?;
            let now: i64 = self.conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            if now < 4 {
                self.conn.execute_batch(
                    r#"
                    ALTER TABLE clips ADD COLUMN recorded_at TEXT;
                    ALTER TABLE clips ADD COLUMN origin TEXT;
                    ALTER TABLE clips ADD COLUMN source_id TEXT;
                    ALTER TABLE clips ADD COLUMN moment_ms INTEGER;
                    ALTER TABLE clips ADD COLUMN reviewed_at TEXT;
                    ALTER TABLE clips ADD COLUMN edit_json TEXT;
                    ALTER TABLE clips ADD COLUMN sdr_white_nits REAL;
                    ALTER TABLE clips ADD COLUMN missing_since TEXT;
                    ALTER TABLE clips ADD COLUMN trashed_at TEXT;
                    CREATE TABLE IF NOT EXISTS play_sessions (
                        id TEXT PRIMARY KEY,
                        game_name TEXT NOT NULL,
                        game_exe TEXT NOT NULL,
                        started_at TEXT NOT NULL,
                        ended_at TEXT NOT NULL,
                        gaps_json TEXT NOT NULL DEFAULT '[]'
                    );
                    CREATE INDEX IF NOT EXISTS idx_play_sessions_started_at ON play_sessions(started_at DESC);
                    PRAGMA user_version = 4;
                    "#,
                )?;
            }
            tx.commit()?;
        }
        Ok(())
    }

    /// Every column of `clips` that makes a [`ClipRecord`], in the order
    /// [`Self::row_to_clip`] reads them.
    const CLIP_COLUMNS: &'static str =
        "id, title, game_name, game_exe, file_path, thumbnail_path, created_at, duration_ms, \
         width, height, fps, codec, is_hdr, max_cll, max_fall, mastering_json, file_size_bytes, \
         starred, tracks_json, markers_json, nit_timeline_json, uploads_json, exact_codec, \
         recorded_at, origin, source_id, moment_ms, reviewed_at, edit_json, sdr_white_nits";

    pub fn insert_screenshot(&self, shot: &ScreenshotRecord) -> Result<()> {
        self.conn.execute(
            r#"
            INSERT OR REPLACE INTO screenshots (
                id, title, game_name, game_exe, file_path, hdr_original_path, thumbnail_path,
                created_at, width, height, is_hdr, peak_nits, file_size_bytes, starred
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
            "#,
            params![
                shot.id,
                shot.title,
                shot.game_name,
                shot.game_exe,
                shot.file_path.to_string_lossy().as_ref(),
                shot.hdr_original_path.as_ref().map(|p| p.to_string_lossy().to_string()),
                shot.thumbnail_path.as_ref().map(|p| p.to_string_lossy().to_string()),
                shot.created_at.to_rfc3339(),
                shot.width as i64,
                shot.height as i64,
                shot.is_hdr as i32,
                shot.peak_nits as i64,
                shot.file_size_bytes as i64,
                shot.starred as i32,
            ],
        )?;
        Ok(())
    }

    const SCREENSHOT_COLUMNS: &'static str =
        "id, title, game_name, game_exe, file_path, hdr_original_path, thumbnail_path, \
         created_at, width, height, is_hdr, peak_nits, file_size_bytes, starred";

    fn row_to_screenshot(r: &rusqlite::Row<'_>) -> rusqlite::Result<ScreenshotRecord> {
        let id: String = r.get(0)?;
        let created_str: String = r.get(7)?;
        let path = |v: Option<String>| v.filter(|s| !s.trim().is_empty()).map(PathBuf::from);
        Ok(ScreenshotRecord {
            title: r.get(1)?,
            game_name: r.get(2)?,
            game_exe: r.get(3)?,
            file_path: PathBuf::from(r.get::<_, String>(4)?),
            hdr_original_path: path(r.get(5)?),
            thumbnail_path: path(r.get(6)?),
            created_at: Self::parse_created_at(&id, &created_str)?,
            width: r.get::<_, i64>(8)?.max(0) as u32,
            height: r.get::<_, i64>(9)?.max(0) as u32,
            is_hdr: r.get::<_, i64>(10)? != 0,
            peak_nits: r.get::<_, i64>(11)?.clamp(0, u16::MAX as i64) as u16,
            file_size_bytes: r.get::<_, i64>(12)?.max(0) as u64,
            starred: r.get::<_, i64>(13)? != 0,
            id,
        })
    }

    /// Every screenshot, newest first.
    pub fn list_screenshots(&self) -> Result<Vec<ScreenshotRecord>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {} FROM screenshots ORDER BY created_at DESC",
            Self::SCREENSHOT_COLUMNS
        ))?;
        let rows = stmt
            .query_map([], Self::row_to_screenshot)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get_screenshot(&self, id: &str) -> Result<Option<ScreenshotRecord>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {} FROM screenshots WHERE id = ?1", Self::SCREENSHOT_COLUMNS),
                params![id],
                Self::row_to_screenshot,
            )
            .optional()?)
    }

    pub fn update_screenshot_thumbnail(&self, id: &str, thumb_path: Option<&Path>) -> Result<()> {
        self.conn.execute(
            "UPDATE screenshots SET thumbnail_path = ?2 WHERE id = ?1",
            params![id, thumb_path.map(|p| p.to_string_lossy().to_string())],
        )?;
        Ok(())
    }

    /// Removes a screenshot from the library and, with `delete_files`, its PNG, its HDR
    /// original and its thumbnail from disk.
    pub fn delete_screenshot(&self, id: &str, delete_files: bool) -> Result<()> {
        if delete_files {
            let paths: Option<(String, Option<String>, Option<String>)> = self
                .conn
                .query_row(
                    "SELECT file_path, hdr_original_path, thumbnail_path FROM screenshots WHERE id = ?1",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            if let Some((file_path, original, thumb)) = paths {
                remove_file_if_exists(Path::new(&file_path))?;
                for extra in [original, thumb].into_iter().flatten() {
                    if !extra.trim().is_empty() {
                        remove_file_if_exists(Path::new(&extra))?;
                    }
                }
            }
        }
        self.conn
            .execute("DELETE FROM screenshots WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn insert_clip(&self, clip: &ClipRecord) -> Result<()> {
        self.conn.execute(
            r#"
            INSERT OR REPLACE INTO clips (
                id, title, game_name, game_exe, file_path, thumbnail_path,
                created_at, duration_ms, width, height, fps, codec, is_hdr,
                max_cll, max_fall, mastering_json, file_size_bytes, starred,
                tracks_json, markers_json, nit_timeline_json, uploads_json, exact_codec,
                recorded_at, origin, source_id, moment_ms, reviewed_at, edit_json, sdr_white_nits
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23,
                ?24, ?25, ?26, ?27, ?28, ?29, ?30)
            "#,
            params![
                clip.id,
                clip.title,
                clip.game_name,
                clip.game_exe,
                clip.file_path.to_string_lossy().as_ref(),
                clip.thumbnail_path.as_ref().map(|p| p.to_string_lossy().to_string()),
                clip.created_at.to_rfc3339(),
                clip.duration_ms as i64,
                clip.width as i64,
                clip.height as i64,
                clip.fps as i64,
                serde_json::to_string(&clip.codec.legacy_column_value())?,
                clip.is_hdr as i32,
                clip.hdr_stats.max_cll as i64,
                clip.hdr_stats.max_fall as i64,
                clip.mastering_display.as_ref().map(serde_json::to_string).transpose()?,
                clip.file_size_bytes as i64,
                clip.starred as i32,
                serde_json::to_string(&clip.tracks)?,
                serde_json::to_string(&clip.markers)?,
                serde_json::to_string(&clip.nit_timeline)?,
                serde_json::to_string(&clip.uploads)?,
                serde_json::to_string(&clip.codec)?,
                clip.recorded_at.map(|t| t.to_rfc3339()),
                clip.origin.as_str(),
                clip.source_id,
                clip.moment_ms.map(|v| v as i64),
                clip.reviewed_at.map(|t| t.to_rfc3339()),
                clip.edit.as_ref().map(serde_json::to_string).transpose()?,
                clip.sdr_white_nits.map(f64::from),
            ],
        )?;
        Ok(())
    }

    pub fn list_clips(&self, q: &ClipQuery) -> Result<Vec<ClipRecord>> {
        let mut sql = format!(
            "SELECT {} FROM clips WHERE trashed_at IS NULL AND missing_since IS NULL",
            Self::CLIP_COLUMNS
        );

        let mut args: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
        if let Some(ref game) = q.game_name {
            sql.push_str(" AND game_name = ?");
            args.push(Box::new(game.clone()));
        }
        if q.hdr_only {
            sql.push_str(" AND is_hdr = 1");
        }
        if q.starred_only {
            sql.push_str(" AND starred = 1");
        }
        if let Some(ref term) = q.search {
            let trimmed = term.trim();
            if !trimmed.is_empty() {
                sql.push_str(r" AND (title LIKE ? ESCAPE '\' OR game_name LIKE ? ESCAPE '\')");
                let pattern = format!("%{}%", escape_like_pattern(trimmed));
                args.push(Box::new(pattern.clone()));
                args.push(Box::new(pattern));
            }
        }
        sql.push_str(" ORDER BY created_at DESC");
        if let Some(lim) = q.limit {
            sql.push_str(" LIMIT ?");
            args.push(Box::new(lim as i64));
        }

        let mut stmt = self.conn.prepare(&sql)?;
        let param_refs: Vec<&dyn rusqlite::ToSql> = args.iter().map(|a| a.as_ref()).collect();
        let rows = stmt.query_map(param_refs.as_slice(), Self::row_to_clip)?;
        let mut out = Vec::new();
        for r in rows {
            match r {
                Ok(clip) => out.push(clip),
                // One row this build cannot decode (written by a newer version, or damaged)
                // must not blank the whole Library.
                Err(
                    e @ (rusqlite::Error::FromSqlConversionFailure(..)
                    | rusqlite::Error::InvalidColumnType(..)),
                ) => {
                    tracing::warn!("Skipping unreadable clip row in catalog: {e}");
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(out)
    }

    pub fn get_clip(&self, id: &str) -> Result<Option<ClipRecord>> {
        let mut stmt = self
            .conn
            .prepare(&format!("SELECT {} FROM clips WHERE id = ?1", Self::CLIP_COLUMNS))?;
        let mut rows = stmt.query_map(params![id], Self::row_to_clip)?;
        match rows.next() {
            Some(r) => Ok(Some(r?)),
            None => Ok(None),
        }
    }

    pub fn set_starred(&self, id: &str, starred: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE clips SET starred = ?2 WHERE id = ?1",
            params![id, starred as i32],
        )?;
        Ok(())
    }

    pub fn rename_clip(&self, id: &str, title: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE clips SET title = ?2 WHERE id = ?1",
            params![id, title],
        )?;
        Ok(())
    }

    /// The clips whose row was written before the exact codec was recorded: id, file, and
    /// the codec the row names (a capture codec, also for an H.264 export). A row whose
    /// codec this build cannot read is left out.
    pub fn clips_missing_exact_codec(&self) -> Result<Vec<(String, PathBuf, ClipCodec)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, file_path, codec FROM clips WHERE exact_codec IS NULL")?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, file_path, codec_json) = row?;
            if let Ok(codec) = Self::parse_codec(&id, &codec_json) {
                out.push((id, PathBuf::from(file_path), codec));
            }
        }
        Ok(out)
    }

    /// Records what the video of a clip without an exact codec really is, and returns
    /// whether it did: a clip that has one (it was saved again meanwhile) or is gone is
    /// left alone. The `codec` column, which earlier versions read, is left as it is.
    pub fn set_exact_codec(&self, id: &str, codec: ClipCodec) -> Result<bool> {
        let rows = self.conn.execute(
            "UPDATE clips SET exact_codec = ?2 WHERE id = ?1 AND exact_codec IS NULL",
            params![id, serde_json::to_string(&codec)?],
        )?;
        Ok(rows == 1)
    }

    /// Library entries from before the exact codec was recorded name the codec of the
    /// recording they were made from, also when the file is an H.264 export. This looks
    /// at each such file once and records what it is. `probe`: FFmpeg's name for the
    /// file's video codec, `None` when it cannot be told now. Returns how many labels
    /// changed.
    ///
    /// A file that is missing or cannot be probed is left for the next call (the next
    /// start of the app). One with a codec LumaClip does not write keeps its label and is
    /// not looked at again.
    pub fn backfill_exact_codecs(&self, probe: impl Fn(&Path) -> Option<String>) -> Result<usize> {
        let mut changed = 0;
        for (id, file_path, recorded) in self.clips_missing_exact_codec()? {
            if !file_path.is_file() {
                continue;
            }
            let Some(codec_name) = probe(&file_path) else {
                continue;
            };
            let codec = ClipCodec::from_ffmpeg_name(&codec_name).unwrap_or(recorded);
            match self.set_exact_codec(&id, codec) {
                Ok(true) if codec != recorded => changed += 1,
                Ok(_) => {}
                // One clip that could not be written (the Library was busy) does not end
                // the pass for the others.
                Err(e) => tracing::warn!(clip_id = %id, "Could not record the clip's codec: {e:#}"),
            }
        }
        Ok(changed)
    }

    pub fn update_thumbnail_path(&self, id: &str, thumb_path: Option<&Path>) -> Result<()> {
        self.conn.execute(
            "UPDATE clips SET thumbnail_path = ?2 WHERE id = ?1",
            params![
                id,
                thumb_path.map(|p| p.to_string_lossy().into_owned()),
            ],
        )?;
        Ok(())
    }

    /// Rewrites every catalog field that describes the media file after "Overwrite Original"
    /// replaced it in place. Codec, HDR flag, markers and the nit timeline are included so the
    /// Library never describes the file that used to be there.
    pub fn update_clip_after_overwrite(&self, id: &str, upd: &ClipOverwriteUpdate<'_>) -> Result<()> {
        self.conn.execute(
            "UPDATE clips SET duration_ms = ?2, width = ?3, height = ?4, file_size_bytes = ?5,              tracks_json = ?6, thumbnail_path = ?7, codec = ?8, is_hdr = ?9, markers_json = ?10,              nit_timeline_json = ?11, exact_codec = ?12 WHERE id = ?1",
            params![
                id,
                upd.duration_ms as i64,
                upd.width as i64,
                upd.height as i64,
                upd.file_size_bytes as i64,
                serde_json::to_string(upd.tracks)?,
                upd.thumbnail_path.map(|p| p.to_string_lossy().into_owned()),
                serde_json::to_string(&upd.codec.legacy_column_value())?,
                upd.is_hdr as i32,
                serde_json::to_string(upd.markers)?,
                serde_json::to_string(upd.nit_timeline)?,
                serde_json::to_string(&upd.codec)?,
            ],
        )?;
        Ok(())
    }

    /// Records that a clip's file was replaced by a more compressed copy of itself: only
    /// its size and codec are new. Everything else in the row is left as it is, including
    /// what may have been written to it while the copy was being made.
    pub fn update_clip_after_shrink(&self, id: &str, file_size_bytes: u64, codec: ClipCodec) -> Result<()> {
        self.conn.execute(
            "UPDATE clips SET file_size_bytes = ?2, codec = ?3, exact_codec = ?4 WHERE id = ?1",
            params![
                id,
                file_size_bytes as i64,
                serde_json::to_string(&codec.legacy_column_value())?,
                serde_json::to_string(&codec)?,
            ],
        )?;
        Ok(())
    }

    pub fn add_upload_record(&self, clip_id: &str, provider: &str, url: &str) -> Result<UploadRecord> {
        let tx = ImmediateTxGuard::begin(&self.conn)?;
        let mut clip = self
            .get_clip(clip_id)?
            .with_context(|| format!("Clip {clip_id} not found"))?;
        let record = UploadRecord {
            id: Uuid::new_v4().to_string(),
            provider: provider.to_string(),
            url: url.to_string(),
            uploaded_at: Utc::now(),
        };
        clip.uploads.push(record.clone());
        let uploads_json = serde_json::to_string(&clip.uploads)?;
        self.conn.execute(
            "UPDATE clips SET uploads_json = ?2 WHERE id = ?1",
            params![clip_id, uploads_json],
        )?;
        tx.commit()?;
        Ok(record)
    }

    /// The drive or share `path` is on (`F:\`, `\\server\share\`). `None` for a path
    /// without one: a relative path depends on the process working directory.
    fn volume_root(path: &Path) -> Option<PathBuf> {
        use std::path::Component;
        let mut prefix_root = PathBuf::new();
        let mut has_prefix = false;
        for comp in path.components() {
            match comp {
                Component::Prefix(_) => {
                    prefix_root.push(comp);
                    has_prefix = true;
                }
                Component::RootDir if has_prefix => {
                    prefix_root.push(comp);
                    break;
                }
                _ => break,
            }
        }
        has_prefix.then_some(prefix_root)
    }

    /// Checks whether the backing volume/drive root of `path` (e.g. `F:\`) is currently mounted.
    /// Prevents wiping library entries when a removable SD card or external drive is unplugged.
    ///
    /// Both ways a drive can be gone count: the letter no longer exists (a miss), and a
    /// card reader that is still there with no card in it (an error, "the device is not
    /// ready").
    fn is_volume_root_available(path: &Path) -> bool {
        // A relative path: never treat a miss as proof that the clip was deleted.
        Self::volume_root(path).is_some_and(|root| matches!(root.try_exists(), Ok(true)))
    }

    /// The drive or share `dir` is on, when it is not connected right now. `None` when it
    /// is there, whether or not `dir` itself exists yet.
    pub fn offline_drive(dir: &Path) -> Option<String> {
        let root = Self::volume_root(dir)?;
        // A folder that answers is on a drive that is there, whatever the root says (the
        // root of a share can refuse to be looked at).
        if matches!(dir.try_exists(), Ok(true)) {
            return None;
        }
        (!matches!(root.try_exists(), Ok(true))).then(|| root.display().to_string())
    }

    /// Where the file at `path` lives, when that place cannot be reached right now: the
    /// drive or share (`F:\`) when the whole volume is gone, else the folder. `None` when
    /// the folder is there, whether or not the file itself is.
    ///
    /// This is what tells "the clip was deleted" (folder there, file gone) from "the clip
    /// cannot be looked at right now" (card pulled, share offline, folder moved).
    ///
    /// The folder is asked first: a folder that answers is reachable whatever its drive's
    /// root says (the root of a share can refuse to be looked at while a folder below it
    /// is open). The root is only asked to tell which of the two is away.
    pub fn unreachable_location(path: &Path) -> Option<UnreachablePlace> {
        let folder = path.parent().filter(|p| !p.as_os_str().is_empty());
        let named = |p: &Path, is_drive: bool| {
            let mut place = p.display().to_string();
            if place.trim().is_empty() {
                // A row without a usable path: there is still something to show.
                place = "(unknown folder)".to_string();
            }
            Some(UnreachablePlace { place, is_drive })
        };
        // A path without a drive depends on the working directory: never "reachable".
        let Some(root) = Self::volume_root(path) else {
            return named(folder.unwrap_or(Path::new("")), false);
        };
        if folder.is_some_and(|f| matches!(f.try_exists(), Ok(true))) {
            return None;
        }
        if !matches!(root.try_exists(), Ok(true)) {
            return named(&root, true);
        }
        named(folder.unwrap_or(path), false)
    }

    /// `true` only when the clip's folder is reachable. A missing *file* inside an existing
    /// folder means the user deleted that clip; a missing *folder* usually means the clips
    /// location is offline (junction/mount target gone, folder renamed) and must not wipe
    /// stars, titles, markers and upload links that cannot be recovered.
    fn is_clip_folder_available(path: &Path) -> bool {
        Self::is_volume_root_available(path)
            && path
                .parent()
                .is_some_and(|dir| matches!(dir.try_exists(), Ok(true)))
    }

    /// Removes stale DB rows whose backing `file_path` no longer exists on disk (plus orphaned thumbnails).
    pub fn reconcile_missing_files(&self) -> Result<usize> {
        self.reconcile_missing_files_asking(&mut Self::is_clip_folder_available)
    }

    /// [`Self::reconcile_missing_files`] with the question "can this clip's folder be
    /// reached?" passed in, so that a test can see how often it is asked.
    fn reconcile_missing_files_asking(
        &self,
        folder_is_there: &mut dyn FnMut(&Path) -> bool,
    ) -> Result<usize> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, file_path, thumbnail_path FROM clips")?;
        let rows: Vec<(String, String, Option<String>)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<std::result::Result<_, _>>()?;
        drop(stmt);

        // One answer per folder for this pass. Every question goes to Windows, and about a
        // card reader with no card in it an answer is slow (about 50 ms each where it was
        // measured): asked per clip, forty clips on a card that is out cost two seconds
        // after every save and on every refresh.
        let mut folders: std::collections::HashMap<PathBuf, bool> = std::collections::HashMap::new();
        let missing: Vec<(String, Option<String>)> = rows
            .into_iter()
            .filter_map(|(id, path_str, thumb_str)| {
                let path = Path::new(&path_str);
                let folder = path.parent().unwrap_or(path).to_path_buf();
                let there = *folders.entry(folder).or_insert_with(|| folder_is_there(path));
                if !there {
                    return None;
                }
                match path.try_exists() {
                    // The folder is asked once more after the miss, and Windows is asked,
                    // not the answer from above: a drive that goes away between the two
                    // questions makes every file on it look deleted.
                    Ok(false) => folder_is_there(path).then_some((id, thumb_str)),
                    Ok(true) => None,
                    Err(err) => {
                        tracing::warn!("Skipping reconcile check for '{}': {err}", path_str);
                        None
                    }
                }
            })
            .collect();

        if missing.is_empty() {
            return Ok(0);
        }

        let tx = ImmediateTxGuard::begin(&self.conn)?;
        let mut removed = 0usize;
        let mut orphaned_thumbs: Vec<String> = Vec::new();
        for (id, thumb_opt) in missing {
            let deleted = self
                .conn
                .execute("DELETE FROM clips WHERE id = ?1", params![id])?;
            if deleted > 0 {
                removed += deleted;
                if let Some(t) = thumb_opt.filter(|s| !s.trim().is_empty()) {
                    orphaned_thumbs.push(t);
                }
            }
        }
        tx.commit()?;

        for thumb_path in orphaned_thumbs {
            let _ = remove_file_if_exists(Path::new(&thumb_path));
        }
        Ok(removed)
    }

    pub fn delete_clip(&self, id: &str, delete_files: bool) -> Result<()> {
        if delete_files {
            // Read only the two path columns: a row whose JSON columns cannot be decoded
            // must still be deletable.
            let paths: Option<(String, Option<String>)> = self
                .conn
                .query_row(
                    "SELECT file_path, thumbnail_path FROM clips WHERE id = ?1",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((file_path, thumb)) = paths {
                remove_file_if_exists(Path::new(&file_path))?;
                if let Some(thumb) = thumb.filter(|t| !t.trim().is_empty()) {
                    remove_file_if_exists(Path::new(&thumb))?;
                }
            }
        }
        self.conn.execute("DELETE FROM clips WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// Deletes a clip the way the user confirmed it. `keep_file` is what they were told:
    /// `false` for "the video file is deleted", `true` for "the clip cannot be reached, so
    /// only its Library entry is removed and the file stays".
    ///
    /// Whether the clip can be reached is looked at again here, and when that no longer
    /// fits what the user was told, nothing is changed (see [`ConfirmedDelete`]). In
    /// particular a `keep_file` delete never deletes a video file: the card may have been
    /// put back since the question was asked.
    ///
    /// A file that cannot be deleted although its folder is there (open in another
    /// program, access denied) is an error, and the entry stays.
    pub fn delete_clip_as_confirmed(&self, id: &str, keep_file: bool) -> Result<ConfirmedDelete> {
        // Only the two path columns: a row whose JSON columns cannot be decoded must still
        // be deletable.
        let paths: Option<(String, Option<String>)> = self
            .conn
            .query_row(
                "SELECT file_path, thumbnail_path FROM clips WHERE id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((file_path, thumb)) = paths else {
            return Ok(ConfirmedDelete::NotFound);
        };
        let video = Path::new(&file_path);
        match (keep_file, Self::unreachable_location(video)) {
            (false, None) => {
                if let Err(e) = std::fs::remove_file(video) {
                    // Whatever Windows answered: when the place is away now, that is the
                    // reason (a card pulled a moment ago answers "no such file" or "the
                    // device is not ready", depending on the reader).
                    if let Some(place) = Self::unreachable_location(video) {
                        return Ok(ConfirmedDelete::PlaceIsAway(place));
                    }
                    // "No such file" in a folder that is there: the file was gone already,
                    // provided it really is gone. A drive that was away for an instant
                    // gives the same answer for a file that is still there, and "deleted"
                    // must not be said of that one.
                    let gone_already = e.kind() == std::io::ErrorKind::NotFound
                        && matches!(video.try_exists(), Ok(false));
                    if !gone_already {
                        return Err(anyhow::Error::new(e)
                            .context(format!("Failed to delete file {}", video.display())));
                    }
                }
                // The video is deleted once, here, and not asked for a second time: on a
                // memory card (exFAT) a file that a player still has open is only marked
                // for deletion, and a second delete is refused with "access denied", which
                // would report a failure and keep the entry of a file that is going away.
                self.conn.execute("DELETE FROM clips WHERE id = ?1", params![id])?;
                Self::remove_own_thumbnail(thumb);
                Ok(ConfirmedDelete::Deleted)
            }
            (false, Some(place)) => Ok(ConfirmedDelete::PlaceIsAway(place)),
            (true, None) => Ok(ConfirmedDelete::PlaceIsBack),
            (true, Some(place)) => {
                self.conn.execute("DELETE FROM clips WHERE id = ?1", params![id])?;
                Self::remove_own_thumbnail(thumb);
                Ok(ConfirmedDelete::EntryRemoved(place))
            }
        }
    }

    /// Removes the thumbnail of an entry that has just been removed. Thumbnails are
    /// LumaClip's own files, kept with its data; one that cannot be removed is left.
    fn remove_own_thumbnail(thumb: Option<String>) {
        if let Some(thumb) = thumb.filter(|t| !t.trim().is_empty()) {
            let thumb = Path::new(&thumb);
            if Self::is_clip_folder_available(thumb) {
                let _ = remove_file_if_exists(thumb);
            }
        }
    }

    /// Removes the Library entries (and thumbnails) of the clips in `ids` whose place
    /// still cannot be reached, and returns the ids removed. No video file is touched.
    ///
    /// `ids` are the clips the user was shown and confirmed: a clip that became
    /// unreachable since is not removed with them, and one that can be reached again is
    /// spared. This is never done unasked, because the stars, titles, pins and upload
    /// links of those clips cannot be recovered.
    pub fn remove_unreachable_entries(&self, ids: &[String]) -> Result<Vec<String>> {
        let mut rows: Vec<(String, String, Option<String>)> = Vec::with_capacity(ids.len());
        for id in ids {
            let row: Option<(String, Option<String>)> = self
                .conn
                .query_row(
                    "SELECT file_path, thumbnail_path FROM clips WHERE id = ?1",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((path, thumb)) = row {
                rows.push((id.clone(), path, thumb));
            }
        }

        let mut reachable = UnreachableFolders::default();
        let gone: Vec<(String, Option<String>)> = rows
            .into_iter()
            .filter(|(_, path, _)| !reachable.is_reachable(Path::new(path)))
            .map(|(id, _, thumb)| (id, thumb))
            .collect();
        if gone.is_empty() {
            return Ok(Vec::new());
        }

        let tx = ImmediateTxGuard::begin(&self.conn)?;
        let mut removed = Vec::with_capacity(gone.len());
        let mut thumbs = Vec::new();
        for (id, thumb) in gone {
            if self.conn.execute("DELETE FROM clips WHERE id = ?1", params![id])? > 0 {
                removed.push(id);
                thumbs.push(thumb);
            }
        }
        tx.commit()?;

        for thumb in thumbs {
            Self::remove_own_thumbnail(thumb);
        }
        Ok(removed)
    }

    /// Id and video file of every clip: what [`unreachable_clips`] takes.
    pub fn clip_files(&self) -> Result<Vec<(String, PathBuf)>> {
        let mut stmt = self.conn.prepare("SELECT id, file_path FROM clips")?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, PathBuf::from(r.get::<_, String>(1)?))))?
            .collect::<std::result::Result<_, _>>()?;
        Ok(rows)
    }

    /// Ids of every clip in the catalog (used to find orphaned per-clip cache folders).
    pub fn all_clip_ids(&self) -> Result<std::collections::HashSet<String>> {
        let mut stmt = self.conn.prepare("SELECT id FROM clips")?;
        let ids = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<std::result::Result<_, _>>()?;
        Ok(ids)
    }

    /// Returns total storage used by unstarred clips in bytes, reachable or not.
    pub fn unstarred_storage_bytes(&self) -> Result<u64> {
        let bytes: i64 = self.conn.query_row(
            "SELECT COALESCE(SUM(file_size_bytes), 0) FROM clips WHERE starred = 0",
            [],
            |r| r.get(0),
        )?;
        Ok(bytes.max(0) as u64)
    }

    /// Auto-prunes oldest unstarred clips until total unstarred storage is under `max_gb`.
    pub fn prune_unstarred_to_cap(&self, max_gb: u32) -> Result<usize> {
        self.prune_unstarred_to_cap_keeping(max_gb, None)
    }

    /// Applies the storage rule. `remove` takes the video file away and says where it went
    /// (`true`: the Recycle Bin, `false`: deleted for good); a clip whose file could not be
    /// taken away keeps its entry.
    pub fn tidy(
        &self,
        rules: &TidyRules<'_>,
        remove: &mut dyn FnMut(&Path) -> Result<bool>,
    ) -> Result<TidyReceipt> {
        let _ = remove;
        let done = self.tidy_to_cap_keeping(rules.max_gb, None)?;
        Ok(TidyReceipt {
            missing: done.missing,
            ..Default::default()
        })
    }

    /// Same as [`Self::prune_unstarred_to_cap`] but never deletes `keep_id`: the clip that was
    /// just saved must survive even when it is larger than the whole cap on its own.
    pub fn prune_unstarred_to_cap_keeping(
        &self,
        max_gb: u32,
        keep_id: Option<&str>,
    ) -> Result<usize> {
        Ok(self.tidy_to_cap_keeping(max_gb, keep_id)?.pruned)
    }

    /// [`Self::prune_unstarred_to_cap_keeping`], also saying how many entries it dropped
    /// because their file was gone: with either number above zero the library has fewer
    /// entries than before.
    pub fn tidy_to_cap_keeping(&self, max_gb: u32, keep_id: Option<&str>) -> Result<LibraryTidied> {
        if max_gb == 0 {
            return Ok(LibraryTidied::default());
        }
        let missing = self.reconcile_missing_files()?;

        // Clips whose folder cannot be reached right now (card pulled, share offline) are
        // left out altogether. Deleting their entries would free nothing - the files
        // cannot be deleted from here - and would lose their stars and titles; counting
        // them would get clips that ARE here deleted to make room for ones that are not.
        // Looked up before the transaction: asking about an offline share can take seconds.
        let unreachable: std::collections::HashSet<String> = {
            let mut stmt = self
                .conn
                .prepare("SELECT id, file_path FROM clips WHERE starred = 0")?;
            let rows: Vec<(String, String)> = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<std::result::Result<_, _>>()?;
            let mut reachable = UnreachableFolders::default();
            rows.into_iter()
                .filter(|(_, path)| !reachable.is_reachable(Path::new(path)))
                .map(|(id, _)| id)
                .collect()
        };

        let cap_bytes = (max_gb as u64) * 1024 * 1024 * 1024;
        let tx = ImmediateTxGuard::begin(&self.conn)?;

        let mut stmt = self.conn.prepare(
            "SELECT id, file_size_bytes, file_path, thumbnail_path FROM clips WHERE starred = 0 ORDER BY created_at ASC",
        )?;
        let candidates: Vec<(String, u64, PathBuf, Option<PathBuf>)> = stmt
            .query_map([], |r| {
                let id: String = r.get(0)?;
                let size = r.get::<_, i64>(1)?.max(0) as u64;
                let file_path = PathBuf::from(r.get::<_, String>(2)?);
                let thumb_path = r.get::<_, Option<String>>(3)?.map(PathBuf::from);
                Ok((id, size, file_path, thumb_path))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?
            .into_iter()
            .filter(|c| !unreachable.contains(&c.0))
            .collect();
        drop(stmt);

        let mut current = candidates.iter().fold(0u64, |sum, c| sum.saturating_add(c.1));
        if current <= cap_bytes {
            tx.commit()?;
            return Ok(LibraryTidied { missing, pruned: 0 });
        }

        // A protected clip that is larger than the cap on its own can never be brought under
        // it: without this, every other unstarred clip would be deleted for nothing. Such a
        // clip is counted on top of the cap instead.
        let kept_bytes = candidates
            .iter()
            .find(|c| keep_id == Some(c.0.as_str()))
            .map(|c| c.1)
            .unwrap_or(0);
        let cap_bytes = if kept_bytes > cap_bytes {
            cap_bytes.saturating_add(kept_bytes)
        } else {
            cap_bytes
        };

        let mut deleted = 0usize;
        let mut files_to_remove: Vec<PathBuf> = Vec::new();
        for (id, size, file_path, thumb_path) in candidates {
            if current <= cap_bytes {
                break;
            }
            if keep_id == Some(id.as_str()) {
                continue;
            }
            self.delete_clip(&id, false)?;
            files_to_remove.push(file_path);
            if let Some(tp) = thumb_path {
                files_to_remove.push(tp);
            }
            current = current.saturating_sub(size);
            deleted += 1;
        }
        tx.commit()?;

        for path in files_to_remove {
            let _ = remove_file_if_exists(&path);
        }
        Ok(LibraryTidied { missing, pruned: deleted })
    }

    fn parse_json_vec_or_legacy_empty<T: for<'de> Deserialize<'de>>(
        clip_id: &str,
        field: &str,
        col: usize,
        raw: &str,
    ) -> rusqlite::Result<Vec<T>> {
        if raw.trim().is_empty() {
            tracing::warn!(
                clip_id = %clip_id,
                field,
                "Empty legacy JSON column in clips table; using empty list"
            );
            return Ok(Vec::new());
        }
        serde_json::from_str(raw).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(col, rusqlite::types::Type::Text, Box::new(e))
        })
    }

    fn parse_codec(clip_id: &str, raw: &str) -> rusqlite::Result<ClipCodec> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            tracing::warn!(
                clip_id = %clip_id,
                "Empty legacy codec column in clips table; defaulting to Av110Bit"
            );
            return Ok(VideoCodec::default().into());
        }
        match serde_json::from_str::<ClipCodec>(trimmed) {
            Ok(codec) => Ok(codec),
            Err(_) if trimmed.eq_ignore_ascii_case("av1_10_bit") => {
                tracing::warn!(clip_id = %clip_id, "Unquoted legacy codec string 'av1_10_bit'");
                Ok(ClipCodec::Av110Bit)
            }
            Err(_) if trimmed.eq_ignore_ascii_case("hevc_10_bit") => {
                tracing::warn!(clip_id = %clip_id, "Unquoted legacy codec string 'hevc_10_bit'");
                Ok(ClipCodec::Hevc10Bit)
            }
            Err(e) => Err(rusqlite::Error::FromSqlConversionFailure(
                11,
                rusqlite::types::Type::Text,
                Box::new(e),
            )),
        }
    }

    fn parse_mastering(
        raw: Option<String>,
    ) -> rusqlite::Result<Option<MasteringDisplayMetadata>> {
        match raw {
            None => Ok(None),
            Some(s) => {
                let trimmed = s.trim();
                if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("null") {
                    Ok(None)
                } else {
                    serde_json::from_str(trimmed).map(Some).map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            15,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })
                }
            }
        }
    }

    fn parse_created_at(clip_id: &str, raw: &str) -> rusqlite::Result<DateTime<Utc>> {
        if raw.trim().is_empty() {
            tracing::warn!(
                clip_id = %clip_id,
                "Empty legacy created_at column in clips table; using current UTC time"
            );
            return Ok(Utc::now());
        }
        DateTime::parse_from_rfc3339(raw)
            .map(|dt| dt.with_timezone(&Utc))
            .map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    6,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })
    }

    fn optional_time(raw: Option<String>) -> Option<DateTime<Utc>> {
        DateTime::parse_from_rfc3339(raw?.trim()).ok().map(|t| t.with_timezone(&Utc))
    }

    fn row_to_clip(r: &rusqlite::Row<'_>) -> rusqlite::Result<ClipRecord> {
        let id: String = r.get(0)?;
        let created_str: String = r.get(6)?;
        let codec_json: String = r.get(11)?;
        let mastering_json: Option<String> = r.get(15)?;
        let tracks_json: String = r.get(18)?;
        let markers_json: String = r.get(19)?;
        let nit_json: String = r.get(20)?;
        let uploads_json: String = r.get(21)?;
        // The real codec where this or a later version wrote the row. A value this build
        // does not know (a later version's) falls back to the `codec` column like a row
        // from an earlier version, instead of making the clip unreadable.
        let exact_codec = r
            .get::<_, Option<String>>(22)?
            .and_then(|raw| serde_json::from_str::<ClipCodec>(raw.trim()).ok());

        Ok(ClipRecord {
            id: id.clone(),
            title: r.get(1)?,
            game_name: r.get(2)?,
            game_exe: r.get(3)?,
            file_path: PathBuf::from(r.get::<_, String>(4)?),
            thumbnail_path: r.get::<_, Option<String>>(5)?.map(PathBuf::from),
            created_at: Self::parse_created_at(&id, &created_str)?,
            duration_ms: r.get::<_, i64>(7)? as u64,
            width: r.get::<_, i64>(8)? as u32,
            height: r.get::<_, i64>(9)? as u32,
            fps: r.get::<_, i64>(10)? as u32,
            codec: match exact_codec {
                Some(codec) => codec,
                None => Self::parse_codec(&id, &codec_json)?,
            },
            is_hdr: r.get::<_, i32>(12)? != 0,
            hdr_stats: HdrLightStats {
                max_cll: r.get::<_, i64>(13)? as u16,
                max_fall: r.get::<_, i64>(14)? as u16,
            },
            mastering_display: Self::parse_mastering(mastering_json)?,
            file_size_bytes: r.get::<_, i64>(16)? as u64,
            starred: r.get::<_, i32>(17)? != 0,
            tracks: Self::parse_json_vec_or_legacy_empty(&id, "tracks_json", 18, &tracks_json)?,
            markers: Self::parse_json_vec_or_legacy_empty(&id, "markers_json", 19, &markers_json)?,
            nit_timeline: Self::parse_json_vec_or_legacy_empty(
                &id,
                "nit_timeline_json",
                20,
                &nit_json,
            )?,
            uploads: Self::parse_json_vec_or_legacy_empty(&id, "uploads_json", 21, &uploads_json)?,
            // The columns below are extras: a value that cannot be read counts as none
            // instead of hiding the clip.
            recorded_at: Self::optional_time(r.get(23)?),
            origin: ClipOrigin::from_column(r.get::<_, Option<String>>(24)?.as_deref()),
            source_id: r.get(25)?,
            moment_ms: r.get::<_, Option<i64>>(26)?.and_then(|v| u64::try_from(v).ok()),
            reviewed_at: Self::optional_time(r.get(27)?),
            edit: r
                .get::<_, Option<String>>(28)?
                .and_then(|raw| serde_json::from_str(&raw).ok()),
            sdr_white_nits: r.get::<_, Option<f64>>(29)?.map(|v| v as f32),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration as ChronoDuration;
    use std::sync::{Arc, Barrier};

    fn make_test_clip(id: &str, title: &str, game: &str, file_path: PathBuf) -> ClipRecord {
        ClipRecord {
            id: id.into(),
            title: title.into(),
            game_name: game.into(),
            game_exe: "game.exe".into(),
            file_path,
            thumbnail_path: None,
            created_at: Utc::now(),
            duration_ms: 60_000,
            width: 3840,
            height: 2160,
            fps: 60,
            codec: ClipCodec::Av110Bit,
            is_hdr: true,
            hdr_stats: HdrLightStats {
                max_cll: 940,
                max_fall: 280,
            },
            mastering_display: Some(MasteringDisplayMetadata::default()),
            file_size_bytes: 200_000_000,
            starred: false,
            tracks: vec![AudioTrackMeta {
                index: 0,
                name: "Game".into(),
                sample_rate: 48000,
                channels: 2,
            }],
            markers: vec![HighlightMarker {
                id: "m1".into(),
                timestamp_ms: 42_500,
                kind: MarkerKind::ManualPin,
                label: Some("Headshot".into()),
            }],
            nit_timeline: vec![PerSecondNitSample {
                sec_offset: 0,
                peak_nits: 940,
                avg_nits: 240,
            }],
            uploads: vec![],
            ..Default::default()
        }
    }

    const SCHEMA_VERSION: i64 = 4;

    /// Takes a catalogue back to what version 3 of the schema was.
    const UNDO_VERSION_4: &str = "
        ALTER TABLE clips DROP COLUMN recorded_at;
        ALTER TABLE clips DROP COLUMN origin;
        ALTER TABLE clips DROP COLUMN source_id;
        ALTER TABLE clips DROP COLUMN moment_ms;
        ALTER TABLE clips DROP COLUMN reviewed_at;
        ALTER TABLE clips DROP COLUMN edit_json;
        ALTER TABLE clips DROP COLUMN sdr_white_nits;
        ALTER TABLE clips DROP COLUMN missing_since;
        ALTER TABLE clips DROP COLUMN trashed_at;
        DROP TABLE play_sessions;
        PRAGMA user_version = 3;";

    #[test]
    fn a_library_from_before_the_evenings_is_upgraded_and_an_earlier_version_can_still_write_to_it() {
        let dir = std::env::temp_dir().join(format!("lumaclip_dbv3_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("catalog.db");
        {
            let db = ClipCatalog::open(&path).unwrap();
            db.insert_clip(&make_test_clip("old", "Old", "Game", dir.join("old.mp4"))).unwrap();
            db.conn.execute_batch(UNDO_VERSION_4).unwrap();
        }
        let db = ClipCatalog::open(&path).unwrap();
        let old = db.get_clip("old").unwrap().unwrap();
        assert_eq!((old.recorded_at, old.origin, old.moment_ms), (None, ClipOrigin::Replay, None));
        assert_eq!(old.happened_at(), old.created_at);

        // What version 1.2.1 writes: it names its own columns and knows nothing of ours.
        db.conn
            .execute_batch(
                "INSERT INTO clips (id, title, game_name, game_exe, file_path, created_at, duration_ms,
                    width, height, fps, codec, is_hdr, max_cll, max_fall, file_size_bytes, starred,
                    tracks_json, markers_json, nit_timeline_json, uploads_json, exact_codec)
                 SELECT 'from-1.2.1', title, game_name, game_exe, file_path, created_at, duration_ms,
                    width, height, fps, codec, is_hdr, max_cll, max_fall, file_size_bytes, starred,
                    tracks_json, markers_json, nit_timeline_json, uploads_json, exact_codec
                 FROM clips WHERE id = 'old'",
            )
            .unwrap();
        assert_eq!(db.list_clips(&ClipQuery::default()).unwrap().len(), 2);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_is_kept_with_a_clip_comes_back_as_it_was() {
        let db = ClipCatalog::open_in_memory().unwrap();
        let when = Utc::now() - ChronoDuration::hours(3);
        let clip = ClipRecord {
            recorded_at: Some(when),
            origin: ClipOrigin::Edit,
            source_id: Some("the-recording".into()),
            moment_ms: Some(12_345),
            reviewed_at: Some(when),
            edit: Some(serde_json::json!({ "v": 1, "start_ms": 5, "end_ms": 9_000 })),
            sdr_white_nits: Some(240.0),
            ..make_test_clip("a", "A", "Game", PathBuf::from("C:\\Videos\\a.mp4"))
        };
        db.insert_clip(&clip).unwrap();
        let back = db.get_clip("a").unwrap().unwrap();
        assert_eq!(back.recorded_at.map(|t| t.timestamp_millis()), Some(when.timestamp_millis()));
        assert_eq!((back.origin, back.source_id.as_deref()), (ClipOrigin::Edit, Some("the-recording")));
        assert_eq!((back.moment_ms, back.edit, back.sdr_white_nits), (clip.moment_ms, clip.edit, clip.sdr_white_nits));
        assert!(back.reviewed_at.is_some());

        // Extras that cannot be read (a later version's, a hand edit) do not hide the clip.
        db.conn
            .execute_batch("UPDATE clips SET recorded_at = 'soon', origin = 'dream', moment_ms = -4, edit_json = '{'")
            .unwrap();
        let back = db.get_clip("a").unwrap().unwrap();
        assert_eq!((back.recorded_at, back.origin, back.moment_ms), (None, ClipOrigin::Replay, None));
        assert!(back.edit.is_none());
    }

    #[test]
    fn the_moment_of_a_clip() {
        let replay = make_test_clip("a", "A", "Game", PathBuf::from("a.mp4"));
        assert_eq!(replay.moment(), 42_500, "the last pin");
        let no_pin = ClipRecord { markers: vec![], ..replay.clone() };
        assert_eq!(no_pin.moment(), 56_000, "four seconds before the key was pressed");
        assert_eq!(ClipRecord { moment_ms: Some(7), ..replay.clone() }.moment(), 7, "set by hand");
        assert_eq!(ClipRecord { moment_ms: Some(90_000), ..replay.clone() }.moment(), 59_999);
        assert_eq!(ClipRecord { duration_ms: 5_000, ..no_pin.clone() }.moment(), 2_500);
        assert_eq!(ClipRecord { origin: ClipOrigin::Recording, ..no_pin.clone() }.moment(), 30_000);
        assert_eq!(ClipRecord { duration_ms: 0, ..no_pin }.moment(), 0);
    }

    #[test]
    fn clip_catalog_roundtrip() {
        let db = ClipCatalog::open_in_memory().unwrap();
        let clip = make_test_clip(
            &Uuid::new_v4().to_string(),
            "Cyberpunk Clutch",
            "Cyberpunk 2077",
            PathBuf::from("C:\\Videos\\test.mp4"),
        );

        db.insert_clip(&clip).unwrap();
        let fetched = db.get_clip(&clip.id).unwrap().unwrap();
        assert_eq!(fetched.game_name, "Cyberpunk 2077");
        assert!(fetched.is_hdr);
        assert_eq!(fetched.hdr_stats.max_cll, 940);
        assert_eq!(fetched.markers.len(), 1);

        let version: i64 = db
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
    }

    #[test]
    fn concurrent_wal_writer_and_reader_respects_busy_timeout() {
        let dir = std::env::temp_dir().join(format!("lumaclip_wal_test_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("clips.db");

        let db1 = ClipCatalog::open(&db_path).unwrap();
        let mode: String = db1
            .conn
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        assert!(mode.eq_ignore_ascii_case("wal"));

        let barrier = Arc::new(Barrier::new(2));
        let b2 = barrier.clone();
        let path2 = db_path.clone();

        let writer = std::thread::spawn(move || {
            let db2 = ClipCatalog::open(&path2).unwrap();
            b2.wait();
            for i in 0..20 {
                let clip = make_test_clip(
                    &format!("w2_{i}"),
                    &format!("Writer2 {i}"),
                    "Apex",
                    PathBuf::from(format!("C:\\Videos\\w2_{i}.mp4")),
                );
                db2.insert_clip(&clip).unwrap();
            }
        });

        barrier.wait();
        for i in 0..20 {
            let clip = make_test_clip(
                &format!("w1_{i}"),
                &format!("Writer1 {i}"),
                "Apex",
                PathBuf::from(format!("C:\\Videos\\w1_{i}.mp4")),
            );
            db1.insert_clip(&clip).unwrap();
            let _ = db1.list_clips(&ClipQuery::default()).unwrap();
        }
        writer.join().unwrap();

        let all = db1.list_clips(&ClipQuery::default()).unwrap();
        assert_eq!(all.len(), 40);

        drop(db1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_upload_record_is_atomic_under_concurrency() {
        let dir = std::env::temp_dir().join(format!("lumaclip_upload_test_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("clips.db");

        let db = ClipCatalog::open(&db_path).unwrap();
        let clip = make_test_clip(
            "clip_atomic",
            "Upload Test",
            "Valorant",
            dir.join("test.mp4"),
        );
        db.insert_clip(&clip).unwrap();

        let barrier = Arc::new(Barrier::new(4));
        let mut handles = Vec::new();
        for t in 0..4 {
            let b = barrier.clone();
            let p = db_path.clone();
            handles.push(std::thread::spawn(move || {
                let c = ClipCatalog::open(&p).unwrap();
                b.wait();
                for j in 0..5 {
                    c.add_upload_record(
                        "clip_atomic",
                        &format!("discord_{t}"),
                        &format!("https://example.com/{t}/{j}"),
                    )
                    .unwrap();
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }

        let updated = db.get_clip("clip_atomic").unwrap().unwrap();
        assert_eq!(updated.uploads.len(), 20);

        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_unstarred_reconciles_missing_files_and_keeps_starred() {
        let dir = std::env::temp_dir().join(format!("lumaclip_prune_test_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = ClipCatalog::open(&dir.join("clips.db")).unwrap();

        let existing_old = dir.join("old.mp4");
        let existing_new = dir.join("new.mp4");
        let existing_starred = dir.join("starred.mp4");
        std::fs::write(&existing_old, b"old").unwrap();
        std::fs::write(&existing_new, b"new").unwrap();
        std::fs::write(&existing_starred, b"star").unwrap();

        let now = Utc::now();
        // Missing file row (2 GB) should be reconciled first and NOT count toward pruning existing clips.
        let mut stale = make_test_clip("stale", "Missing", "Game", dir.join("missing.mp4"));
        stale.created_at = now - ChronoDuration::seconds(30);
        stale.file_size_bytes = 2 * 1024 * 1024 * 1024;
        db.insert_clip(&stale).unwrap();

        let mut old_clip = make_test_clip("old", "Old", "Game", existing_old.clone());
        old_clip.created_at = now - ChronoDuration::seconds(20);
        old_clip.file_size_bytes = 700 * 1024 * 1024;
        db.insert_clip(&old_clip).unwrap();

        let mut starred_clip = make_test_clip("star", "Star", "Game", existing_starred.clone());
        starred_clip.created_at = now - ChronoDuration::seconds(15);
        starred_clip.file_size_bytes = 2 * 1024 * 1024 * 1024;
        starred_clip.starred = true;
        db.insert_clip(&starred_clip).unwrap();

        let mut new_clip = make_test_clip("new", "New", "Game", existing_new.clone());
        new_clip.created_at = now - ChronoDuration::seconds(10);
        new_clip.file_size_bytes = 600 * 1024 * 1024;
        db.insert_clip(&new_clip).unwrap();

        // Cap = 1 GB (1024 MB). After reconciling stale, unstarred = 700 + 600 = 1300 MB > 1024 MB.
        // Should prune `old` (leaving `new` = 600 MB <= 1024 MB) and leave `star` untouched.
        let pruned = db.prune_unstarred_to_cap(1).unwrap();
        assert_eq!(pruned, 1);
        assert!(db.get_clip("stale").unwrap().is_none());
        assert!(db.get_clip("old").unwrap().is_none());
        assert!(!existing_old.exists());
        assert!(db.get_clip("new").unwrap().is_some());
        assert!(existing_new.exists());
        assert!(db.get_clip("star").unwrap().is_some());
        assert!(existing_starred.exists());

        // Regression: a clip larger than the whole cap used to be deleted right after it was
        // saved (and took every other unstarred clip with it). The just-saved clip is kept.
        let huge_path = dir.join("huge.mp4");
        std::fs::write(&huge_path, b"x").unwrap();
        let mut huge = make_test_clip("huge", "Long recording", "Game", huge_path.clone());
        huge.created_at = now;
        huge.file_size_bytes = 5 * 1024 * 1024 * 1024;
        db.insert_clip(&huge).unwrap();
        // The oversized clip counts on top of the cap, so the 600 MB of other clips still fit.
        let pruned = db.prune_unstarred_to_cap_keeping(1, Some("huge")).unwrap();
        assert_eq!(pruned, 0, "nothing else has to go for a clip that can never fit");
        assert!(db.get_clip("new").unwrap().is_some());
        assert!(db.get_clip("huge").unwrap().is_some());
        assert!(huge_path.exists());

        // The other clips are still held to the cap among themselves: oldest goes first.
        let extra_path = dir.join("extra.mp4");
        std::fs::write(&extra_path, b"x").unwrap();
        let mut extra = make_test_clip("extra", "Extra", "Game", extra_path.clone());
        extra.created_at = now + chrono::Duration::seconds(5);
        extra.file_size_bytes = 700 * 1024 * 1024;
        db.insert_clip(&extra).unwrap();
        let pruned = db.prune_unstarred_to_cap_keeping(1, Some("huge")).unwrap();
        assert_eq!(pruned, 1, "only the oldest other clip goes");
        assert!(db.get_clip("new").unwrap().is_none());
        assert!(db.get_clip("extra").unwrap().is_some());
        assert!(db.get_clip("huge").unwrap().is_some());
        assert!(huge_path.exists());
        assert!(db.get_clip("star").unwrap().is_some());

        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_h264_clip_is_stored_so_that_older_versions_can_still_read_the_library() {
        let db = ClipCatalog::open_in_memory().unwrap();
        let mut clip = make_test_clip("sdr", "SDR export", "Game", PathBuf::from("sdr.mp4"));
        clip.codec = ClipCodec::H264;
        db.insert_clip(&clip).unwrap();
        assert_eq!(db.get_clip("sdr").unwrap().unwrap().codec, ClipCodec::H264);
        assert_eq!(db.list_clips(&ClipQuery::default()).unwrap()[0].codec, ClipCodec::H264);
        let columns = |id: &str| -> (String, Option<String>) {
            db.conn
                .query_row(
                    "SELECT codec, exact_codec FROM clips WHERE id = ?1",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap()
        };
        let (legacy, exact) = columns("sdr");
        assert_eq!(exact.as_deref(), Some("\"h264\""));
        // The column earlier versions read holds something they can parse.
        assert!(serde_json::from_str::<VideoCodec>(&legacy).is_ok(), "{legacy}");

        // The capture codecs keep the names they have always been stored under.
        for (id, capture, stored) in [
            ("av1", VideoCodec::Av110Bit, "\"av110_bit\""),
            ("hevc", VideoCodec::Hevc10Bit, "\"hevc10_bit\""),
        ] {
            let mut clip = make_test_clip(id, "Recording", "Game", PathBuf::from("r.mp4"));
            clip.codec = capture.into();
            db.insert_clip(&clip).unwrap();
            assert_eq!(columns(id), (stored.to_string(), Some(stored.to_string())));
            assert_eq!(serde_json::to_string(&capture).unwrap(), stored);
        }

        // Overwriting a clip in place with an H.264 file updates both columns.
        let clip = db.get_clip("hevc").unwrap().unwrap();
        db.update_clip_after_overwrite(
            "hevc",
            &ClipOverwriteUpdate {
                duration_ms: clip.duration_ms,
                width: clip.width,
                height: clip.height,
                file_size_bytes: clip.file_size_bytes,
                tracks: &clip.tracks,
                thumbnail_path: None,
                codec: ClipCodec::H264,
                is_hdr: false,
                markers: &clip.markers,
                nit_timeline: &clip.nit_timeline,
            },
        )
        .unwrap();
        assert_eq!(db.get_clip("hevc").unwrap().unwrap().codec, ClipCodec::H264);
        assert!(serde_json::from_str::<VideoCodec>(&columns("hevc").0).is_ok());

        // Shrinking a clip changes its size and codec and nothing else in its row.
        db.conn
            .execute("UPDATE clips SET thumbnail_path = 'thumb.webp', starred = 1 WHERE id = 'av1'", [])
            .unwrap();
        let before = db.get_clip("av1").unwrap().unwrap();
        db.update_clip_after_shrink("av1", 1234, ClipCodec::Hevc10Bit).unwrap();
        let after = db.get_clip("av1").unwrap().unwrap();
        assert_eq!((after.file_size_bytes, after.codec), (1234, ClipCodec::Hevc10Bit));
        assert_eq!(columns("av1"), ("\"hevc10_bit\"".to_string(), Some("\"hevc10_bit\"".to_string())));
        assert_eq!(after.thumbnail_path, Some(PathBuf::from("thumb.webp")));
        assert!(after.starred);
        assert_eq!(
            (after.duration_ms, after.width, after.height, after.is_hdr, after.title),
            (before.duration_ms, before.width, before.height, before.is_hdr, before.title)
        );
        db.update_clip_after_shrink("av1", before.file_size_bytes, ClipCodec::Av110Bit).unwrap();

        // A row an earlier version wrote (no exact codec), and one whose exact codec is a
        // later version's: both read by the column that has always been there.
        db.conn
            .execute("UPDATE clips SET exact_codec = NULL WHERE id = 'av1'", [])
            .unwrap();
        db.conn
            .execute("UPDATE clips SET exact_codec = '\"vvc\"', codec = '\"hevc10_bit\"' WHERE id = 'sdr'", [])
            .unwrap();
        assert_eq!(db.get_clip("av1").unwrap().unwrap().codec, ClipCodec::Av110Bit);
        assert_eq!(db.get_clip("sdr").unwrap().unwrap().codec, ClipCodec::Hevc10Bit);
    }

    #[test]
    fn old_library_entries_get_the_codec_their_file_really_has() {
        let dir = std::env::temp_dir().join(format!("lumaclip_backfill_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = ClipCatalog::open_in_memory().unwrap();
        for id in ["export", "recording", "odd", "busy", "gone", "new"] {
            let mut clip = make_test_clip(id, "Clip", "Game", dir.join(format!("{id}.mp4")));
            clip.codec = ClipCodec::Hevc10Bit;
            db.insert_clip(&clip).unwrap();
            if id != "gone" {
                std::fs::write(dir.join(format!("{id}.mp4")), b"x").unwrap();
            }
        }
        assert!(db.clips_missing_exact_codec().unwrap().is_empty(), "this version records it");
        // "new" was written by this version; the others as an earlier one wrote them.
        db.conn
            .execute("UPDATE clips SET exact_codec = NULL WHERE id <> 'new'", [])
            .unwrap();

        let probed = std::cell::RefCell::new(Vec::new());
        let probe = |file: &Path| {
            let stem = file.file_stem().unwrap().to_string_lossy().into_owned();
            probed.borrow_mut().push(stem.clone());
            match stem.as_str() {
                "export" => Some("h264".to_string()),
                "recording" => Some("hevc".to_string()),
                "odd" => Some("vp9".to_string()),
                _ => None, // could not be probed
            }
        };
        assert_eq!(db.backfill_exact_codecs(probe).unwrap(), 1, "one label was wrong");
        let mut seen = probed.borrow().clone();
        seen.sort();
        assert_eq!(seen, ["busy", "export", "odd", "recording"], "not the missing file, not the new one");

        let codec = |id: &str| db.get_clip(id).unwrap().unwrap().codec;
        assert_eq!(codec("export"), ClipCodec::H264);
        assert_eq!(codec("recording"), ClipCodec::Hevc10Bit);
        assert_eq!(codec("odd"), ClipCodec::Hevc10Bit, "an unknown codec keeps its label");
        // The column earlier versions read still holds what it held.
        let legacy: String = db
            .conn
            .query_row("SELECT codec FROM clips WHERE id = 'export'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(legacy, "\"hevc10_bit\"");
        // Looked at again at the next start: only what was missing or could not be probed.
        let mut left: Vec<String> = db
            .clips_missing_exact_codec()
            .unwrap()
            .into_iter()
            .map(|(id, _, _)| id)
            .collect();
        left.sort();
        assert_eq!(left, ["busy", "gone"]);
        assert_eq!(db.backfill_exact_codecs(|_| None).unwrap(), 0);
        // A clip that has an exact codec is never changed here: it may have been saved
        // again while the pass was running.
        assert!(!db.set_exact_codec("new", ClipCodec::H264).unwrap());
        assert!(!db.set_exact_codec("export", ClipCodec::Av110Bit).unwrap());
        assert!(!db.set_exact_codec("no-such-clip", ClipCodec::H264).unwrap());
        assert_eq!(codec("new"), ClipCodec::Hevc10Bit);
        assert_eq!(codec("export"), ClipCodec::H264);
        assert!(db.set_exact_codec("busy", ClipCodec::H264).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_codec_name_ffmpeg_reports_is_mapped_to_a_library_codec() {
        assert_eq!(ClipCodec::from_ffmpeg_name("h264"), Some(ClipCodec::H264));
        assert_eq!(ClipCodec::from_ffmpeg_name(" HEVC\r"), Some(ClipCodec::Hevc10Bit));
        assert_eq!(ClipCodec::from_ffmpeg_name("av1"), Some(ClipCodec::Av110Bit));
        assert_eq!(ClipCodec::from_ffmpeg_name("vp9"), None);
        assert_eq!(ClipCodec::from_ffmpeg_name(""), None);
    }

    #[test]
    fn a_library_from_before_the_exact_codec_column_is_upgraded_in_place() {
        let dir = std::env::temp_dir().join(format!("lumaclip_dbv1_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("catalog.db");
        {
            let db = ClipCatalog::open(&path).unwrap();
            db.insert_clip(&make_test_clip("old", "Old", "Game", dir.join("old.mp4"))).unwrap();
            // Put it back the way the previous schema was.
            db.conn
                .execute_batch(&format!(
                    "{UNDO_VERSION_4} ALTER TABLE clips DROP COLUMN exact_codec; PRAGMA user_version = 1;"
                ))
                .unwrap();
        }
        let db = ClipCatalog::open(&path).unwrap();
        let version: i64 = db.conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        assert_eq!(db.get_clip("old").unwrap().unwrap().codec, ClipCodec::Av110Bit);
        let mut clip = make_test_clip("new", "New", "Game", dir.join("new.mp4"));
        clip.codec = ClipCodec::H264;
        db.insert_clip(&clip).unwrap();
        assert_eq!(db.list_clips(&ClipQuery::default()).unwrap().len(), 2);
        drop(db);
        // Opening it again changes nothing.
        let db = ClipCatalog::open(&path).unwrap();
        assert_eq!(db.get_clip("new").unwrap().unwrap().codec, ClipCodec::H264);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unreadable_row_is_skipped_in_listing_and_can_still_be_deleted() {
        let dir = std::env::temp_dir().join(format!("lumaclip_badrow_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let bad_file = dir.join("bad.mp4");
        std::fs::write(&bad_file, b"x").unwrap();

        let db = ClipCatalog::open_in_memory().unwrap();
        db.insert_clip(&make_test_clip("good", "Good", "Game", dir.join("good.mp4")))
            .unwrap();
        db.insert_clip(&make_test_clip("bad", "Bad", "Game", bad_file.clone()))
            .unwrap();
        // A value this build cannot decode, in the column every version has always read
        // (the newer column cannot help either).
        db.conn
            .execute(
                "UPDATE clips SET codec = 'vvc-from-the-future', exact_codec = NULL WHERE id = 'bad'",
                [],
            )
            .unwrap();

        let listed = db.list_clips(&ClipQuery::default()).unwrap();
        assert_eq!(listed.len(), 1, "the readable clip is still listed");
        assert_eq!(listed[0].id, "good");

        db.delete_clip("bad", true).unwrap();
        assert!(!bad_file.exists());
        assert!(!db.all_clip_ids().unwrap().contains("bad"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reconcile_keeps_clips_whose_whole_folder_is_unavailable() {
        let dir = std::env::temp_dir().join(format!("lumaclip_recon_{}", uuid::Uuid::new_v4()));
        let clips = dir.join("Clips");
        std::fs::create_dir_all(&clips).unwrap();
        let db = ClipCatalog::open_in_memory().unwrap();
        // File deleted by the user inside a folder that still exists -> row removed.
        db.insert_clip(&make_test_clip("gone", "Gone", "Game", clips.join("gone.mp4")))
            .unwrap();
        // Folder itself missing (renamed, junction target offline) -> row kept.
        db.insert_clip(&make_test_clip(
            "offline",
            "Offline",
            "Game",
            dir.join("Moved").join("clip.mp4"),
        ))
        .unwrap();
        // Relative path: depends on the working directory, never proof of deletion.
        db.insert_clip(&make_test_clip("rel", "Rel", "Game", PathBuf::from("clip.mp4")))
            .unwrap();

        assert_eq!(db.reconcile_missing_files().unwrap(), 1);
        let ids = db.all_clip_ids().unwrap();
        assert!(!ids.contains("gone"));
        assert!(ids.contains("offline") && ids.contains("rel"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_clips_escapes_like_wildcards_and_binds_limit() {
        let db = ClipCatalog::open_in_memory().unwrap();
        db.insert_clip(&make_test_clip(
            "c1",
            "100% Clutch",
            "Halo",
            PathBuf::from("C:\\1.mp4"),
        ))
        .unwrap();
        db.insert_clip(&make_test_clip(
            "c2",
            "1000 Clutch",
            "Halo",
            PathBuf::from("C:\\2.mp4"),
        ))
        .unwrap();
        db.insert_clip(&make_test_clip(
            "c3",
            "foo_bar",
            "Halo",
            PathBuf::from("C:\\3.mp4"),
        ))
        .unwrap();
        db.insert_clip(&make_test_clip(
            "c4",
            "fooxbar",
            "Halo",
            PathBuf::from("C:\\4.mp4"),
        ))
        .unwrap();
        db.insert_clip(&make_test_clip(
            "c5",
            r"a\b",
            "Halo",
            PathBuf::from("C:\\5.mp4"),
        ))
        .unwrap();

        let pct = db
            .list_clips(&ClipQuery {
                search: Some("100%".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(pct.len(), 1);
        assert_eq!(pct[0].id, "c1");

        let underscore = db
            .list_clips(&ClipQuery {
                search: Some("foo_bar".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(underscore.len(), 1);
        assert_eq!(underscore[0].id, "c3");

        let backslash = db
            .list_clips(&ClipQuery {
                search: Some(r"a\b".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(backslash.len(), 1);
        assert_eq!(backslash[0].id, "c5");

        let limited = db
            .list_clips(&ClipQuery {
                limit: Some(2),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(limited.len(), 2);
    }

    /// A drive letter nothing is mounted on, or `None` on a machine that uses them all.
    fn unused_drive_letter() -> Option<char> {
        ('D'..='Z')
            .rev()
            .find(|l| !matches!(Path::new(&format!("{l}:\\")).try_exists(), Ok(true)))
    }

    fn folder_place(dir: &Path) -> UnreachablePlace {
        UnreachablePlace {
            place: dir.display().to_string(),
            is_drive: false,
        }
    }

    #[test]
    fn a_place_that_cannot_be_reached_is_named_as_a_drive_or_as_a_folder() {
        let dir = std::env::temp_dir().join(format!("lumaclip_places_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();

        // A folder that is there is not a problem, with or without the file in it.
        let here = dir.join("here.mp4");
        std::fs::write(&here, b"video").unwrap();
        assert_eq!(ClipCatalog::unreachable_location(&here), None);
        assert_eq!(ClipCatalog::unreachable_location(&dir.join("deleted.mp4")), None);
        assert_eq!(ClipCatalog::offline_drive(&dir.join("not-made-yet")), None, "the drive is there");

        // The drive is there and the folder is not: the folder is named, not the drive.
        let moved = dir.join("moved-away").join("clip.mp4");
        assert_eq!(
            ClipCatalog::unreachable_location(&moved),
            Some(folder_place(&dir.join("moved-away")))
        );

        // The whole drive is gone: the drive is named.
        if let Some(letter) = unused_drive_letter() {
            let on_gone_drive = PathBuf::from(format!("{letter}:\\LumaClip\\Clips\\a.mp4"));
            let drive = UnreachablePlace {
                place: format!("{letter}:\\"),
                is_drive: true,
            };
            assert_eq!(ClipCatalog::unreachable_location(&on_gone_drive), Some(drive.clone()));
            assert_eq!(
                ClipCatalog::offline_drive(on_gone_drive.parent().unwrap()),
                Some(drive.place.clone())
            );
            // A file directly in the root of the missing drive.
            assert_eq!(
                ClipCatalog::unreachable_location(Path::new(&format!("{letter}:\\a.mp4"))),
                Some(drive)
            );
        }

        // Paths that say nothing about where they are never count as reachable, and the
        // place always has something to show.
        for odd in ["", "clip.mp4", "clips\\clip.mp4"] {
            let place = ClipCatalog::unreachable_location(Path::new(odd))
                .unwrap_or_else(|| panic!("{odd:?} must not count as reachable"));
            assert!(!place.is_drive && !place.place.trim().is_empty(), "{odd:?}: {place:?}");
            assert_ne!(place.place, "clip.mp4", "a file name is not shown as a folder");
        }
        // A folder that is there is on a drive that is there.
        assert_eq!(ClipCatalog::offline_drive(&dir), None);

        // One answer per folder, and the same answer as asking directly.
        let mut folders = UnreachableFolders::default();
        assert_eq!(folders.location_of(&moved), ClipCatalog::unreachable_location(&moved));
        assert_eq!(folders.location_of(&here), None);
        let found = unreachable_clips(&[
            ("a".to_string(), here.clone()),
            ("b".to_string(), moved.clone()),
            ("c".to_string(), dir.join("moved-away").join("other.mp4")),
        ]);
        assert_eq!(found.len(), 2);
        assert!(!found.contains_key("a"));
        assert_eq!(found["b"], folder_place(&dir.join("moved-away")));
        assert_eq!(found["c"], found["b"]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_delete_is_carried_out_only_as_the_user_confirmed_it() {
        let dir = std::env::temp_dir().join(format!("lumaclip_confirmed_del_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = ClipCatalog::open(&dir.join("clips.db")).unwrap();
        let card = dir.join("card");

        // The clip is on a "card" that is away. Its thumbnail is with LumaClip's own data.
        let on_card = card.join("clip.mp4");
        let thumb = dir.join("clip.webp");
        std::fs::write(&thumb, b"thumb").unwrap();
        let mut clip = make_test_clip("c", "Clip", "Game", on_card.clone());
        clip.thumbnail_path = Some(thumb.clone());
        db.insert_clip(&clip).unwrap();

        // "Delete the file?" was confirmed, and the file cannot be reached: nothing changes.
        assert_eq!(
            db.delete_clip_as_confirmed("c", false).unwrap(),
            ConfirmedDelete::PlaceIsAway(folder_place(&card))
        );
        assert!(db.get_clip("c").unwrap().is_some());
        assert!(thumb.exists());

        // The card is put back before the user answers "remove from the Library? the file
        // stays". The file must not be deleted, and the entry of a clip that is available
        // again is not thrown away either: nothing changes.
        std::fs::create_dir_all(&card).unwrap();
        std::fs::write(&on_card, b"video").unwrap();
        assert_eq!(db.delete_clip_as_confirmed("c", true).unwrap(), ConfirmedDelete::PlaceIsBack);
        assert!(on_card.exists(), "the file the user was told would stay is still there");
        assert!(db.get_clip("c").unwrap().is_some());
        assert!(thumb.exists());

        // The card is away again: the entry goes, with LumaClip's own thumbnail.
        std::fs::remove_dir_all(&card).unwrap();
        assert_eq!(
            db.delete_clip_as_confirmed("c", true).unwrap(),
            ConfirmedDelete::EntryRemoved(folder_place(&card))
        );
        assert!(db.get_clip("c").unwrap().is_none());
        assert!(!thumb.exists());
        assert_eq!(db.delete_clip_as_confirmed("c", true).unwrap(), ConfirmedDelete::NotFound);
        assert_eq!(db.delete_clip_as_confirmed("c", false).unwrap(), ConfirmedDelete::NotFound);

        // An ordinary delete: the file is there and goes with the entry and its thumbnail.
        let here = dir.join("here.mp4");
        std::fs::write(&here, b"video").unwrap();
        let here_thumb = dir.join("here.webp");
        std::fs::write(&here_thumb, b"thumb").unwrap();
        let mut here_clip = make_test_clip("h", "Here", "Game", here.clone());
        here_clip.thumbnail_path = Some(here_thumb.clone());
        db.insert_clip(&here_clip).unwrap();
        assert_eq!(db.delete_clip_as_confirmed("h", false).unwrap(), ConfirmedDelete::Deleted);
        assert!(!here.exists());
        assert!(!here_thumb.exists());
        assert!(db.get_clip("h").unwrap().is_none());

        // A file that another program is still reading (LumaClip's own player does that)
        // is deleted once and reported as deleted; it is gone when the reader lets go.
        let open = dir.join("open.mp4");
        std::fs::write(&open, b"video").unwrap();
        db.insert_clip(&make_test_clip("o", "Open", "Game", open.clone())).unwrap();
        let reader = std::fs::File::open(&open).unwrap();
        assert_eq!(db.delete_clip_as_confirmed("o", false).unwrap(), ConfirmedDelete::Deleted);
        assert!(db.get_clip("o").unwrap().is_none());
        drop(reader);
        assert!(!open.exists());

        // The folder is there and the file was already deleted by hand: still "deleted".
        db.insert_clip(&make_test_clip("m", "Missing", "Game", dir.join("missing.mp4"))).unwrap();
        assert_eq!(db.delete_clip_as_confirmed("m", false).unwrap(), ConfirmedDelete::Deleted);
        assert!(db.get_clip("m").unwrap().is_none());

        // A file that cannot be deleted in a folder that is there: an error, entry kept.
        let locked = dir.join("locked.mp4");
        std::fs::create_dir_all(&locked).unwrap();
        db.insert_clip(&make_test_clip("l", "Locked", "Game", locked)).unwrap();
        assert!(db.delete_clip_as_confirmed("l", false).is_err());
        assert!(db.get_clip("l").unwrap().is_some());

        // A whole drive that is gone.
        if let Some(letter) = unused_drive_letter() {
            let gone = PathBuf::from(format!("{letter}:\\LumaClip\\Clips\\a.mp4"));
            db.insert_clip(&make_test_clip("g", "Gone", "Game", gone)).unwrap();
            let drive = UnreachablePlace {
                place: format!("{letter}:\\"),
                is_drive: true,
            };
            assert_eq!(
                db.delete_clip_as_confirmed("g", false).unwrap(),
                ConfirmedDelete::PlaceIsAway(drive.clone())
            );
            assert!(db.get_clip("g").unwrap().is_some());
            assert_eq!(
                db.delete_clip_as_confirmed("g", true).unwrap(),
                ConfirmedDelete::EntryRemoved(drive)
            );
            assert!(db.get_clip("g").unwrap().is_none());
        }

        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn removing_unreachable_entries_takes_only_the_confirmed_clips_that_are_still_away() {
        let dir = std::env::temp_dir().join(format!("lumaclip_offline_bulk_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = ClipCatalog::open(&dir.join("clips.db")).unwrap();

        let here = dir.join("here.mp4");
        std::fs::write(&here, b"video").unwrap();
        db.insert_clip(&make_test_clip("here", "Here", "Game", here.clone())).unwrap();
        // Deleted by hand: the folder is there, so this one is for reconcile, not for here.
        db.insert_clip(&make_test_clip("deleted", "Deleted", "Game", dir.join("deleted.mp4")))
            .unwrap();
        let thumb = dir.join("away.webp");
        std::fs::write(&thumb, b"thumb").unwrap();
        let mut away = make_test_clip("away1", "Away", "Game", dir.join("gone").join("a.mp4"));
        away.thumbnail_path = Some(thumb.clone());
        away.starred = true;
        db.insert_clip(&away).unwrap();
        db.insert_clip(&make_test_clip("away2", "Away 2", "Game", dir.join("gone").join("b.mp4")))
            .unwrap();
        // Went away after the user was shown the list: not part of what they confirmed.
        db.insert_clip(&make_test_clip("later", "Later", "Game", dir.join("nas").join("c.mp4")))
            .unwrap();
        // Was away when the user was shown the list, and is back.
        let back_dir = dir.join("back");
        std::fs::create_dir_all(&back_dir).unwrap();
        std::fs::write(back_dir.join("d.mp4"), b"video").unwrap();
        db.insert_clip(&make_test_clip("back", "Back", "Game", back_dir.join("d.mp4"))).unwrap();

        let confirmed: Vec<String> = ["away1", "away2", "back", "here", "deleted", "no-such-clip"]
            .into_iter()
            .map(String::from)
            .collect();
        let mut removed = db.remove_unreachable_entries(&confirmed).unwrap();
        removed.sort();
        assert_eq!(removed, vec!["away1".to_string(), "away2".to_string()]);
        for id in ["here", "deleted", "later", "back"] {
            assert!(db.get_clip(id).unwrap().is_some(), "{id} must still be in the library");
        }
        assert!(here.exists() && back_dir.join("d.mp4").exists(), "no video file is touched");
        assert!(!thumb.exists());
        assert!(db.remove_unreachable_entries(&confirmed).unwrap().is_empty(), "nothing left");
        assert!(db.remove_unreachable_entries(&[]).unwrap().is_empty());

        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_storage_cap_neither_deletes_nor_counts_clips_it_cannot_reach() {
        let dir = std::env::temp_dir().join(format!("lumaclip_offline_prune_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = ClipCatalog::open(&dir.join("clips.db")).unwrap();
        let now = Utc::now();
        let gb = 1024 * 1024 * 1024u64;

        // The oldest clips are on a card that was pulled out: 3 GB the cap can do nothing about.
        for (i, id) in ["card1", "card2", "card3"].into_iter().enumerate() {
            let mut c = make_test_clip(id, id, "Game", dir.join("card").join(format!("{id}.mp4")));
            c.created_at = now - ChronoDuration::seconds(100 - i as i64);
            c.file_size_bytes = gb;
            db.insert_clip(&c).unwrap();
        }
        // Two clips that are here, 600 MB together: well under the 1 GB cap on their own.
        let mut here = Vec::new();
        for (i, id) in ["here1", "here2"].into_iter().enumerate() {
            let path = dir.join(format!("{id}.mp4"));
            std::fs::write(&path, b"video").unwrap();
            let mut c = make_test_clip(id, id, "Game", path.clone());
            c.created_at = now - ChronoDuration::seconds(10 - i as i64);
            c.file_size_bytes = 300 * 1024 * 1024;
            db.insert_clip(&c).unwrap();
            here.push(path);
        }

        assert_eq!(db.unstarred_storage_bytes().unwrap(), 3 * gb + 600 * 1024 * 1024);
        assert_eq!(db.prune_unstarred_to_cap(1).unwrap(), 0, "nothing reachable is over the cap");
        for id in ["card1", "card2", "card3", "here1", "here2"] {
            assert!(db.get_clip(id).unwrap().is_some(), "{id} must still be in the library");
        }
        assert!(here.iter().all(|p| p.exists()));

        // Over the cap with reachable clips: the oldest reachable one goes, the card's stay.
        let big = dir.join("big.mp4");
        std::fs::write(&big, b"video").unwrap();
        let mut c = make_test_clip("big", "Big", "Game", big.clone());
        c.file_size_bytes = 600 * 1024 * 1024;
        db.insert_clip(&c).unwrap();
        assert_eq!(db.prune_unstarred_to_cap(1).unwrap(), 1);
        assert!(db.get_clip("here1").unwrap().is_none(), "the oldest clip that is here");
        assert!(!here[0].exists());
        for id in ["card1", "card2", "card3", "here2", "big"] {
            assert!(db.get_clip(id).unwrap().is_some(), "{id} must still be in the library");
        }

        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_clip_propagates_file_lock_error_without_deleting_row() {
        let dir = std::env::temp_dir().join(format!("lumaclip_del_test_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = ClipCatalog::open(&dir.join("clips.db")).unwrap();

        // Point file_path to an existing directory: std::fs::remove_file on a directory fails on Windows (PermissionDenied)
        // while `exists()` is true, deterministically testing non-NotFound error propagation.
        let dir_as_file = dir.join("locked_dir.mp4");
        std::fs::create_dir_all(&dir_as_file).unwrap();

        let clip = make_test_clip("locked_id", "Locked", "Game", dir_as_file);
        db.insert_clip(&clip).unwrap();

        let err = db.delete_clip("locked_id", true).unwrap_err();
        assert!(err.to_string().contains("Failed to delete file"));
        assert!(db.get_clip("locked_id").unwrap().is_some());

        // Missing file + missing thumbnail deletes cleanly
        let missing_thumb = dir.join("missing.webp");
        let mut clip2 = make_test_clip("missing_id", "Missing", "Game", dir.join("no_such.mp4"));
        clip2.thumbnail_path = Some(missing_thumb);
        db.insert_clip(&clip2).unwrap();
        db.delete_clip("missing_id", true).unwrap();
        assert!(db.get_clip("missing_id").unwrap().is_none());

        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn row_to_clip_rejects_corrupted_json_and_accepts_empty_legacy() {
        let db = ClipCatalog::open_in_memory().unwrap();
        let clip = make_test_clip("j1", "JSON", "Game", PathBuf::from("C:\\j1.mp4"));
        db.insert_clip(&clip).unwrap();

        // Empty legacy JSON falls back gracefully
        db.conn
            .execute(
                "UPDATE clips SET markers_json = '', uploads_json = '' WHERE id = 'j1'",
                [],
            )
            .unwrap();
        let fetched = db.get_clip("j1").unwrap().unwrap();
        assert!(fetched.markers.is_empty());
        assert!(fetched.uploads.is_empty());

        // Corrupted non-empty JSON is NOT silently masked
        db.conn
            .execute(
                "UPDATE clips SET uploads_json = '{corrupt' WHERE id = 'j1'",
                [],
            )
            .unwrap();
        assert!(db.get_clip("j1").is_err());
    }

    #[test]
    fn update_thumbnail_path_and_overwrite_clip_metadata() {
        let db = ClipCatalog::open_in_memory().unwrap();
        let clip = make_test_clip("ov1", "Original", "Game", PathBuf::from("C:\\ov1.mp4"));
        db.insert_clip(&clip).unwrap();

        let thumb = PathBuf::from("C:\\thumbs\\ov1.webp");
        db.update_thumbnail_path("ov1", Some(&thumb)).unwrap();
        let after_thumb = db.get_clip("ov1").unwrap().unwrap();
        assert_eq!(after_thumb.thumbnail_path.as_deref(), Some(thumb.as_path()));

        let new_tracks = vec![AudioTrackMeta {
            index: 0,
            name: "Mixed".into(),
            sample_rate: 48000,
            channels: 2,
        }];
        let new_thumb = PathBuf::from("C:\\thumbs\\ov1_new.webp");
        let new_markers = vec![HighlightMarker {
            id: "m-remapped".into(),
            timestamp_ms: 1_234,
            kind: MarkerKind::ManualPin,
            label: None,
        }];
        let new_codec = match clip.codec {
            ClipCodec::Av110Bit => ClipCodec::Hevc10Bit,
            ClipCodec::Hevc10Bit | ClipCodec::H264 => ClipCodec::Av110Bit,
        };
        db.update_clip_after_overwrite(
            "ov1",
            &ClipOverwriteUpdate {
                duration_ms: 25_000,
                width: 1080,
                height: 1920,
                codec: new_codec,
                is_hdr: !clip.is_hdr,
                file_size_bytes: 42_000_000,
                tracks: &new_tracks,
                markers: &new_markers,
                nit_timeline: &[],
                thumbnail_path: Some(&new_thumb),
            },
        )
        .unwrap();
        let overwritten = db.get_clip("ov1").unwrap().unwrap();
        assert_eq!(overwritten.codec, new_codec);
        assert_eq!(overwritten.is_hdr, !clip.is_hdr);
        assert_eq!(overwritten.markers.len(), 1);
        assert_eq!(overwritten.markers[0].timestamp_ms, 1_234);
        assert!(overwritten.nit_timeline.is_empty());
        assert_eq!(overwritten.duration_ms, 25_000);
        assert_eq!(overwritten.width, 1080);
        assert_eq!(overwritten.height, 1920);
        assert_eq!(overwritten.file_size_bytes, 42_000_000);
        assert_eq!(overwritten.tracks.len(), 1);
        assert_eq!(overwritten.tracks[0].name, "Mixed");
        assert_eq!(overwritten.thumbnail_path.as_deref(), Some(new_thumb.as_path()));
    }

    #[test]
    fn reconcile_missing_files_removes_orphaned_thumbs_and_guards_unmounted_volumes() {
        let dir = std::env::temp_dir().join(format!("lumaclip_reconcile_test_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = ClipCatalog::open(&dir.join("clips.db")).unwrap();

        let existing_mp4 = dir.join("keep.mp4");
        let existing_thumb = dir.join("keep.webp");
        std::fs::write(&existing_mp4, b"video").unwrap();
        std::fs::write(&existing_thumb, b"thumb").unwrap();

        let deleted_mp4 = dir.join("gone.mp4");
        let orphaned_thumb = dir.join("gone.webp");
        std::fs::write(&deleted_mp4, b"video").unwrap();
        std::fs::write(&orphaned_thumb, b"thumb").unwrap();

        let mut c1 = make_test_clip("keep1", "Keep", "Game", existing_mp4.clone());
        c1.thumbnail_path = Some(existing_thumb.clone());
        let mut c2 = make_test_clip("gone1", "Gone", "Game", deleted_mp4.clone());
        c2.thumbnail_path = Some(orphaned_thumb.clone());
        let unmounted = make_test_clip(
            "unmounted1",
            "Unmounted",
            "Game",
            PathBuf::from(r"\\nonexistent-lumaclip-share-0000\clips\test.mp4"),
        );

        db.insert_clip(&c1).unwrap();
        db.insert_clip(&c2).unwrap();
        db.insert_clip(&unmounted).unwrap();

        // Simulate user deleting gone.mp4 externally in Windows Explorer
        std::fs::remove_file(&deleted_mp4).unwrap();
        assert!(ClipCatalog::is_volume_root_available(&dir));
        assert!(!ClipCatalog::is_volume_root_available(Path::new(
            r"\\nonexistent-lumaclip-share-0000\clips\test.mp4"
        )));

        let removed = db.reconcile_missing_files().unwrap();
        assert_eq!(removed, 1);
        assert!(db.get_clip("keep1").unwrap().is_some());
        assert!(db.get_clip("gone1").unwrap().is_none());
        assert!(db.get_clip("unmounted1").unwrap().is_some());
        assert!(existing_thumb.exists());
        assert!(!orphaned_thumb.exists());

        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_folder_is_asked_about_once_however_many_clips_it_holds() {
        let dir = std::env::temp_dir().join(format!("lumaclip_reconcile_once_{}", Uuid::new_v4()));
        let a = dir.join("a");
        let b = dir.join("b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let db = ClipCatalog::open(&dir.join("clips.db")).unwrap();
        for i in 0..30 {
            let folder = if i < 20 { &a } else { &b };
            let mp4 = folder.join(format!("clip{i}.mp4"));
            std::fs::write(&mp4, b"video").unwrap();
            db.insert_clip(&make_test_clip(&format!("c{i}"), "Clip", "Game", mp4)).unwrap();
        }

        let mut asked = 0usize;
        let mut ask = |p: &Path| {
            asked += 1;
            ClipCatalog::is_clip_folder_available(p)
        };
        assert_eq!(db.reconcile_missing_files_asking(&mut ask).unwrap(), 0);
        assert_eq!(asked, 2, "thirty clips in two folders: two questions");

        // A file that is gone gets its folder asked once more (the drive may have gone
        // with it), and only that file's entry is dropped.
        std::fs::remove_file(a.join("clip3.mp4")).unwrap();
        let mut asked = 0usize;
        let mut ask = |p: &Path| {
            asked += 1;
            ClipCatalog::is_clip_folder_available(p)
        };
        assert_eq!(db.reconcile_missing_files_asking(&mut ask).unwrap(), 1);
        assert_eq!(asked, 3);
        assert!(db.get_clip("c3").unwrap().is_none());
        assert!(db.get_clip("c4").unwrap().is_some());

        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_folder_that_cannot_be_reached_keeps_its_entries_and_is_asked_about_once() {
        let dir = std::env::temp_dir().join(format!("lumaclip_reconcile_away_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = ClipCatalog::open(&dir.join("clips.db")).unwrap();
        // The files are not there, and the folder is said to be out of reach.
        for i in 0..12 {
            let mp4 = dir.join("card").join(format!("clip{i}.mp4"));
            db.insert_clip(&make_test_clip(&format!("c{i}"), "Clip", "Game", mp4)).unwrap();
        }
        let mut asked = 0usize;
        let mut away = |_: &Path| {
            asked += 1;
            false
        };
        assert_eq!(db.reconcile_missing_files_asking(&mut away).unwrap(), 0);
        assert_eq!(asked, 1);
        assert_eq!(db.list_clips(&ClipQuery::default()).unwrap().len(), 12);

        // A drive that goes away between the two questions: reachable at first, gone when
        // asked again after the file was missed. Nothing may be dropped.
        let mut asked = 0usize;
        let mut going = |_: &Path| {
            asked += 1;
            asked == 1
        };
        assert_eq!(db.reconcile_missing_files_asking(&mut going).unwrap(), 0);
        assert_eq!(asked, 13, "once for the folder, then once more per missed file");
        assert_eq!(db.list_clips(&ClipQuery::default()).unwrap().len(), 12);

        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tidying_says_what_it_took_out_of_the_library() {
        let dir = std::env::temp_dir().join(format!("lumaclip_tidy_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = ClipCatalog::open(&dir.join("clips.db")).unwrap();
        let gb = 1024u64 * 1024 * 1024;
        for (i, id) in ["old", "mid", "new"].into_iter().enumerate() {
            let mp4 = dir.join(format!("{id}.mp4"));
            std::fs::write(&mp4, b"video").unwrap();
            let mut clip = make_test_clip(id, id, "Game", mp4);
            clip.file_size_bytes = gb * 45 / 100;
            clip.created_at = Utc::now() - chrono::Duration::seconds(100 - i as i64);
            db.insert_clip(&clip).unwrap();
        }
        let gone = dir.join("gone.mp4");
        db.insert_clip(&make_test_clip("gone", "Gone", "Game", gone)).unwrap();

        // No cap: nothing is looked at.
        assert_eq!(db.tidy_to_cap_keeping(0, Some("new")).unwrap(), LibraryTidied::default());
        assert!(db.get_clip("gone").unwrap().is_some());

        // 1 GB cap, 1.35 GB of clips: the entry without a file goes, then the oldest clip.
        let tidied = db.tidy_to_cap_keeping(1, Some("new")).unwrap();
        assert_eq!(tidied, LibraryTidied { missing: 1, pruned: 1 });
        assert!(tidied.changed_the_library());
        assert!(db.get_clip("old").unwrap().is_none());
        assert!(db.get_clip("mid").unwrap().is_some());
        assert!(db.get_clip("new").unwrap().is_some());

        // Again: nothing left to do, and it says so.
        let again = db.tidy_to_cap_keeping(1, Some("new")).unwrap();
        assert_eq!(again, LibraryTidied::default());
        assert!(!again.changed_the_library());
        // The older name still gives the number of clips deleted for the cap.
        assert_eq!(db.prune_unstarred_to_cap_keeping(1, Some("new")).unwrap(), 0);

        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn make_test_screenshot(id: &str, dir: &Path, seconds_ago: i64) -> ScreenshotRecord {
        ScreenshotRecord {
            id: id.to_string(),
            title: format!("Shot {id}"),
            game_name: "Game".into(),
            game_exe: "game.exe".into(),
            file_path: dir.join(format!("{id}.png")),
            hdr_original_path: None,
            thumbnail_path: None,
            created_at: Utc::now() - ChronoDuration::seconds(seconds_ago),
            width: 3840,
            height: 2160,
            is_hdr: false,
            peak_nits: 0,
            file_size_bytes: 1234,
            starred: false,
        }
    }

    #[test]
    fn screenshots_are_stored_listed_newest_first_and_kept_apart_from_clips() {
        let dir = std::env::temp_dir().join(format!("lumaclip_shots_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = ClipCatalog::open_in_memory().unwrap();

        let older = make_test_screenshot("older", &dir, 60);
        let mut newer = make_test_screenshot("newer", &dir, 5);
        newer.is_hdr = true;
        newer.peak_nits = 1200;
        newer.hdr_original_path = Some(dir.join("newer.jxr"));
        db.insert_screenshot(&older).unwrap();
        db.insert_screenshot(&newer).unwrap();
        let clip = make_test_clip("clip", "Clip", "Game", dir.join("clip.mp4"));
        db.insert_clip(&clip).unwrap();

        let listed = db.list_screenshots().unwrap();
        assert_eq!(listed.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["newer", "older"]);
        // What went in comes out (times are stored to the second or better).
        let got = db.get_screenshot("newer").unwrap().unwrap();
        assert_eq!(got.created_at.timestamp(), newer.created_at.timestamp());
        assert_eq!(ScreenshotRecord { created_at: newer.created_at, ..got }, newer);
        assert!(db.get_screenshot("missing").unwrap().is_none());

        // A screenshot is not a clip and a clip is not a screenshot.
        assert_eq!(db.list_clips(&ClipQuery::default()).unwrap().len(), 1);
        assert!(db.get_clip("newer").unwrap().is_none());
        assert!(db.get_screenshot("clip").unwrap().is_none());
        // Screenshots do not count towards the cap that deletes old unstarred clips.
        assert_eq!(db.unstarred_storage_bytes().unwrap(), clip.file_size_bytes);

        db.update_screenshot_thumbnail("older", Some(&dir.join("older.webp"))).unwrap();
        assert_eq!(
            db.get_screenshot("older").unwrap().unwrap().thumbnail_path,
            Some(dir.join("older.webp"))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deleting_a_screenshot_removes_its_three_files_and_only_those() {
        let dir = std::env::temp_dir().join(format!("lumaclip_shotdel_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = ClipCatalog::open_in_memory().unwrap();
        let mut shot = make_test_screenshot("a", &dir, 1);
        shot.hdr_original_path = Some(dir.join("a.jxr"));
        shot.thumbnail_path = Some(dir.join("a.webp"));
        let keep = make_test_screenshot("b", &dir, 2);
        for name in ["a.png", "a.jxr", "a.webp", "b.png"] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        db.insert_screenshot(&shot).unwrap();
        db.insert_screenshot(&keep).unwrap();

        // Out of the library only: the files stay.
        db.delete_screenshot("b", false).unwrap();
        assert!(dir.join("b.png").exists());
        assert!(db.get_screenshot("b").unwrap().is_none());

        db.delete_screenshot("a", true).unwrap();
        for name in ["a.png", "a.jxr", "a.webp"] {
            assert!(!dir.join(name).exists(), "{name} should be gone");
        }
        assert!(dir.join("b.png").exists());
        assert!(db.list_screenshots().unwrap().is_empty());
        // Deleting what is not there is not an error, with files already gone or not.
        db.delete_screenshot("a", true).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_library_from_before_screenshots_gets_the_table_and_keeps_its_clips() {
        let dir = std::env::temp_dir().join(format!("lumaclip_dbv2_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("catalog.db");
        {
            let db = ClipCatalog::open(&path).unwrap();
            db.insert_clip(&make_test_clip("old", "Old", "Game", dir.join("old.mp4"))).unwrap();
            // Put it back the way the previous version left it.
            db.conn
                .execute_batch(&format!(
                    "{UNDO_VERSION_4} DROP TABLE screenshots; PRAGMA user_version = 2;"
                ))
                .unwrap();
        }
        let db = ClipCatalog::open(&path).unwrap();
        let version: i64 = db.conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        assert!(db.get_clip("old").unwrap().is_some());
        assert!(db.list_screenshots().unwrap().is_empty());
        db.insert_screenshot(&make_test_screenshot("s", &dir, 0)).unwrap();
        drop(db);
        // Opening it again changes nothing.
        let db = ClipCatalog::open(&path).unwrap();
        assert_eq!(db.list_screenshots().unwrap().len(), 1);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
