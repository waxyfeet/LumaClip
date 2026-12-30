use crate::config::VideoCodec;
#[allow(unused_imports)] // named in the documentation
use crate::in_use::ClipsInUse;
use crate::hdr::{HdrLightStats, MasteringDisplayMetadata, PerSecondNitSample};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarkerKind {
    ManualPin,
    AutoAudioSpike,
    StitchJoin,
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

/// The title of a clip that nobody has named.
pub fn automatic_title(game_name: &str, at: DateTime<Utc>) -> String {
    format!("{game_name} — {}", at.with_timezone(&chrono::Local).format("%b %d %H:%M"))
}

/// Whether `title` is one that LumaClip gave a clip of `game_name`: [`automatic_title`],
/// with the "(Trim)" that an edit of such a clip got, or with the seconds that a screenshot
/// has. Which time it names does not matter:
/// it was the local time of another day, or of another time zone. The window tells the same
/// from the title (`ownName` in `utils/clips.ts`).
pub(crate) fn is_automatic_title(title: &str, game_name: &str) -> bool {
    let mut title = title.trim();
    while let Some(whole) = title.strip_suffix("(Trim)") {
        title = whole.trim_end();
    }
    let time = title.strip_prefix(game_name).and_then(|rest| rest.strip_prefix(" — "));
    title.is_empty()
        || title == game_name
        || time.is_some_and(|time| {
            // With a leap year in front, the 29th of February is a day like any other.
            let is = |form| chrono::NaiveDateTime::parse_from_str(&format!("2000 {time}"), form).is_ok();
            is("%Y %b %d %H:%M") || is("%Y %b %d %H:%M:%S")
        })
}

/// A replay is saved a moment after what it is for: this long before its end is a better
/// picture of it than its beginning.
const MOMENT_BEFORE_REPLAY_END_MS: u64 = 4_000;

impl ClipRecord {
    /// Whether the user named the clip. Told from the title and not stored: an earlier
    /// version that opens the same catalogue renames clips too.
    pub fn has_own_name(&self) -> bool {
        !is_automatic_title(&self.title, &self.game_name)
    }

    /// When the footage was recorded.
    pub fn happened_at(&self) -> DateTime<Utc> {
        self.recorded_at.unwrap_or(self.created_at)
    }

    /// The place in the clip that it is about: where its picture is taken and where
    /// "Go through the night" starts near. The one set by hand, else the last pin, else a
    /// little before the end of a replay, else the middle. The same rule as `momentOf` in
    /// the window (`utils/clips.ts`). A loud place that LumaClip marked by itself is no pin.
    pub fn moment(&self) -> u64 {
        let last = self.duration_ms.saturating_sub(1);
        if let Some(ms) = self.moment_ms {
            return ms.min(last);
        }
        let pins = self.markers.iter().filter(|m| m.kind == MarkerKind::ManualPin);
        if let Some(pin) = pins.map(|m| m.timestamp_ms).filter(|&t| t <= last).max() {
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
    /// It is not in the Recycle Bin.
    #[serde(default)]
    pub for_good: bool,
}

/// What the storage rule did after a save, so that it can be shown and, from the Recycle
/// Bin, be taken back.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TidyReceipt {
    /// In the order in which they went.
    pub removed: Vec<TidiedClip>,
    pub freed_bytes: u64,
    /// All of `removed` can be taken back from the Recycle Bin. `false`: at least one was
    /// deleted for good (the drive was nearly full, or has no Recycle Bin).
    pub to_recycle_bin: bool,
    /// Entries whose file had been deleted outside LumaClip.
    pub missing: usize,
    /// How far the clips without a star are still over the limit: the rest is too new, in
    /// use, or could not be removed. 0: the limit is met.
    #[serde(default)]
    pub over_bytes: u64,
    /// Clips that are in the library again because their file is. They need a new picture.
    #[serde(default)]
    pub came_back: Vec<String>,
}

impl TidyReceipt {
    /// Whether the list of clips is another one than before.
    pub fn changed_the_library(&self) -> bool {
        self.missing + self.removed.len() + self.came_back.len() > 0
    }
}

/// The storage rule: what [`ClipCatalog::tidy`] may take, and what it leaves alone.
pub struct TidyRules<'a> {
    /// The most that clips without a star may take; 0: no limit, nothing is removed.
    pub max_gb: u32,
    /// Clips that stay whatever happens: the one just saved (every part of it, when a
    /// recording was saved in parts), and those in use ([`ClipsInUse`]).
    pub keep: &'a dyn Fn(&str) -> bool,
    /// Where clips are saved. The rule is about the drive that this folder is on. A clip
    /// that was moved into it by hand is found again.
    pub clips_dir: &'a Path,
    pub now: DateTime<Utc>,
}

/// Whether two files or folders are on the same drive or network share, by the way they are
/// written: `D:\`, `d:/` and `\\?\D:\` are the same one. Nothing is asked of Windows, so
/// this also works for a drive that is away.
pub fn on_same_drive(a: &Path, b: &Path) -> bool {
    use std::path::{Component, Prefix};
    let drive = |path: &Path| {
        let Some(Component::Prefix(prefix)) = path.components().next() else {
            return None;
        };
        Some(match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => char::from(letter).to_lowercase().to_string(),
            Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
                format!("{}\\{}", server.to_string_lossy(), share.to_string_lossy()).to_lowercase()
            }
            _ => prefix.as_os_str().to_string_lossy().to_lowercase(),
        })
    };
    drive(a).is_some_and(|a| drive(b) == Some(a))
}

/// What the storage rule goes by, of one clip in the library
/// ([`ClipCatalog::stored_clips`]).
#[derive(Debug, Clone, PartialEq)]
pub struct StoredClip {
    pub id: String,
    pub title: String,
    pub game_name: String,
    pub file_path: PathBuf,
    pub file_size_bytes: u64,
    pub starred: bool,
    pub created_at: DateTime<Utc>,
    pub recorded_at: DateTime<Utc>,
    /// When it was back after it had been gone: by Undo, or because its file was there again.
    pub taken_back_at: Option<DateTime<Utc>>,
}

/// The storage rule in figures, before it does anything ([`storage_outlook`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StorageFigures {
    /// What the clips without a star take: this is what the limit is about.
    pub used_bytes: u64,
    pub starred_bytes: u64,
    pub cap_bytes: u64,
    /// How many more clips of the usual size fit. `None`: no limit, or too few clips to
    /// tell what the usual size is.
    pub room_for: Option<u32>,
    /// The clips that go first, in that order, and what they take together.
    pub next_ids: Vec<String>,
    pub next_bytes: u64,
    /// The clips that go at the next save because the limit is passed already.
    pub over_count: u32,
    pub over_bytes: u64,
    /// The files of those clips and their sizes, in the order in which they go. When the
    /// limit is not passed: the one that goes first when it is.
    pub going: Vec<(PathBuf, u64)>,
}

/// The storage rule leaves a clip alone for this long after it was made, and after it came
/// back from being deleted.
const RULE_SPARES_DAYS: i64 = 7;
/// How many clips [`StorageFigures::next_ids`] names.
const NEXT_TO_GO: usize = 12;
/// The usual size of a clip is that of the last so many, and not told from fewer than
/// [`USUAL_SIZE_NEEDS`].
const USUAL_SIZE_FROM: usize = 20;
const USUAL_SIZE_NEEDS: usize = 3;
/// After so many files that could not be removed the fault is not with the files, and every
/// further try would only cost time after every save.
const RULE_GIVES_UP_AFTER: usize = 10;

fn gigabytes(gb: u32) -> u64 {
    u64::from(gb) * 1024 * 1024 * 1024
}

/// The clips that the storage rule may remove, in the order in which it does.
fn may_go(clips: &[StoredClip], now: DateTime<Utc>) -> Vec<&StoredClip> {
    let spared_from = now - chrono::Duration::days(RULE_SPARES_DAYS);
    let mut old: Vec<&StoredClip> = clips
        .iter()
        .filter(|c| !c.starred && c.created_at.max(c.taken_back_at.unwrap_or(c.created_at)) < spared_from)
        .collect();
    old.sort_by_key(|c| c.created_at);
    old
}

/// What the storage rule would do with a limit of `max_gb`. `clips`: the ones on the drive
/// that new clips go to ([`on_same_drive`]) whose place can be reached, because the rule
/// neither counts nor takes any other.
pub fn storage_outlook(clips: &[StoredClip], max_gb: u32, now: DateTime<Utc>) -> StorageFigures {
    let taken_by = |starred: bool| -> u64 {
        clips.iter().filter(|c| c.starred == starred).map(|c| c.file_size_bytes).sum()
    };
    let mut figures = StorageFigures {
        used_bytes: taken_by(false),
        starred_bytes: taken_by(true),
        cap_bytes: gigabytes(max_gb),
        ..Default::default()
    };
    if max_gb == 0 {
        return figures;
    }

    let mut newest: Vec<&StoredClip> = clips.iter().collect();
    newest.sort_by_key(|c| std::cmp::Reverse(c.created_at));
    let mut sizes: Vec<u64> =
        newest.iter().take(USUAL_SIZE_FROM).map(|c| c.file_size_bytes).collect();
    sizes.sort_unstable();
    if sizes.len() >= USUAL_SIZE_NEEDS {
        let usual = sizes[sizes.len() / 2].max(1);
        let room = figures.cap_bytes.saturating_sub(figures.used_bytes) / usual;
        figures.room_for = Some(u32::try_from(room).unwrap_or(u32::MAX));
    }

    let mut left = figures.used_bytes;
    for clip in may_go(clips, now) {
        if figures.next_ids.len() < NEXT_TO_GO {
            figures.next_ids.push(clip.id.clone());
            figures.next_bytes += clip.file_size_bytes;
        }
        let goes_at_once = left > figures.cap_bytes;
        if goes_at_once {
            left = left.saturating_sub(clip.file_size_bytes);
            figures.over_count += 1;
            figures.over_bytes += clip.file_size_bytes;
        }
        if goes_at_once || figures.going.is_empty() {
            figures.going.push((clip.file_path.clone(), clip.file_size_bytes));
        }
    }
    figures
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

/// How many bars the strip on a clip's card has (`LightStrip.tsx`).
const BARS_ON_A_CARD: usize = 24;

/// The brightness of a clip as the strip on its card shows it: the brightest second of each
/// of [`BARS_ON_A_CARD`] equal stretches, noted at the beginning of its stretch.
fn brightness_on_a_card(seconds: Vec<PerSecondNitSample>) -> Vec<PerSecondNitSample> {
    if seconds.len() <= BARS_ON_A_CARD {
        return seconds;
    }
    let stretch = |bar: usize| bar * seconds.len() / BARS_ON_A_CARD;
    (0..BARS_ON_A_CARD)
        .filter_map(|bar| {
            let stretch = &seconds[stretch(bar)..stretch(bar + 1)];
            let brightest = stretch.iter().max_by_key(|s| s.peak_nits)?;
            Some(PerSecondNitSample { sec_offset: stretch[0].sec_offset, ..*brightest })
        })
        .collect()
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

impl UnreachablePlace {
    /// Why nothing can be done with a clip there, in the user's words.
    pub fn in_words(&self) -> String {
        if self.is_drive {
            format!("{} is not connected", self.place)
        } else {
            format!("its folder was not found: {}", self.place)
        }
    }
}

/// How long the user can take a delete back before the file goes.
pub const UNDO_SECS: u32 = 10;

/// Why a clip that something is working with is not deleted.
pub const CLIP_IS_IN_USE: &str = "it is open in the editor or still being exported";

/// A clip that was to be deleted and was not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptClip {
    pub id: String,
    pub title: String,
    /// In the user's words, to follow "was not deleted:".
    pub reason: String,
}

/// What [`ClipCatalog::begin_delete`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeleteBegun {
    /// The clips that are out of the library now.
    pub taken_out: Vec<String>,
    /// What Undo brings back: these, and the ones of the deletes just before.
    pub undo_count: u32,
    /// So many of those are to be deleted for good.
    pub for_good_count: u32,
}

/// What [`ClipCatalog::finish_deletes`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeletesFinished {
    /// Clips whose file is gone now.
    pub gone: Vec<String>,
    /// Clips that are in the library again because their file could not be removed.
    pub kept: Vec<KeptClip>,
    /// Clips nothing was done about because the catalogue could not be written: ask again.
    pub put_off: usize,
}

/// What comparing the library with the files changed
/// ([`ClipCatalog::reconcile_missing_files`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reconciled {
    /// Clips that are hidden now because their file is gone.
    pub missing: usize,
    /// Clips that are in the library because their file is there again, or was found under
    /// another name. One that LumaClip had deleted has no picture any more.
    pub came_back: Vec<String>,
}

impl Reconciled {
    /// Whether the list of clips is another one than before.
    pub fn changed_the_library(&self) -> bool {
        self.missing + self.came_back.len() > 0
    }
}

/// Who removes the file of a clip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum By<'a> {
    /// The user, with a delete that waits in this batch.
    Batch(&'a str),
    /// The storage rule. What it did is noted for the user.
    TheRule,
    /// Removed immediately without an Undo window or storage-rule receipt.
    Immediate,
}

/// What became of a clip whose file was to be removed.
enum Taken {
    Removed { recycled: bool },
    /// There was no file to remove.
    GoneAlready,
    /// The clip is not what it was a moment ago (taken back, or deleted by someone else):
    /// nothing was done.
    Changed,
    /// The file would not go. It is where it was, and the clip is in the library.
    Kept(anyhow::Error),
}

/// Held while the file of a clip is being removed, from the moment its row says so. In
/// between the file is there although its row says that it is gone, and that is also how a
/// file looks that has come back.
static REMOVING: Mutex<()> = Mutex::new(());

pub(crate) fn one_removal_at_a_time() -> MutexGuard<'static, ()> {
    REMOVING.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Whether the time to take a delete back is over. A time that lies ahead (the clock was
/// set back since) is over too, or the delete would wait until the clock has caught up.
pub(crate) fn undo_is_over(trashed_at: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
    let undo = chrono::Duration::seconds(i64::from(UNDO_SECS));
    !trashed_at.is_some_and(|t| t <= now && now - t < undo)
}

/// A clip whose file is gone is remembered for this long. Until then it comes back, with
/// its name, star and pins, when its file does.
const REMEMBERED_DAYS: i64 = 60;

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

/// The version of the catalogue's tables and columns that this program writes.
pub(crate) const SCHEMA_VERSION: i64 = 5;
/// How long a connection waits while another one writes.
const WAIT_FOR_OTHERS: Duration = Duration::from_secs(5);

/// SQLite-backed clip catalog shared by `lumaclip-daemon` and `lumaclip-studio`.
pub struct ClipCatalog {
    pub(crate) conn: Connection,
}

impl ClipCatalog {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)
            .with_context(|| format!("Failed to open SQLite catalog at {}", path.display()))?;
        conn.busy_timeout(WAIT_FOR_OTHERS)?;
        let catalog = Self { conn };

        // Nothing in the file has changed yet: the moment to keep it for somebody who goes
        // back to the version that made it.
        if let Err(e) = catalog.keep_earlier_form(path) {
            tracing::warn!("Could not keep the catalogue as an earlier version left it: {e:#}");
        }

        Self::use_write_ahead_log(&catalog.conn)?;
        catalog.conn.pragma_update(None, "synchronous", "NORMAL")?;
        catalog.migrate()?;
        Ok(catalog)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        conn.busy_timeout(WAIT_FOR_OTHERS)?;
        let catalog = Self { conn };
        catalog.migrate()?;
        Ok(catalog)
    }

    /// The switch needs the file to itself for a moment. When another thread opens the same
    /// new catalogue right now, SQLite does not wait for that as it does otherwise but says
    /// at once that the database is locked.
    fn use_write_ahead_log(conn: &Connection) -> Result<()> {
        let begun = Instant::now();
        loop {
            let switched = conn
                .query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))
                .and_then(|mode| match mode.eq_ignore_ascii_case("wal") {
                    true => Ok(mode),
                    false => conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0)),
                });
            match switched {
                Ok(_) => return Ok(()),
                Err(e)
                    if e.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy)
                        && begun.elapsed() < WAIT_FOR_OTHERS =>
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) => return Err(e.into()),
            }
        }
    }

    pub(crate) fn user_version(&self) -> Result<i64> {
        Ok(self.conn.query_row("PRAGMA user_version", [], |r| r.get(0))?)
    }

    /// Brings a catalogue from an earlier version up to [`SCHEMA_VERSION`], in one step or
    /// not at all.
    fn migrate(&self) -> Result<()> {
        if self.user_version()? >= SCHEMA_VERSION {
            return Ok(());
        }
        let tx = ImmediateTxGuard::begin(&self.conn)?;
        // Read under the lock: another connection may have done some or all of this while
        // this one waited for it.
        let version = self.user_version()?;
        if version < 1 {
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
                "#,
            )?;
        }
        if version < 2 {
            // The clip's real codec. A column of its own, so that the `codec` column keeps
            // holding only values every earlier version can read.
            self.conn.execute_batch("ALTER TABLE clips ADD COLUMN exact_codec TEXT;")?;
        }
        if version < 3 {
            // Screenshots. A new table: an earlier version opening this file does not look
            // at it, and finds `clips` exactly as it knows it.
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
                "#,
            )?;
        }
        if version < 4 {
            // The night: when and how a clip came about, the user's own work on it, what a
            // delete left behind, and the sessions it belongs to. Only new columns and a
            // new table: an earlier version names its columns in every statement and does
            // not see them. The edit comes last because it can be long: SQLite reads
            // through it to get at a column behind it.
            self.conn.execute_batch(
                r#"
                ALTER TABLE clips ADD COLUMN recorded_at TEXT;
                ALTER TABLE clips ADD COLUMN origin TEXT;
                ALTER TABLE clips ADD COLUMN source_id TEXT;
                ALTER TABLE clips ADD COLUMN moment_ms INTEGER;
                ALTER TABLE clips ADD COLUMN reviewed_at TEXT;
                ALTER TABLE clips ADD COLUMN sdr_white_nits REAL;
                ALTER TABLE clips ADD COLUMN missing_since TEXT;
                ALTER TABLE clips ADD COLUMN trashed_at TEXT;
                ALTER TABLE clips ADD COLUMN trash_batch TEXT;
                ALTER TABLE clips ADD COLUMN trash_for_good INTEGER;
                ALTER TABLE clips ADD COLUMN tidied_for_good INTEGER;
                ALTER TABLE clips ADD COLUMN taken_back_at TEXT;
                ALTER TABLE clips ADD COLUMN edit_json TEXT;
                CREATE TABLE IF NOT EXISTS play_sessions (
                    id TEXT PRIMARY KEY,
                    game_name TEXT NOT NULL,
                    game_exe TEXT NOT NULL,
                    started_at TEXT NOT NULL,
                    ended_at TEXT NOT NULL,
                    gaps_json TEXT NOT NULL DEFAULT '[]'
                );
                CREATE INDEX IF NOT EXISTS idx_play_sessions_started_at ON play_sessions(started_at DESC);
                "#,
            )?;
        }
        if version < 5 {
            // What the user does with a screenshot: the part of it that is kept, and a delete
            // that Undo can still take back. New columns again, which an earlier version does
            // not see.
            self.conn.execute_batch(
                r#"
                ALTER TABLE screenshots ADD COLUMN crop_json TEXT;
                ALTER TABLE screenshots ADD COLUMN trashed_at TEXT;
                ALTER TABLE screenshots ADD COLUMN trash_for_good INTEGER;
                "#,
            )?;
        }
        self.conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        tx.commit()
    }

    /// Every column of `clips` that makes a [`ClipRecord`], in the order
    /// [`Self::row_to_clip`] reads them.
    const CLIP_COLUMNS: &'static str =
        "id, title, game_name, game_exe, file_path, thumbnail_path, created_at, duration_ms, \
         width, height, fps, codec, is_hdr, max_cll, max_fall, mastering_json, file_size_bytes, \
         starred, tracks_json, markers_json, nit_timeline_json, uploads_json, exact_codec, \
         recorded_at, origin, source_id, moment_ms, reviewed_at, edit_json, sdr_white_nits";

    /// The rows that are clips in the library. The others are hidden, in one of three
    /// ways:
    ///
    /// | `trashed_at` | `trash_batch` | `missing_since` | |
    /// |---|---|---|---|
    /// | set | set | - | deleted by the user a moment ago; the file is still where it was, and Undo brings the clip back |
    /// | set | - | set | removed by LumaClip: the file is in the Recycle Bin or deleted, or on its way there |
    /// | - | - | set | the file went away without LumaClip (deleted, renamed or moved in Explorer) |
    ///
    /// In the last two the clip comes back by itself when its file does. So nothing here
    /// may be asked of `clips` without saying which of these rows are meant.
    const IN_LIBRARY: &'static str = "trashed_at IS NULL AND missing_since IS NULL";

    /// The rows whose file is where they say: the library, and what Undo can bring back.
    const WITH_FILE: &'static str =
        "(trash_batch IS NOT NULL OR (trashed_at IS NULL AND missing_since IS NULL))";

    /// Makes a hidden row a clip in the library again.
    const SHOW_AGAIN: &'static str = "trashed_at = NULL, trash_batch = NULL, trash_for_good = NULL, \
         tidied_for_good = NULL, missing_since = NULL";

    /// Runs `write` so that what it commits is on the disk when this returns. Otherwise the
    /// last commits can be gone after a power cut. That is no loss for most of them; it is
    /// for "take this delete back".
    pub(crate) fn surely_written<T>(&self, write: impl FnOnce() -> Result<T>) -> Result<T> {
        self.conn.pragma_update(None, "synchronous", "FULL")?;
        let result = write();
        // Left at FULL, later writes would only be slower.
        let _ = self.conn.pragma_update(None, "synchronous", "NORMAL");
        result
    }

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

    pub(crate) const SCREENSHOT_COLUMNS: &'static str =
        "id, title, game_name, game_exe, file_path, hdr_original_path, thumbnail_path, \
         created_at, width, height, is_hdr, peak_nits, file_size_bytes, starred";

    pub(crate) fn row_to_screenshot(r: &rusqlite::Row<'_>) -> rusqlite::Result<ScreenshotRecord> {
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

    /// Adds a clip, or writes it anew. It is on the disk when this returns: the recording that
    /// the clip was made from is deleted next.
    pub fn insert_clip(&self, clip: &ClipRecord) -> Result<()> {
        self.surely_written(|| self.write_clip(clip))
    }

    /// Adds a clip that was recorded just now, as far as the clock knows. When it stands in the
    /// past (it begins years back after the battery on the mainboard has run out), the clip
    /// gets the date of the newest one there is and a moment more: with its own it would be the
    /// first to go as soon as the clips take up too much. Such a clock is known by every clip
    /// recorded so far being from the future. When only some are, the clock was ahead once,
    /// and they do not count.
    pub fn insert_new_clip(&self, clip: &ClipRecord) -> Result<()> {
        let recorded = |order: &str| -> Result<Option<DateTime<Utc>>> {
            let one = format!(
                "SELECT created_at FROM clips WHERE COALESCE(origin, 'replay') NOT IN ('edit', 'added') \
                 ORDER BY created_at {order} LIMIT 1"
            );
            Ok(Self::optional_time(self.conn.query_row(&one, [], |r| r.get(0)).optional()?))
        };
        let is_behind = recorded("ASC")?.is_some_and(|first| clip.created_at < first);
        let Some(newest) = recorded("DESC")?.filter(|_| is_behind) else {
            return self.insert_clip(clip);
        };
        let ended_at = clip.recorded_at.unwrap_or(clip.created_at);
        let behind = newest - ended_at + chrono::Duration::milliseconds(1);
        tracing::warn!("The clock of this PC is at least {} hours behind", behind.num_hours());
        self.insert_clip(&ClipRecord {
            created_at: clip.created_at + behind,
            recorded_at: Some(ended_at + behind),
            ..clip.clone()
        })
    }

    fn write_clip(&self, clip: &ClipRecord) -> Result<()> {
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

    /// The clips in the library, newest first. Their brightness is thinned out to what the
    /// strip on a card shows ([`brightness_on_a_card`]); [`Self::get_clip`] has all of it.
    /// It is by far the largest part of a clip: for 5,000 HDR clips 47 of 54 MB.
    pub fn list_clips(&self, q: &ClipQuery) -> Result<Vec<ClipRecord>> {
        let mut sql = format!(
            "SELECT {} FROM clips WHERE {}",
            Self::CLIP_COLUMNS
                .replace("nit_timeline_json", "CASE WHEN is_hdr THEN nit_timeline_json ELSE '[]' END"),
            Self::IN_LIBRARY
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
                Ok(mut clip) => {
                    clip.nit_timeline = brightness_on_a_card(clip.nit_timeline);
                    out.push(clip);
                }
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

    /// One clip of the library, whole. `None` also for a clip that has been deleted or whose
    /// file is gone, although its row is still there.
    pub fn get_clip(&self, id: &str) -> Result<Option<ClipRecord>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {} FROM clips WHERE id = ?1 AND {}",
            Self::CLIP_COLUMNS,
            Self::IN_LIBRARY
        ))?;
        let mut rows = stmt.query_map(params![id], Self::row_to_clip)?;
        match rows.next() {
            Some(r) => Ok(Some(r?)),
            None => Ok(None),
        }
    }

    /// Writes the same thing to several clips, to all of them or to none.
    fn update_each(&self, ids: &[String], sql: &str, value: &dyn rusqlite::ToSql) -> Result<()> {
        let tx = ImmediateTxGuard::begin(&self.conn)?;
        {
            let mut stmt = self.conn.prepare(sql)?;
            for id in ids {
                stmt.execute(params![id, value])?;
            }
        }
        tx.commit()
    }

    pub fn set_starred(&self, ids: &[String], starred: bool) -> Result<()> {
        self.update_each(ids, "UPDATE clips SET starred = ?2 WHERE id = ?1", &starred)
    }

    /// Notes that the user has looked at these clips in "Go through the night".
    pub fn mark_reviewed(&self, ids: &[String], at: DateTime<Utc>) -> Result<()> {
        self.update_each(ids, "UPDATE clips SET reviewed_at = ?2 WHERE id = ?1", &at.to_rfc3339())
    }

    /// Sets the moment a clip is about (`None`: back to the one worked out). One behind the
    /// end becomes the end.
    pub fn set_moment(&self, id: &str, moment_ms: Option<u64>) -> Result<()> {
        let moment_ms = moment_ms.map(|ms| i64::try_from(ms).unwrap_or(i64::MAX));
        self.conn.execute(
            "UPDATE clips SET moment_ms = MIN(?2, MAX(duration_ms - 1, 0)) WHERE id = ?1",
            params![id, moment_ms],
        )?;
        Ok(())
    }

    /// Keeps the editor's work with a clip (`None` forgets it). The recording is not
    /// touched.
    pub fn save_edit(&self, id: &str, edit: Option<&serde_json::Value>) -> Result<()> {
        self.conn.execute(
            "UPDATE clips SET edit_json = ?2 WHERE id = ?1",
            params![id, edit.map(|e| e.to_string())],
        )?;
        Ok(())
    }

    /// Names a clip. An empty name takes the clip's name back: its title is then again the
    /// [`automatic_title`], so that an earlier version, which shows the title as it is, has
    /// something to show as well.
    pub fn rename_clip(&self, id: &str, title: &str) -> Result<()> {
        let mut title = title.trim().to_string();
        if title.is_empty() {
            let clip: Option<(String, String, Option<String>)> = self
                .conn
                .query_row(
                    "SELECT game_name, created_at, recorded_at FROM clips WHERE id = ?1",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((game_name, created_at, recorded_at)) = clip else {
                return Ok(());
            };
            let at = match Self::optional_time(recorded_at) {
                Some(at) => at,
                None => Self::parse_created_at(id, &created_at)?,
            };
            title = automatic_title(&game_name, at);
        }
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
        let mut stmt = self.conn.prepare(&format!(
            "SELECT id, file_path, codec FROM clips WHERE exact_codec IS NULL AND {}",
            Self::IN_LIBRARY
        ))?;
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
    /// Library never describes the file that used to be there. While the file was being
    /// replaced there was none for an instant, and the clip may have been hidden for that.
    pub fn update_clip_after_overwrite(&self, id: &str, upd: &ClipOverwriteUpdate<'_>) -> Result<()> {
        self.surely_written(|| {
            self.conn.execute(
                "UPDATE clips SET duration_ms = ?2, width = ?3, height = ?4, file_size_bytes = ?5, \
                 tracks_json = ?6, thumbnail_path = ?7, codec = ?8, is_hdr = ?9, markers_json = ?10, \
                 nit_timeline_json = ?11, exact_codec = ?12, missing_since = NULL WHERE id = ?1",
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
        })
    }

    /// Records that a clip's file was replaced by a more compressed copy of itself: only
    /// its size and codec are new, and the file is there (see
    /// [`Self::update_clip_after_overwrite`]). Everything else in the row is left as it is,
    /// including what may have been written to it while the copy was being made.
    pub fn update_clip_after_shrink(&self, id: &str, file_size_bytes: u64, codec: ClipCodec) -> Result<()> {
        self.surely_written(|| {
            self.conn.execute(
                "UPDATE clips SET file_size_bytes = ?2, codec = ?3, exact_codec = ?4, missing_since = NULL \
                 WHERE id = ?1",
                params![
                    id,
                    file_size_bytes as i64,
                    serde_json::to_string(&codec.legacy_column_value())?,
                    serde_json::to_string(&codec)?,
                ],
            )?;
            Ok(())
        })
    }

    /// Notes where a clip was posted, also for one that was deleted or whose file went away
    /// while it was being sent: the link is there again when the clip is.
    pub fn add_upload_record(&self, clip_id: &str, provider: &str, url: &str) -> Result<UploadRecord> {
        let tx = ImmediateTxGuard::begin(&self.conn)?;
        let raw: String = self
            .conn
            .query_row("SELECT uploads_json FROM clips WHERE id = ?1", params![clip_id], |r| r.get(0))
            .optional()?
            .with_context(|| format!("Clip {clip_id} not found"))?;
        let mut uploads: Vec<UploadRecord> =
            Self::parse_json_vec_or_legacy_empty(clip_id, "uploads_json", 0, &raw)?;
        let record = UploadRecord {
            id: Uuid::new_v4().to_string(),
            provider: provider.to_string(),
            url: url.to_string(),
            uploaded_at: Utc::now(),
        };
        uploads.push(record.clone());
        let uploads_json = serde_json::to_string(&uploads)?;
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

    /// The name of the drive or share `path` is on, as in [`UnreachablePlace::place`]. Empty
    /// for a path without one.
    pub fn drive_name(path: &Path) -> String {
        Self::volume_root(path).unwrap_or_default().display().to_string()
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

    /// Whether `file` is gone from a folder that is there. The folder is asked after the
    /// file was missed, or a drive that has just gone away would make its files look deleted.
    pub(crate) fn file_is_gone(file: &Path) -> bool {
        matches!(file.try_exists(), Ok(false)) && Self::is_clip_folder_available(file)
    }

    /// Compares the library with the files. A clip whose file is gone from a folder that is
    /// there is hidden, with everything that belongs to it, and is there again as soon as
    /// its file is: restored from the Recycle Bin, moved back, or on the card that was in
    /// the reader before this one. A clip that has been hidden for [`REMEMBERED_DAYS`] is
    /// forgotten, unless the storage rule took it and nobody has read that yet. Nothing is
    /// concluded about a place that cannot be reached.
    ///
    /// `clips_dir`: where files that were renamed or moved in Explorer are looked for.
    pub fn reconcile_missing_files(&self, clips_dir: &Path) -> Result<Reconciled> {
        self.reconcile_missing_files_asking(clips_dir, Utc::now(), &mut Self::is_clip_folder_available)
    }

    /// [`Self::reconcile_missing_files`] with the question "can this clip's folder be
    /// reached?" passed in, so that a test can see how often it is asked.
    fn reconcile_missing_files_asking(
        &self,
        clips_dir: &Path,
        now: DateTime<Utc>,
        folder_is_there: &mut dyn FnMut(&Path) -> bool,
    ) -> Result<Reconciled> {
        struct Row {
            id: String,
            path: PathBuf,
            bytes: i64,
            hidden: bool,
            /// Since when; `None` also when that cannot be read.
            since: Option<DateTime<Utc>>,
            is_news: bool,
        }
        // Not the ones that Undo can still bring back: their files are where they were, and
        // [`Self::finish_deletes`] deals with them.
        let mut stmt = self.conn.prepare(
            "SELECT id, file_path, COALESCE(missing_since, trashed_at), file_size_bytes, \
             tidied_for_good IS NOT NULL FROM clips WHERE trash_batch IS NULL",
        )?;
        let rows: Vec<Row> = stmt
            .query_map([], |r| {
                let since: Option<String> = r.get(2)?;
                Ok(Row {
                    id: r.get(0)?,
                    path: PathBuf::from(r.get::<_, String>(1)?),
                    bytes: r.get(3)?,
                    hidden: since.is_some(),
                    since: Self::optional_time(since),
                    is_news: r.get(4)?,
                })
            })?
            .collect::<std::result::Result<_, _>>()?;
        drop(stmt);

        // One answer per folder for this pass. Every question goes to Windows, and about a
        // card reader with no card in it an answer is slow (about 50 ms each where it was
        // measured): asked per clip, forty clips on a card that is out cost two seconds
        // after every save and on every refresh.
        let mut folders: std::collections::HashMap<PathBuf, bool> = std::collections::HashMap::new();
        let mut missing = Vec::new();
        let mut back = Vec::new();
        let mut forget = Vec::new();
        for row in rows {
            let folder = row.path.parent().unwrap_or(&row.path).to_path_buf();
            if !*folders.entry(folder).or_insert_with(|| folder_is_there(&row.path)) {
                continue;
            }
            let there = match row.path.try_exists() {
                Ok(there) => there,
                Err(err) => {
                    tracing::warn!("Skipping reconcile check for '{}': {err}", row.path.display());
                    continue;
                }
            };
            if there {
                if row.hidden {
                    back.push(row);
                }
                continue;
            }
            let long_gone = !row.is_news
                && row.since.is_some_and(|t| now - t > chrono::Duration::days(REMEMBERED_DAYS));
            // The folder is asked once more after the miss, and Windows is asked, not the
            // answer from above: a drive that goes away between the two questions makes
            // every file on it look deleted.
            if (!row.hidden || long_gone) && folder_is_there(&row.path) {
                if row.hidden { &mut forget } else { &mut missing }.push(row);
            }
        }

        let mut done = Reconciled::default();
        let mut hidden_now = Vec::new();
        if !missing.is_empty() {
            let tx = ImmediateTxGuard::begin(&self.conn)?;
            for row in missing {
                // Looked at a second time: while a clip is replaced by an edited or shrunk
                // copy of itself, there is no file for an instant.
                if !matches!(row.path.try_exists(), Ok(false)) {
                    continue;
                }
                let hidden = self.conn.execute(
                    &format!("UPDATE clips SET missing_since = ?2 WHERE id = ?1 AND {}", Self::IN_LIBRARY),
                    params![row.id, now.to_rfc3339()],
                )?;
                if hidden > 0 {
                    hidden_now.push(row);
                }
            }
            tx.commit()?;
        }
        if let Some(first) = hidden_now.first() {
            tracing::info!(
                "Hidden from the Library, because their files are gone: {} clip(s), the first {}",
                hidden_now.len(),
                first.path.display()
            );
        }

        // A name can have been given twice: a trim is deleted, and the next one of the same
        // clip is called the same. Then the file is not that of the clip that is hidden but
        // of the one that has it now, or else of the one that it has the size of.
        back.sort_by_key(|row| !row.path.metadata().is_ok_and(|m| m.len() == row.bytes as u64));
        for row in back {
            // Not while a file is being removed: its row is ahead of it then.
            let _no_removal_now = one_removal_at_a_time();
            if !matches!(row.path.try_exists(), Ok(true)) {
                continue;
            }
            // Most likely the user has put it back, and then the storage rule must not take
            // it at the next save.
            let shown = self.conn.execute(
                &format!(
                    "UPDATE clips SET taken_back_at = ?2, {} WHERE id = ?1 AND NOT {with_file} AND NOT EXISTS \
                     (SELECT 1 FROM clips WHERE file_path = ?3 COLLATE NOCASE AND {with_file})",
                    Self::SHOW_AGAIN,
                    with_file = Self::WITH_FILE
                ),
                params![row.id, now.to_rfc3339(), row.path.to_string_lossy()],
            )?;
            if shown > 0 {
                done.came_back.push(row.id);
            }
        }
        if !done.came_back.is_empty() {
            tracing::info!("In the Library again, because their files are: {} clip(s)", done.came_back.len());
        }

        for row in forget {
            self.forget_clip(&row.id)?;
        }

        // The last chance for a clip without a file: it may only have another name. Asked
        // for as long as one is missing, because a file can turn up later.
        let still_missing = self.id_and_file(
            "SELECT id, file_path FROM clips WHERE missing_since IS NOT NULL AND trashed_at IS NULL",
        )?;
        if !still_missing.is_empty() {
            match self.reattach_moved_files(clips_dir) {
                Ok(0) => {}
                Ok(found) => {
                    tracing::info!("Found under another name: the files of {found} clip(s)");
                    for (id, _) in still_missing {
                        if self.is_in_library(&id)? {
                            done.came_back.push(id);
                        }
                    }
                }
                Err(e) => tracing::warn!("Could not look for files that were moved: {e:#}"),
            }
        }
        for row in hidden_now {
            if !self.is_in_library(&row.id)? {
                done.missing += 1;
            }
        }
        Ok(done)
    }

    fn is_starred(&self, id: &str) -> Result<bool> {
        Ok(self
            .conn
            .query_row("SELECT starred FROM clips WHERE id = ?1", params![id], |r| r.get(0))
            .optional()?
            .unwrap_or(false))
    }

    fn is_in_library(&self, id: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            &format!("SELECT EXISTS (SELECT 1 FROM clips WHERE id = ?1 AND {})", Self::IN_LIBRARY),
            params![id],
            |r| r.get(0),
        )?)
    }

    /// Removes what is left of a hidden clip: its row, and its picture if it has one.
    fn forget_clip(&self, id: &str) -> Result<()> {
        let picture: Option<Option<String>> = self
            .conn
            .query_row(
                &format!(
                    "DELETE FROM clips WHERE id = ?1 AND NOT {} RETURNING thumbnail_path",
                    Self::WITH_FILE
                ),
                params![id],
                |r| r.get(0),
            )
            .optional()?;
        Self::remove_own_thumbnail(picture.flatten());
        Ok(())
    }

    /// Takes clips out of the library and leaves their files alone: the first half of a
    /// delete. [`Self::undo_delete`] takes it back, [`Self::finish_deletes`] completes it.
    ///
    /// `clips`: ids, each with whether the user is told that the file will be deleted for
    /// good because the Recycle Bin does not take it. `batch` names them all together. A clip
    /// that is not in the library any more is not taken out.
    ///
    /// The user has one Undo for everything he has deleted in the last seconds. So earlier
    /// deletes whose time is not over become a part of this one and wait as long as it does.
    pub fn begin_delete(
        &self,
        batch: &str,
        clips: &[(String, bool)],
        now: DateTime<Utc>,
    ) -> Result<DeleteBegun> {
        let tx = ImmediateTxGuard::begin(&self.conn)?;
        let mut taken_out = Vec::with_capacity(clips.len());
        for (id, for_good) in clips {
            let rows = self.conn.execute(
                &format!(
                    "UPDATE clips SET trashed_at = ?2, trash_batch = ?3, trash_for_good = ?4 \
                     WHERE id = ?1 AND {}",
                    Self::IN_LIBRARY
                ),
                params![id, now.to_rfc3339(), batch, for_good],
            )?;
            if rows > 0 {
                taken_out.push(id.clone());
            }
        }
        if !taken_out.is_empty() {
            let mut stmt = self
                .conn
                .prepare("SELECT DISTINCT trash_batch, trashed_at FROM clips WHERE trash_batch <> ?1")?;
            let earlier: Vec<(String, Option<String>)> = stmt
                .query_map(params![batch], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<std::result::Result<_, _>>()?;
            for (other, trashed_at) in earlier {
                if !undo_is_over(Self::optional_time(trashed_at), now) {
                    self.conn.execute(
                        "UPDATE clips SET trash_batch = ?2, trashed_at = ?3 WHERE trash_batch = ?1",
                        params![other, batch, now.to_rfc3339()],
                    )?;
                }
            }
        }
        let (undo_count, for_good_count) = self.conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(trash_for_good), 0) FROM clips WHERE trash_batch = ?1",
            params![batch],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        tx.commit()?;
        Ok(DeleteBegun { taken_out, undo_count, for_good_count })
    }

    /// The files of deletes that are not carried out yet, as far as the user was told that
    /// they go to the Recycle Bin.
    pub fn files_for_the_bin(&self) -> Result<Vec<PathBuf>> {
        let mut stmt = self.conn.prepare(
            "SELECT file_path FROM clips WHERE trash_batch IS NOT NULL AND missing_since IS NULL \
             AND COALESCE(trash_for_good, 0) = 0",
        )?;
        let files = stmt
            .query_map([], |r| Ok(PathBuf::from(r.get::<_, String>(0)?)))?
            .collect::<std::result::Result<_, _>>()?;
        Ok(files)
    }

    /// Takes a delete back and returns the clips that are in the library again: the ones
    /// whose file has not been removed yet. It is on the disk when this returns, or the
    /// next start after a power cut would carry the delete out after all.
    pub fn undo_delete(&self, batch: &str, now: DateTime<Utc>) -> Result<Vec<String>> {
        self.surely_written(|| {
            let mut stmt = self.conn.prepare(&format!(
                "UPDATE clips SET taken_back_at = ?2, {} WHERE trash_batch = ?1 AND missing_since IS NULL \
                 RETURNING id",
                Self::SHOW_AGAIN
            ))?;
            let ids = stmt
                .query_map(params![batch, now.to_rfc3339()], |r| r.get(0))?
                .collect::<std::result::Result<_, _>>()?;
            Ok(ids)
        })
    }

    /// For a catalogue that was put back from a copy. What was being deleted when the copy
    /// was made has been deleted or taken back since: those deletes are called off. And the
    /// storage rule spares every clip as if it had just come back, because the stars that
    /// were given since then are not in the copy.
    pub fn settle_after_copy(&self, now: DateTime<Utc>) -> Result<()> {
        self.surely_written(|| {
            let tx = ImmediateTxGuard::begin(&self.conn)?;
            let deletes = format!("UPDATE clips SET {} WHERE trash_batch IS NOT NULL", Self::SHOW_AGAIN);
            self.conn.execute(&deletes, [])?;
            self.conn.execute(Self::SHOW_SCREENSHOTS_AGAIN, [])?;
            let spared = format!("UPDATE clips SET taken_back_at = ?1 WHERE {}", Self::IN_LIBRARY);
            self.conn.execute(&spared, params![now.to_rfc3339()])?;
            tx.commit()
        })
    }

    /// Completes deletes: the files of `batch`, or (`None`) of every delete whose time for
    /// Undo is over, whichever run of LumaClip it was asked for in. `remove` takes one file
    /// away and is told whether the user knows that it is deleted for good; it answers
    /// whether the file is in the Recycle Bin.
    ///
    /// A delete that cannot be carried out now is called off, and the clip is back in the
    /// library: it is in use after all, its drive is away, or its file cannot be removed. It
    /// is not kept for later, when nobody thinks of it any more and another card may be in
    /// the reader.
    pub fn finish_deletes(
        &self,
        batch: Option<&str>,
        now: DateTime<Utc>,
        in_use: &dyn Fn(&str) -> bool,
        remove: &mut dyn FnMut(&Path, bool) -> Result<bool>,
    ) -> Result<DeletesFinished> {
        struct Waiting {
            id: String,
            title: String,
            file: PathBuf,
            for_good: bool,
            batch: String,
            trashed_at: Option<DateTime<Utc>>,
        }
        let mut stmt = self.conn.prepare(
            "SELECT id, title, file_path, COALESCE(trash_for_good, 0), trash_batch, trashed_at FROM clips \
             WHERE trash_batch IS NOT NULL AND trashed_at IS NOT NULL AND missing_since IS NULL \
             ORDER BY created_at",
        )?;
        let waiting: Vec<Waiting> = stmt
            .query_map([], |r| {
                Ok(Waiting {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    file: PathBuf::from(r.get::<_, String>(2)?),
                    for_good: r.get(3)?,
                    batch: r.get(4)?,
                    trashed_at: Self::optional_time(r.get(5)?),
                })
            })?
            .collect::<std::result::Result<_, _>>()?;
        drop(stmt);

        let mut done = DeletesFinished::default();
        let mut places = UnreachableFolders::default();
        for clip in waiting {
            let due = match batch {
                Some(batch) => clip.batch == batch,
                None => undo_is_over(clip.trashed_at, now),
            };
            if !due {
                continue;
            }
            let hindered = if in_use(&clip.id) {
                Some(CLIP_IS_IN_USE.to_string())
            } else {
                places.location_of(&clip.file).map(|place| place.in_words())
            };
            let reason = match hindered {
                Some(reason) => match self.show_again(&clip.id, Some(&clip.batch)) {
                    Ok(true) => reason,
                    // The user was faster: it is back already.
                    Ok(false) => continue,
                    Err(e) => {
                        tracing::warn!("Could not call off a delete: {e:#}");
                        done.put_off += 1;
                        continue;
                    }
                },
                None => {
                    let mut remove = |file: &Path| remove(file, clip.for_good);
                    match self.take_file_away(&clip.id, &clip.file, By::Batch(&clip.batch), now, &mut remove) {
                        Ok(Taken::Removed { .. } | Taken::GoneAlready) => {
                            done.gone.push(clip.id);
                            continue;
                        }
                        Ok(Taken::Changed) => continue,
                        // A drive that was pulled out a moment ago gives all sorts of errors.
                        Ok(Taken::Kept(e)) => match Self::unreachable_location(&clip.file) {
                            Some(place) => place.in_words(),
                            None => format!("{e:#}"),
                        },
                        Err(e) => {
                            tracing::warn!("Could not finish a delete: {e:#}");
                            done.put_off += 1;
                            continue;
                        }
                    }
                }
            };
            tracing::warn!("Not deleted, {reason}: {}", clip.file.display());
            done.kept.push(KeptClip {
                id: clip.id,
                title: clip.title,
                reason,
            });
        }
        Ok(done)
    }

    /// Puts a clip back into the library whose file was not removed: one that waits in
    /// `batch`, or (`None`) one that is being removed. `false`: it was not in that state.
    fn show_again(&self, id: &str, batch: Option<&str>) -> Result<bool> {
        let rows = self.conn.execute(
            &format!("UPDATE clips SET {} WHERE id = ?1 AND trash_batch IS ?2", Self::SHOW_AGAIN),
            params![id, batch],
        )?;
        Ok(rows > 0)
    }

    /// Removes the file of one clip: one that waits in a batch, or one that is in the
    /// library. An error is one of the catalogue, and the file has not been touched.
    ///
    /// The row says first that the file is gone, and that is on the disk before the file is
    /// touched. Whatever ends LumaClip in between - a crash, a power cut, a drive that is
    /// pulled out - the next look at the files finds one of two things. The file is gone, as
    /// the row says. Or it is there, because it never went or because the user has put it
    /// back, and then so is the clip ([`Self::reconcile_missing_files`]). It never finds a
    /// file that it would remove a second time, and never one that no row names.
    fn take_file_away(
        &self,
        id: &str,
        file: &Path,
        by: By<'_>,
        now: DateTime<Utc>,
        remove: &mut dyn FnMut(&Path) -> Result<bool>,
    ) -> Result<Taken> {
        let _one_at_a_time = one_removal_at_a_time();
        let batch = match by {
            By::Batch(batch) => Some(batch),
            By::TheRule | By::Immediate => None,
        };
        // Two entries can name the same file (a copy of the catalogue was put back after the
        // file had been added again). Then only this entry goes: the file belongs to the
        // other one as well.
        let is_shared: bool = self.conn.query_row(
            &format!(
                "SELECT EXISTS (SELECT 1 FROM clips WHERE file_path = ?1 COLLATE NOCASE AND id <> ?2 AND {})",
                Self::IN_LIBRARY
            ),
            params![file.to_string_lossy(), id],
            |r| r.get(0),
        )?;
        // For the storage rule it says "for good" until it is known where the file went.
        let news = (by == By::TheRule).then_some(true);
        let ours = self.surely_written(|| {
            Ok(self.conn.execute(
                "UPDATE clips SET trashed_at = COALESCE(trashed_at, ?2), missing_since = ?2, trash_batch = NULL, \
                 tidied_for_good = ?4 WHERE id = ?1 AND missing_since IS NULL AND trash_batch IS ?3 \
                 AND (trashed_at IS NULL) = (?3 IS NULL)",
                params![id, now.to_rfc3339(), batch, news],
            )?)
        })?;
        if ours == 0 {
            return Ok(Taken::Changed);
        }
        if is_shared {
            self.forget_clip(id)?;
            return Ok(Taken::GoneAlready);
        }

        let taken = if Self::file_is_gone(file) {
            Taken::GoneAlready
        } else {
            match remove(file) {
                Ok(recycled) => Taken::Removed { recycled },
                Err(e) if Self::file_is_gone(file) => {
                    tracing::warn!("Removed all the same: {} ({e:#})", file.display());
                    Taken::GoneAlready
                }
                Err(e) => {
                    // When even this cannot be written, the next look at the files does it.
                    if let Err(e) = self.show_again(id, None) {
                        tracing::warn!(clip_id = %id, "Its file stays, the clip is hidden for now: {e:#}");
                    }
                    return Ok(Taken::Kept(e));
                }
            }
        };
        // The file is gone: from here on nothing is an error. A picture that stays behind
        // goes when the clip is forgotten.
        if let Err(e) = self.drop_picture(id) {
            tracing::warn!(clip_id = %id, "Could not remove the clip's picture: {e:#}");
        }
        if news.is_some() {
            let for_good = match taken {
                Taken::Removed { recycled } => Some(!recycled),
                _ => None,
            };
            let noted = self
                .conn
                .execute("UPDATE clips SET tidied_for_good = ?2 WHERE id = ?1", params![id, for_good]);
            if let Err(e) = noted {
                tracing::warn!(clip_id = %id, "Could not note where its file went: {e:#}");
            }
        }
        Ok(taken)
    }

    /// Removes a clip's file immediately (no Undo window, no storage-rule TidyReceipt).
    /// Returns `Ok(Some(recycled))` if removed (`true` = Recycle Bin, `false` = deleted for good),
    /// `Ok(None)` if already gone or unchanged, or `Err(e)` if the file could not be removed
    /// (in which case the clip is restored in the Library).
    pub fn delete_clip_immediately(
        &self,
        id: &str,
        now: DateTime<Utc>,
        remove: &mut dyn FnMut(&Path) -> Result<bool>,
    ) -> Result<Option<bool>> {
        let file: Option<String> = self
            .conn
            .query_row(
                &format!("SELECT file_path FROM clips WHERE id = ?1 AND {}", Self::IN_LIBRARY),
                params![id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(file) = file else {
            return Ok(None);
        };
        match self.take_file_away(id, Path::new(&file), By::Immediate, now, remove)? {
            Taken::Removed { recycled } => Ok(Some(recycled)),
            Taken::GoneAlready | Taken::Changed => Ok(None),
            Taken::Kept(e) => Err(e),
        }
    }

    /// What the storage rule has removed since the user last read about it
    /// ([`Self::receipt_was_read`]), however many saves and starts ago that was. A clip that
    /// is in the library again is not in it. `None`: there is nothing to read.
    pub fn unread_receipt(&self) -> Result<Option<TidyReceipt>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, title, game_name, COALESCE(recorded_at, created_at), file_size_bytes, tidied_for_good \
             FROM clips WHERE tidied_for_good IS NOT NULL ORDER BY trashed_at, created_at",
        )?;
        let removed: Vec<TidiedClip> = stmt
            .query_map([], |r| {
                Ok(TidiedClip {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    game_name: r.get(2)?,
                    recorded_at: Self::optional_time(r.get(3)?).unwrap_or_default(),
                    file_size_bytes: r.get::<_, i64>(4)?.max(0) as u64,
                    for_good: r.get(5)?,
                })
            })?
            .collect::<std::result::Result<_, _>>()?;
        Ok((!removed.is_empty()).then(|| TidyReceipt {
            freed_bytes: removed.iter().map(|c| c.file_size_bytes).sum(),
            to_recycle_bin: removed.iter().all(|c| !c.for_good),
            removed,
            ..Default::default()
        }))
    }

    /// The user has read that these clips are gone.
    pub fn receipt_was_read(&self, ids: &[String]) -> Result<()> {
        self.update_each(ids, "UPDATE clips SET tidied_for_good = ?2 WHERE id = ?1", &None::<bool>)
    }

    fn drop_picture(&self, id: &str) -> Result<()> {
        let picture: Option<String> =
            self.conn
                .query_row("SELECT thumbnail_path FROM clips WHERE id = ?1", params![id], |r| r.get(0))?;
        Self::remove_own_thumbnail(picture);
        self.update_thumbnail_path(id, None)
    }

    /// Removes the row of a clip and nothing else: for one that never became a clip, or
    /// whose file someone else has dealt with. What the user deletes goes through
    /// [`Self::begin_delete`].
    pub fn remove_entry(&self, id: &str) -> Result<()> {
        self.conn.execute("DELETE FROM clips WHERE id = ?1", params![id])?;
        Ok(())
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
                    &format!(
                        "SELECT file_path, thumbnail_path FROM clips WHERE id = ?1 AND {}",
                        Self::IN_LIBRARY
                    ),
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

    fn id_and_file(&self, sql: &str) -> Result<Vec<(String, PathBuf)>> {
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, PathBuf::from(r.get::<_, String>(1)?))))?
            .collect::<std::result::Result<_, _>>()?;
        Ok(rows)
    }

    /// Id and video file of every clip in the library: what [`unreachable_clips`] takes.
    pub fn library_files(&self) -> Result<Vec<(String, PathBuf)>> {
        self.id_and_file(&format!("SELECT id, file_path FROM clips WHERE {}", Self::IN_LIBRARY))
    }

    /// Id and video file of every row, also of clips that are hidden: a file that is named
    /// here is not one that LumaClip does not know.
    pub fn clip_files(&self) -> Result<Vec<(String, PathBuf)>> {
        self.id_and_file("SELECT id, file_path FROM clips")
    }

    /// Ids of the clips whose cache folder is still needed: the ones in the library, and
    /// the ones that Undo can bring back.
    pub fn all_clip_ids(&self) -> Result<std::collections::HashSet<String>> {
        let mut stmt =
            self.conn.prepare(&format!("SELECT id FROM clips WHERE {}", Self::WITH_FILE))?;
        let ids = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<std::result::Result<_, _>>()?;
        Ok(ids)
    }

    /// Every clip in the library, as the storage rule sees it.
    pub fn stored_clips(&self) -> Result<Vec<StoredClip>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT id, title, game_name, file_path, file_size_bytes, starred, created_at, recorded_at, \
             taken_back_at FROM clips WHERE {}",
            Self::IN_LIBRARY
        ))?;
        let clips = stmt
            .query_map([], |r| {
                // A clip whose age cannot be told is as good as new: the rule leaves it alone.
                let created_at = Self::optional_time(r.get(6)?).unwrap_or(DateTime::<Utc>::MAX_UTC);
                Ok(StoredClip {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    game_name: r.get(2)?,
                    file_path: PathBuf::from(r.get::<_, String>(3)?),
                    file_size_bytes: r.get::<_, i64>(4)?.max(0) as u64,
                    starred: r.get(5)?,
                    created_at,
                    recorded_at: Self::optional_time(r.get(7)?).unwrap_or(created_at),
                    taken_back_at: Self::optional_time(r.get(8)?),
                })
            })?
            .collect::<std::result::Result<_, _>>()?;
        Ok(clips)
    }

    /// Applies the storage rule: the oldest clips without a star go until the rest fits.
    /// `remove` takes a video file away and says where it went (`true`: the Recycle Bin,
    /// `false`: deleted for good). The library is compared with the files first.
    ///
    /// The rule is about the drive that new clips go to. Clips on other drives, and in a
    /// folder that cannot be reached, are neither counted nor taken: nothing is freed there
    /// for the next clip, and a drive that is plugged in again must not lose its clips.
    ///
    /// Left alone, even when the limit is not met that way: what [`TidyRules::keep`] names,
    /// and everything from the last days (so also the other parts of a recording that was
    /// saved in parts). A clip whose file cannot be removed stays.
    ///
    /// What went is also noted in the catalogue, until somebody has read it
    /// ([`Self::unread_receipt`]).
    pub fn tidy(
        &self,
        rules: &TidyRules<'_>,
        remove: &mut dyn FnMut(&Path) -> Result<bool>,
    ) -> Result<TidyReceipt> {
        let mut receipt = TidyReceipt::default();
        if rules.max_gb == 0 {
            return Ok(receipt);
        }
        let compared = self.reconcile_missing_files(rules.clips_dir)?;
        receipt.missing = compared.missing;
        receipt.came_back = compared.came_back;

        let mut places = UnreachableFolders::default();
        let mut clips = self.stored_clips()?;
        clips.retain(|c| {
            !c.starred && on_same_drive(&c.file_path, rules.clips_dir) && places.is_reachable(&c.file_path)
        });

        let cap_bytes = gigabytes(rules.max_gb);
        let mut used: u64 = clips.iter().map(|c| c.file_size_bytes).sum();
        // Clips that have to stay and are larger than the limit by themselves (a long
        // recording that was just saved) can never be brought under it. Without this, every
        // other clip would go at that very moment, and still the limit would not be met.
        // They count on top of it instead.
        let kept: u64 =
            clips.iter().filter(|c| (rules.keep)(&c.id)).map(|c| c.file_size_bytes).sum();
        let limit = if kept > cap_bytes { cap_bytes.saturating_add(kept) } else { cap_bytes };

        let mut failures = 0;
        for clip in may_go(&clips, rules.now) {
            if used <= limit || failures == RULE_GIVES_UP_AFTER {
                break;
            }
            // Asked again for each one: the ones before it can have taken a while.
            if (rules.keep)(&clip.id) {
                continue;
            }
            let taken = self.take_file_away(&clip.id, &clip.file_path, By::TheRule, rules.now, &mut |file| {
                // And once more now that nobody can get at the clip any longer: it can have
                // been opened or starred since.
                anyhow::ensure!(!(rules.keep)(&clip.id) && !self.is_starred(&clip.id)?, "it is wanted after all");
                remove(file)
            });
            match taken {
                Ok(Taken::Removed { recycled }) => {
                    receipt.freed_bytes += clip.file_size_bytes;
                    receipt.removed.push(TidiedClip {
                        id: clip.id.clone(),
                        title: clip.title.clone(),
                        game_name: clip.game_name.clone(),
                        recorded_at: clip.recorded_at,
                        file_size_bytes: clip.file_size_bytes,
                        for_good: !recycled,
                    });
                }
                // It went some other way: it takes no room any more.
                Ok(Taken::GoneAlready | Taken::Changed) => {}
                Ok(Taken::Kept(e)) | Err(e) => {
                    failures += 1;
                    tracing::warn!("Over the storage limit, but {} stays: {e:#}", clip.file_path.display());
                    continue;
                }
            }
            used = used.saturating_sub(clip.file_size_bytes);
        }
        receipt.to_recycle_bin =
            !receipt.removed.is_empty() && receipt.removed.iter().all(|c| !c.for_good);
        receipt.over_bytes = used.saturating_sub(cap_bytes);
        Ok(receipt)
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

    fn parse_markers_json(clip_id: &str, raw: &str) -> rusqlite::Result<Vec<HighlightMarker>> {
        if raw.trim().is_empty() {
            tracing::warn!(
                clip_id = %clip_id,
                field = "markers_json",
                "Empty legacy JSON column in clips table; using empty list"
            );
            return Ok(Vec::new());
        }
        let values: Vec<serde_json::Value> = serde_json::from_str(raw).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(19, rusqlite::types::Type::Text, Box::new(e))
        })?;
        let mut markers = Vec::with_capacity(values.len());
        for value in values {
            match serde_json::from_value::<HighlightMarker>(value) {
                Ok(marker) => markers.push(marker),
                Err(e) => {
                    tracing::warn!(clip_id = %clip_id, "Skipping unrecognized marker entry: {e}");
                }
            }
        }
        Ok(markers)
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

    pub(crate) fn optional_time(raw: Option<String>) -> Option<DateTime<Utc>> {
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
            markers: Self::parse_markers_json(&id, &markers_json)?,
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

    /// Gives the clips of a program the name that its game has now, the hidden ones too. A
    /// title that LumaClip made up goes along ([`is_automatic_title`]); a name that the user
    /// gave stays. Says how many clips there were.
    ///
    /// For the clips of earlier versions, which called a game what its window was called. A
    /// name that a game with this program has been played under since ([`PlaySession`]) is
    /// left alone: it is another game whose program has the same name, and the two would
    /// take each other's clips in turns.
    pub fn name_older_clips(&self, game_exe: &str, game_name: &str) -> Result<usize> {
        // What a title says after the game's name, without the "(Trim)" of an edit.
        const REST: &str = "rtrim(replace(substr(title, length(game_name) + 1), '(Trim)', ''))";
        let sql = format!(
            "UPDATE clips SET
                 title = CASE WHEN substr(title, 1, length(game_name)) = game_name
                         AND ({REST} = '' OR {REST}
                             GLOB ' — [A-Z][a-z][a-z] [0-9][0-9] [0-9][0-9]:[0-9][0-9]')
                     THEN ?2 || substr(title, length(game_name) + 1)
                     ELSE title END,
                 game_name = ?2
             WHERE game_exe = ?1 COLLATE NOCASE AND game_name <> ?2
               AND game_name NOT IN
                   (SELECT game_name FROM play_sessions WHERE game_exe = ?1 COLLATE NOCASE)"
        );
        Ok(self.conn.execute(&sql, params![game_exe, game_name])?)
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

    /// A folder of its own for one test, with a "clips" folder in it and a "bin" that stands
    /// for the Recycle Bin. It goes when the test ends, however it ends.
    struct TestDir(PathBuf);

    impl TestDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("lumaclip_{name}_{}", Uuid::new_v4()));
            std::fs::create_dir_all(dir.join("clips")).unwrap();
            std::fs::create_dir_all(dir.join("bin")).unwrap();
            Self(dir)
        }

        fn catalog(&self) -> ClipCatalog {
            ClipCatalog::open(&self.0.join("clips.db")).unwrap()
        }

        fn clips(&self) -> PathBuf {
            self.0.join("clips")
        }

        fn file(&self, id: &str) -> PathBuf {
            self.clips().join(format!("{id}.mp4"))
        }

        fn in_bin(&self, id: &str) -> PathBuf {
            self.0.join("bin").join(format!("{id}.mp4"))
        }

        fn picture(&self, id: &str) -> PathBuf {
            self.0.join(format!("{id}.webp"))
        }

        /// A clip that was made `days` ago, with a file and a picture.
        fn clip(&self, id: &str, days: i64, bytes: u64) -> ClipRecord {
            std::fs::write(self.file(id), b"video").unwrap();
            std::fs::write(self.picture(id), b"picture").unwrap();
            ClipRecord {
                created_at: Utc::now() - ChronoDuration::days(days),
                file_size_bytes: bytes,
                thumbnail_path: Some(self.picture(id)),
                ..make_test_clip(id, id, "Game", self.file(id))
            }
        }

        fn add_clip(&self, db: &ClipCatalog, id: &str, days: i64, bytes: u64) {
            db.insert_clip(&self.clip(id, days, bytes)).unwrap();
        }

        /// Moves a file to the "Recycle Bin".
        fn recycle(&self, file: &Path) -> Result<bool> {
            std::fs::rename(file, self.0.join("bin").join(file.file_name().unwrap()))?;
            Ok(true)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const GB: u64 = 1024 * 1024 * 1024;

    /// The ids of the clips in the library, in the order of the alphabet.
    fn listed(db: &ClipCatalog) -> Vec<String> {
        let mut ids: Vec<String> =
            db.list_clips(&ClipQuery::default()).unwrap().into_iter().map(|c| c.id).collect();
        ids.sort();
        ids
    }

    /// The storage rule as it is after a save that made no clip of `ids`.
    fn rules<'a>(dir: &'a Path, max_gb: u32, keep: &'a dyn Fn(&str) -> bool) -> TidyRules<'a> {
        TidyRules { max_gb, keep, clips_dir: dir, now: Utc::now() }
    }

    /// Takes a catalogue back to what version 3 of the schema was.
    const UNDO_VERSION_4: &str = "
        ALTER TABLE screenshots DROP COLUMN crop_json;
        ALTER TABLE screenshots DROP COLUMN trashed_at;
        ALTER TABLE screenshots DROP COLUMN trash_for_good;
        ALTER TABLE clips DROP COLUMN recorded_at;
        ALTER TABLE clips DROP COLUMN origin;
        ALTER TABLE clips DROP COLUMN source_id;
        ALTER TABLE clips DROP COLUMN moment_ms;
        ALTER TABLE clips DROP COLUMN reviewed_at;
        ALTER TABLE clips DROP COLUMN edit_json;
        ALTER TABLE clips DROP COLUMN sdr_white_nits;
        ALTER TABLE clips DROP COLUMN missing_since;
        ALTER TABLE clips DROP COLUMN trashed_at;
        ALTER TABLE clips DROP COLUMN trash_batch;
        ALTER TABLE clips DROP COLUMN trash_for_good;
        ALTER TABLE clips DROP COLUMN tidied_for_good;
        ALTER TABLE clips DROP COLUMN taken_back_at;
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
        let mut loud = replay.clone();
        loud.markers.push(HighlightMarker {
            id: "loud".into(),
            timestamp_ms: 50_000,
            kind: MarkerKind::AutoAudioSpike,
            label: None,
        });
        assert_eq!(loud.moment(), 42_500, "a loud place that nobody marked is no pin");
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
    fn a_recording_larger_than_the_limit_does_not_push_out_everything_else() {
        let dir = TestDir::new("huge");
        let db = dir.catalog();
        // One long recording, saved a moment ago in two parts that are over the limit together.
        let tenth = GB / 10;
        dir.add_clip(&db, "part1", 0, 9 * tenth);
        dir.add_clip(&db, "part2", 0, 9 * tenth);
        dir.add_clip(&db, "old", 30, 6 * tenth);
        let keep = |id: &str| id.starts_with("part");
        let mut remove = |file: &Path| dir.recycle(file);

        // They count on top of the limit, so the rest still fits.
        let receipt = db.tidy(&rules(&dir.clips(), 1, &keep), &mut remove).unwrap();
        assert!(receipt.removed.is_empty(), "nothing has to go for clips that can never fit");
        assert_eq!(receipt.over_bytes, 24 * tenth - GB, "and it is said that the limit is passed");

        // The rest is still held to the limit: the oldest goes.
        dir.add_clip(&db, "older", 40, 6 * tenth);
        let receipt = db.tidy(&rules(&dir.clips(), 1, &keep), &mut remove).unwrap();
        assert_eq!(receipt.removed.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["older"]);
        assert_eq!(listed(&db), ["old", "part1", "part2"]);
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
        // Looked at again at the next start: only what was missing or could not be probed,
        // and of those not a clip that is hidden (it has its turn when it is back).
        let mut left: Vec<String> = db
            .clips_missing_exact_codec()
            .unwrap()
            .into_iter()
            .map(|(id, _, _)| id)
            .collect();
        left.sort();
        assert_eq!(left, ["busy", "gone"]);
        db.reconcile_missing_files(&dir).unwrap();
        assert_eq!(db.clips_missing_exact_codec().unwrap().len(), 1);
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

        db.begin_delete("batch", &[("bad".into(), true)], Utc::now()).unwrap();
        let done = db
            .finish_deletes(Some("batch"), Utc::now(), &|_| false, &mut |file, _| {
                std::fs::remove_file(file)?;
                Ok(false)
            })
            .unwrap();
        assert_eq!(done.gone, ["bad"]);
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
        // File deleted by the user inside a folder that still exists -> clip hidden.
        db.insert_clip(&make_test_clip("gone", "Gone", "Game", clips.join("gone.mp4")))
            .unwrap();
        // Folder itself missing (renamed, junction target offline) -> clip stays.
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

        assert_eq!(db.reconcile_missing_files(&clips).unwrap().missing, 1);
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
    fn the_storage_rule_neither_takes_nor_counts_clips_it_cannot_reach() {
        let dir = TestDir::new("rule_away");
        let db = dir.catalog();
        // The oldest clips are on a card that was pulled out: 3 GB the rule can do nothing about.
        for id in ["card1", "card2", "card3"] {
            let mut clip = make_test_clip(id, id, "Game", dir.0.join("card").join(format!("{id}.mp4")));
            clip.created_at = Utc::now() - ChronoDuration::days(300);
            clip.file_size_bytes = GB;
            db.insert_clip(&clip).unwrap();
        }
        // Two clips that are here: well under the limit on their own.
        dir.add_clip(&db, "here1", 30, GB * 3 / 10);
        dir.add_clip(&db, "here2", 29, GB * 3 / 10);

        let nothing = |_: &str| false;
        let mut remove = |file: &Path| dir.recycle(file);
        let receipt = db.tidy(&rules(&dir.clips(), 1, &nothing), &mut remove).unwrap();
        assert_eq!(receipt, TidyReceipt::default(), "nothing reachable is over the limit");
        assert_eq!(listed(&db).len(), 5);

        // Over the limit with the clips that are here: the oldest of those goes.
        dir.add_clip(&db, "big", 1, GB * 6 / 10);
        let receipt = db.tidy(&rules(&dir.clips(), 1, &nothing), &mut remove).unwrap();
        assert_eq!(receipt.removed.len(), 1);
        assert_eq!(listed(&db), ["big", "card1", "card2", "card3", "here2"]);
        assert!(!dir.file("here1").exists());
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
    fn stitch_join_marker_round_trips_and_does_not_override_moment() {
        let db = ClipCatalog::open_in_memory().unwrap();
        let mut clip = make_test_clip("sj1", "Stitched", "Game", PathBuf::from("C:\\sj1.mp4"));
        clip.origin = ClipOrigin::Edit;
        clip.duration_ms = 90_000;
        clip.moment_ms = None;
        clip.markers = vec![
            HighlightMarker {
                id: "pin-1".into(),
                timestamp_ms: 12_000,
                kind: MarkerKind::ManualPin,
                label: Some("Goal".into()),
            },
            HighlightMarker {
                id: "join-1".into(),
                timestamp_ms: 60_000,
                kind: MarkerKind::StitchJoin,
                label: Some("Clip 2".into()),
            },
        ];
        db.insert_clip(&clip).unwrap();

        let fetched = db.get_clip("sj1").unwrap().unwrap();
        assert_eq!(fetched.markers.len(), 2);
        assert_eq!(fetched.markers[1].kind, MarkerKind::StitchJoin);
        assert_eq!(fetched.markers[1].timestamp_ms, 60_000);
        assert_eq!(fetched.markers[1].label.as_deref(), Some("Clip 2"));
        assert_eq!(
            serde_json::to_string(&MarkerKind::StitchJoin).unwrap(),
            "\"stitch_join\""
        );
        // ManualPin wins over later StitchJoin.
        assert_eq!(fetched.moment(), 12_000);

        // With only StitchJoin markers, Edit falls back to the midpoint instead of the join.
        let mut join_only = clip;
        join_only.id = "sj2".into();
        join_only.file_path = PathBuf::from("C:\\sj2.mp4");
        join_only.markers.remove(0);
        db.insert_clip(&join_only).unwrap();
        assert_eq!(db.get_clip("sj2").unwrap().unwrap().moment(), 45_000);
    }

    #[test]
    fn parse_markers_json_skips_unknown_future_kind_and_rejects_corrupt_json() {
        let db = ClipCatalog::open_in_memory().unwrap();
        let clip = make_test_clip("pm1", "Future", "Game", PathBuf::from("C:\\pm1.mp4"));
        db.insert_clip(&clip).unwrap();

        db.conn
            .execute(
                "UPDATE clips SET markers_json = ?1 WHERE id = 'pm1'",
                params![r#"[
                    {"id":"m-ok","timestamp_ms":1000,"kind":"manual_pin","label":"Keep"},
                    {"id":"m-future","timestamp_ms":2000,"kind":"some_future_kind","label":"Skip"},
                    {"id":"m-join","timestamp_ms":3000,"kind":"stitch_join","label":"Join"}
                ]"#],
            )
            .unwrap();
        let fetched = db.get_clip("pm1").unwrap().unwrap();
        let ids: Vec<&str> = fetched.markers.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["m-ok", "m-join"]);

        // Empty legacy JSON still resolves cleanly to an empty list.
        db.conn
            .execute("UPDATE clips SET markers_json = '   ' WHERE id = 'pm1'", [])
            .unwrap();
        assert!(db.get_clip("pm1").unwrap().unwrap().markers.is_empty());

        // Malformed JSON and non-array JSON are still errors.
        for bad in ["{corrupt", r#"{"kind":"manual_pin"}"#] {
            db.conn
                .execute("UPDATE clips SET markers_json = ?1 WHERE id = 'pm1'", params![bad])
                .unwrap();
            assert!(db.get_clip("pm1").is_err(), "expected error for {bad}");
        }
    }

    #[test]
    fn delete_clip_immediately_removes_without_receipt_and_restores_on_failure() {
        let dir = TestDir::new("del_immediate");
        let db = dir.catalog();
        dir.add_clip(&db, "fail", 1, 1000);
        dir.add_clip(&db, "ok", 1, 1000);
        let now = Utc::now();

        // Removal failure returns Err and restores the clip in the Library without a receipt.
        let err = db
            .delete_clip_immediately("fail", now, &mut |_| anyhow::bail!("file locked"))
            .unwrap_err();
        assert!(err.to_string().contains("file locked"));
        assert!(db.get_clip("fail").unwrap().is_some());
        assert!(dir.file("fail").exists());
        assert!(db.unread_receipt().unwrap().is_none());

        // Successful removal moves the file, removes the row from the Library, and leaves no receipt.
        let recycled = db
            .delete_clip_immediately("ok", now, &mut |path| dir.recycle(path))
            .unwrap();
        assert_eq!(recycled, Some(true));
        assert!(db.get_clip("ok").unwrap().is_none());
        assert!(!dir.file("ok").exists());
        assert!(dir.in_bin("ok").exists());
        assert!(db.unread_receipt().unwrap().is_none());

        // Removing again or removing an unknown id returns Ok(None).
        assert_eq!(
            db.delete_clip_immediately("ok", now, &mut |path| dir.recycle(path))
                .unwrap(),
            None
        );
        assert_eq!(
            db.delete_clip_immediately("missing", now, &mut |path| dir.recycle(path))
                .unwrap(),
            None
        );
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
    fn reconcile_hides_what_was_deleted_and_guards_unmounted_volumes() {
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

        let done = db.reconcile_missing_files(&dir).unwrap();
        assert_eq!(done, Reconciled { missing: 1, ..Default::default() });
        assert!(db.get_clip("keep1").unwrap().is_some());
        assert!(db.get_clip("gone1").unwrap().is_none());
        assert!(db.get_clip("unmounted1").unwrap().is_some());
        assert!(existing_thumb.exists());
        assert!(orphaned_thumb.exists(), "kept for the day the file comes back");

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
        assert!(!db.reconcile_missing_files_asking(&dir, Utc::now(), &mut ask).unwrap().changed_the_library());
        assert_eq!(asked, 2, "thirty clips in two folders: two questions");

        // A file that is gone gets its folder asked once more (the drive may have gone
        // with it), and only that file's clip is hidden.
        std::fs::remove_file(a.join("clip3.mp4")).unwrap();
        let mut asked = 0usize;
        let mut ask = |p: &Path| {
            asked += 1;
            ClipCatalog::is_clip_folder_available(p)
        };
        assert_eq!(db.reconcile_missing_files_asking(&dir, Utc::now(), &mut ask).unwrap().missing, 1);
        assert_eq!(asked, 3);
        assert!(db.get_clip("c3").unwrap().is_none());
        assert!(db.get_clip("c4").unwrap().is_some());

        // It is hidden for weeks, and no longer costs a question of its own.
        let mut asked = 0usize;
        let mut ask = |p: &Path| {
            asked += 1;
            ClipCatalog::is_clip_folder_available(p)
        };
        assert!(!db.reconcile_missing_files_asking(&dir, Utc::now(), &mut ask).unwrap().changed_the_library());
        assert_eq!(asked, 2);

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
        assert!(!db.reconcile_missing_files_asking(&dir, Utc::now(), &mut away).unwrap().changed_the_library());
        assert_eq!(asked, 1);
        assert_eq!(db.list_clips(&ClipQuery::default()).unwrap().len(), 12);

        // A drive that goes away between the two questions: reachable at first, gone when
        // asked again after the file was missed. Nothing may be hidden.
        let mut asked = 0usize;
        let mut going = |_: &Path| {
            asked += 1;
            asked == 1
        };
        assert!(!db.reconcile_missing_files_asking(&dir, Utc::now(), &mut going).unwrap().changed_the_library());
        assert_eq!(asked, 13, "once for the folder, then once more per missed file");
        assert_eq!(db.list_clips(&ClipQuery::default()).unwrap().len(), 12);

        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The catalogue as LumaClip finds it at the next start when it ended at this moment.
    fn after_a_crash(dir: &TestDir) -> ClipCatalog {
        let copy = dir.0.join(format!("crash-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&copy).unwrap();
        for name in ["clips.db", "clips.db-wal"] {
            if dir.0.join(name).exists() {
                std::fs::copy(dir.0.join(name), copy.join(name)).unwrap();
            }
        }
        ClipCatalog::open(&copy.join("clips.db")).unwrap()
    }

    /// What LumaClip does a little after a start, `minutes` from now.
    fn next_start(
        db: &ClipCatalog,
        dir: &TestDir,
        minutes: i64,
        remove: &mut dyn FnMut(&Path, bool) -> Result<bool>,
    ) -> DeletesFinished {
        let now = Utc::now() + ChronoDuration::minutes(minutes);
        let done = db.finish_deletes(None, now, &|_| false, remove).unwrap();
        db.reconcile_missing_files_asking(&dir.clips(), now, &mut ClipCatalog::is_clip_folder_available)
            .unwrap();
        done
    }

    /// Where LumaClip can end in the middle of a delete.
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Cut {
        WhileUndoIsOffered,
        BeforeTheFileGoes,
        AfterTheFileWent,
        AfterTheLastWrite,
    }

    /// Crash, power cut (which can also lose the last thing that was done to the file) and a
    /// drive that is away at the next start, at every step of a delete by the user and by the
    /// storage rule.
    #[test]
    fn a_delete_that_is_cut_off_anywhere_leaves_the_clip_where_its_file_is() {
        use Cut::*;
        let mut cases = Vec::new();
        for cut in [WhileUndoIsOffered, BeforeTheFileGoes, AfterTheFileWent, AfterTheLastWrite] {
            for by_the_rule in [false, true] {
                for file_stayed in [false, true] {
                    for drive_is_away in [false, true] {
                        cases.push((cut, by_the_rule, file_stayed, drive_is_away));
                    }
                }
            }
        }
        // The storage rule offers no Undo of its own.
        cases.retain(|&(cut, by_the_rule, ..)| !(by_the_rule && cut == WhileUndoIsOffered));

        for case @ (cut, by_the_rule, file_stayed, drive_is_away) in cases {
            let dir = TestDir::new("cut_off");
            let db = dir.catalog();
            let clip = ClipRecord {
                title: "Ace with the pistol".into(),
                starred: !by_the_rule,
                moment_ms: Some(12_000),
                ..dir.clip("ace", 30, 2 * GB)
            };
            db.insert_clip(&clip).unwrap();

            let mut left = None;
            let mut remove = |file: &Path| {
                if cut == BeforeTheFileGoes {
                    left = Some(after_a_crash(&dir));
                }
                dir.recycle(file)?;
                if cut == AfterTheFileWent {
                    left = Some(after_a_crash(&dir));
                }
                Ok(true)
            };
            if by_the_rule {
                let receipt = db.tidy(&rules(&dir.clips(), 1, &|_| false), &mut remove).unwrap();
                assert_eq!(receipt.removed.len(), 1, "{case:?}");
            } else {
                db.begin_delete("batch", &[("ace".into(), false)], Utc::now()).unwrap();
                if cut != WhileUndoIsOffered {
                    let mut remove = |file: &Path, _| remove(file);
                    db.finish_deletes(Some("batch"), Utc::now(), &|_| false, &mut remove).unwrap();
                }
            }
            let db = left.unwrap_or_else(|| after_a_crash(&dir));
            let (from, to) = match file_stayed {
                true => (dir.in_bin("ace"), dir.file("ace")),
                false => (dir.file("ace"), dir.in_bin("ace")),
            };
            if from.exists() {
                std::fs::rename(from, to).unwrap();
            }

            // With the drive away nothing is concluded and nothing is touched.
            if drive_is_away {
                let away = dir.0.join("away");
                std::fs::rename(dir.clips(), &away).unwrap();
                next_start(&db, &dir, 1, &mut |file, _| panic!("{case:?}: {}", file.display()));
                assert_eq!(db.clip_files().unwrap().len(), 1, "{case:?}");
                std::fs::rename(&away, dir.clips()).unwrap();
            }
            next_start(&db, &dir, 2, &mut |file, _| dir.recycle(file));

            // A delete that the user asked for is completed, unless its drive was away then.
            // One that had begun is not begun again: the file may be one that came back.
            let completed = cut == WhileUndoIsOffered && !drive_is_away;
            assert_eq!(dir.file("ace").exists(), file_stayed && !completed, "{case:?}");
            assert_eq!(!listed(&db).is_empty(), dir.file("ace").exists(), "{case:?}");

            // The user puts the file back in Explorer: the clip is there again as it was, and
            // neither the old delete nor the storage rule takes it a second time.
            let put_back = !dir.file("ace").exists();
            if put_back {
                std::fs::rename(dir.in_bin("ace"), dir.file("ace")).unwrap();
            }
            next_start(&db, &dir, 3, &mut |file, _| panic!("{case:?}: {}", file.display()));
            let back = db.get_clip("ace").unwrap().unwrap_or_else(|| panic!("{case:?}"));
            assert_eq!(
                (back.title, back.starred, back.moment_ms, back.markers.len()),
                (clip.title, clip.starred, clip.moment_ms, clip.markers.len()),
                "{case:?}"
            );
            if put_back {
                db.set_starred(&["ace".into()], false).unwrap();
                let receipt = db
                    .tidy(&rules(&dir.clips(), 1, &|_| false), &mut |file| panic!("{case:?}: {}", file.display()))
                    .unwrap();
                assert_eq!(receipt.over_bytes, GB, "{case:?}: over the limit, and it stays");
            }
        }
    }

    #[test]
    fn a_batch_says_of_every_clip_what_became_of_it() {
        let dir = TestDir::new("batch");
        let db = dir.catalog();
        for id in ["ordinary", "no-bin", "in-use", "locked", "deleted-by-hand"] {
            dir.add_clip(&db, id, 1, GB);
        }
        let away = dir.0.join("card").join("away.mp4");
        db.insert_clip(&make_test_clip("away", "Away", "Game", away.clone())).unwrap();
        let batch: Vec<(String, bool)> =
            listed(&db).into_iter().map(|id| (id.clone(), id == "no-bin")).collect();
        assert!(db.files_for_the_bin().unwrap().is_empty());
        let asked_for = db.begin_delete("batch", &batch, Utc::now()).unwrap();
        assert_eq!((asked_for.taken_out.len(), asked_for.undo_count, asked_for.for_good_count), (6, 6, 1));
        let promised = db.files_for_the_bin().unwrap();
        assert!(promised.len() == 5 && !promised.contains(&dir.file("no-bin")), "{promised:?}");
        assert!(listed(&db).is_empty(), "out of the Library at once");
        assert!(dir.file("ordinary").exists() && dir.picture("ordinary").exists(), "the files stay for now");
        assert_eq!(db.begin_delete("again", &batch, Utc::now()).unwrap(), DeleteBegun::default());
        std::fs::remove_file(dir.file("deleted-by-hand")).unwrap();

        let mut told_for_good = Vec::new();
        let mut remove = |file: &Path, for_good: bool| {
            anyhow::ensure!(file != dir.file("locked"), "another program has the file open");
            if for_good {
                told_for_good.push(file.to_path_buf());
            }
            dir.recycle(file)
        };
        let mut done =
            db.finish_deletes(Some("batch"), Utc::now(), &|id| id == "in-use", &mut remove).unwrap();
        done.gone.sort();
        assert_eq!(done.gone, ["deleted-by-hand", "no-bin", "ordinary"]);
        assert_eq!(told_for_good, [dir.file("no-bin")], "only where the user was told so");
        let mut kept: Vec<_> = done.kept.iter().map(|k| (k.id.as_str(), k.reason.as_str())).collect();
        kept.sort();
        let card = format!("its folder was not found: {}", away.parent().unwrap().display());
        assert_eq!(
            kept,
            [("away", card.as_str()), ("in-use", CLIP_IS_IN_USE), ("locked", "another program has the file open")]
        );
        assert_eq!(listed(&db), ["away", "in-use", "locked"], "what was not deleted is in the Library again");

        // The picture goes with the file, and stays with it.
        assert!(!dir.picture("ordinary").exists() && dir.picture("locked").exists());
        // It is over: neither Undo nor another start changes anything.
        assert!(db.undo_delete("batch", Utc::now()).unwrap().is_empty());
        let done = next_start(&db, &dir, 1, &mut |file, _| panic!("{}", file.display()));
        assert_eq!(done, DeletesFinished::default());
        assert_eq!(listed(&db).len(), 3);
    }

    #[test]
    fn a_whole_drive_that_is_away_is_named_when_a_delete_is_called_off() {
        let Some(letter) = unused_drive_letter() else { return };
        let db = ClipCatalog::open_in_memory().unwrap();
        let file = PathBuf::from(format!("{letter}:\\LumaClip\\Clips\\a.mp4"));
        db.insert_clip(&make_test_clip("a", "Ace", "Game", file)).unwrap();
        db.begin_delete("batch", &[("a".into(), false)], Utc::now()).unwrap();
        let done = db
            .finish_deletes(Some("batch"), Utc::now(), &|_| false, &mut |file, _| panic!("{}", file.display()))
            .unwrap();
        assert_eq!(done.kept[0].title, "Ace");
        assert_eq!(done.kept[0].reason, format!("{letter}:\\ is not connected"));
        assert_eq!(listed(&db), ["a"]);
    }

    #[test]
    fn a_drive_that_is_pulled_out_while_its_file_is_moved_keeps_the_clip() {
        let dir = TestDir::new("pulled_out");
        let db = dir.catalog();
        dir.add_clip(&db, "a", 30, 2 * GB);
        let away = dir.0.join("away");
        let mut pull_out = |_: &Path| {
            std::fs::rename(dir.clips(), &away).unwrap();
            anyhow::bail!("the device is not ready")
        };
        let receipt = db.tidy(&rules(&dir.clips(), 1, &|_| false), &mut pull_out).unwrap();
        assert!(receipt.removed.is_empty());
        assert_eq!(listed(&db), ["a"], "by the storage rule");
        std::fs::rename(&away, dir.clips()).unwrap();

        db.begin_delete("batch", &[("a".into(), false)], Utc::now()).unwrap();
        let mut pull_out = |file: &Path, _| pull_out(file);
        let done = db.finish_deletes(Some("batch"), Utc::now(), &|_| false, &mut pull_out).unwrap();
        assert_eq!(listed(&db), ["a"], "by the user");
        let reason = &done.kept[0].reason;
        assert!(reason.starts_with("its folder was not found"), "the reason that helps: {reason}");
    }

    #[test]
    fn undo_works_as_long_as_the_file_is_where_it_was() {
        let dir = TestDir::new("undo");
        let db = dir.catalog();
        for id in ["a", "b", "c"] {
            dir.add_clip(&db, id, 1, GB);
        }
        let all: Vec<(String, bool)> = ["a", "b", "c"].map(|id| (id.to_string(), false)).to_vec();

        // Long after the ten seconds, and also after a restart.
        db.begin_delete("one", &all, Utc::now() - ChronoDuration::hours(2)).unwrap();
        assert!(db.undo_delete("another", Utc::now()).unwrap().is_empty());
        assert_eq!(dir.catalog().undo_delete("one", Utc::now()).unwrap().len(), 3);
        assert_eq!(listed(&db), ["a", "b", "c"]);
        let done = next_start(&db, &dir, 1, &mut |file, _| panic!("{}", file.display()));
        assert_eq!(done, DeletesFinished::default(), "it was taken back for good");

        // In the middle of the batch: the first is on its way, the others are back.
        db.begin_delete("two", &all, Utc::now()).unwrap();
        let window = dir.catalog();
        let mut undone = Vec::new();
        let done = db
            .finish_deletes(Some("two"), Utc::now(), &|_| false, &mut |file, _| {
                undone = window.undo_delete("two", Utc::now()).unwrap();
                dir.recycle(file)
            })
            .unwrap();
        assert_eq!((done.gone.len(), done.kept.len(), undone.len()), (1, 0, 2));
        undone.sort();
        assert_eq!(listed(&db), undone);
        assert!(undone.iter().all(|id| dir.file(id).exists()));
    }

    #[test]
    fn a_delete_waits_as_long_as_the_one_that_came_after_it() {
        let dir = TestDir::new("together");
        let db = dir.catalog();
        let begun = Utc::now();
        let at = |secs: i64| begun + ChronoDuration::seconds(secs);
        let delete = |id: &str, for_good: bool, secs: i64| {
            dir.add_clip(&db, id, 1, GB);
            db.begin_delete(id, &[(id.into(), for_good)], at(secs)).unwrap()
        };
        delete("yesterday", false, -86_400);
        delete("first", true, 0);
        let second = delete("second", false, 8);
        assert_eq!((second.taken_out.len(), second.undo_count, second.for_good_count), (1, 2, 1));

        // Twelve seconds after the first: whoever was to finish it has nothing to do, and a
        // new start of LumaClip finishes only what was over before.
        let mut nothing = |file: &Path, _: bool| -> Result<bool> { panic!("{}", file.display()) };
        let done = db.finish_deletes(Some("first"), at(12), &|_| false, &mut nothing).unwrap();
        assert_eq!(done, DeletesFinished::default());
        let done = db.finish_deletes(None, at(12), &|_| false, &mut |file, _| dir.recycle(file)).unwrap();
        assert_eq!(done.gone, ["yesterday"]);
        let mut back = db.undo_delete("second", at(17)).unwrap();
        back.sort();
        assert_eq!(back, ["first", "second"], "all that the notice named");

        // Without Undo each goes the way the user was told.
        delete("third", true, 20);
        delete("fourth", false, 28);
        // One that takes nothing out has no Undo of its own and changes nothing.
        assert_eq!(db.begin_delete("none", &[("unknown".into(), false)], at(29)).unwrap(), DeleteBegun::default());
        let mut told = Vec::new();
        db.finish_deletes(Some("fourth"), at(40), &|_| false, &mut |file, for_good| {
            told.push((file.to_path_buf(), for_good));
            dir.recycle(file)
        })
        .unwrap();
        told.sort();
        assert_eq!(told, [(dir.file("fourth"), false), (dir.file("third"), true)]);
    }

    /// Undo and the end of the ten seconds at the same moment, many times: every clip goes
    /// one way or the other, and the file with it.
    #[test]
    fn undo_and_the_recycle_bin_never_both_get_the_same_clip() {
        let dir = TestDir::new("race");
        let db = dir.catalog();
        let ids = ["a", "b", "c", "d"];
        for id in ids {
            dir.add_clip(&db, id, 1, GB);
        }
        let all: Vec<(String, bool)> = ids.map(|id| (id.to_string(), false)).to_vec();
        for round in 0..24u64 {
            db.begin_delete("batch", &all, Utc::now()).unwrap();
            let mover = dir.catalog();
            let start = std::sync::Barrier::new(2);
            let (done, back) = std::thread::scope(|threads| {
                let (dir, start) = (&dir, &start);
                let mover = threads.spawn(move || {
                    start.wait();
                    mover
                        .finish_deletes(Some("batch"), Utc::now(), &|_| false, &mut |file, _| dir.recycle(file))
                        .unwrap()
                });
                start.wait();
                std::thread::sleep(Duration::from_millis(round));
                let back = db.undo_delete("batch", Utc::now()).unwrap();
                (mover.join().unwrap(), back)
            });
            let mut every: Vec<String> = [done.gone.clone(), back.clone()].concat();
            every.sort();
            assert_eq!(every, ids, "round {round}");
            assert!(done.gone.iter().all(|id| dir.in_bin(id).exists()), "round {round}");
            assert!(back.iter().all(|id| dir.file(id).exists()), "round {round}");
            assert_eq!(listed(&db).len(), back.len(), "round {round}");

            for id in &done.gone {
                std::fs::rename(dir.in_bin(id), dir.file(id)).unwrap();
            }
            let found = db.reconcile_missing_files(&dir.clips()).unwrap();
            assert_eq!(found.came_back.len(), done.gone.len(), "round {round}");
        }
    }

    #[test]
    fn only_deletes_whose_undo_time_is_over_are_finished_at_the_next_start() {
        let dir = TestDir::new("due");
        let db = dir.catalog();
        let now = Utc::now();
        // Seconds since the delete. The last one: the clock was set back since.
        for (id, ago) in [("just-now", 3), ("over", 11), ("yesterday", 86_400), ("clock", -3_600)] {
            dir.add_clip(&db, id, 1, GB);
            db.begin_delete(id, &[(id.into(), false)], now - ChronoDuration::seconds(ago)).unwrap();
        }
        let mut done = db.finish_deletes(None, now, &|_| false, &mut |file, _| dir.recycle(file)).unwrap();
        done.gone.sort();
        assert_eq!(done.gone, ["clock", "over", "yesterday"]);
        assert_eq!(db.undo_delete("just-now", now).unwrap(), ["just-now"]);
    }

    /// The files are looked at after every save, also while a file is on its way.
    #[test]
    fn a_file_on_its_way_to_the_bin_is_not_taken_for_one_that_came_back() {
        let dir = TestDir::new("on_its_way");
        let db = dir.catalog();
        dir.add_clip(&db, "a", 1, GB);
        db.begin_delete("batch", &[("a".into(), false)], Utc::now()).unwrap();
        std::thread::scope(|threads| {
            let mut look = None;
            db.finish_deletes(Some("batch"), Utc::now(), &|_| false, &mut |file, _| {
                let other = dir.catalog();
                let clips = dir.clips();
                look = Some(threads.spawn(move || other.reconcile_missing_files(&clips).unwrap()));
                std::thread::sleep(Duration::from_millis(150));
                dir.recycle(file)
            })
            .unwrap();
            assert_eq!(look.unwrap().join().unwrap(), Reconciled::default());
        });
        assert!(listed(&db).is_empty());
    }

    #[test]
    fn a_catalogue_that_was_put_back_from_a_copy_does_not_carry_out_old_deletes() {
        let dir = TestDir::new("copy");
        let db = dir.catalog();
        dir.add_clip(&db, "a", 1, GB);
        db.begin_delete("batch", &[("a".into(), false)], Utc::now()).unwrap();
        let copy = after_a_crash(&dir);
        assert_eq!(db.undo_delete("batch", Utc::now()).unwrap(), ["a"]);

        copy.settle_after_copy(Utc::now()).unwrap();
        next_start(&copy, &dir, 60 * 24, &mut |file, _| panic!("{}", file.display()));
        assert_eq!(listed(&copy), ["a"]);
    }

    #[test]
    fn a_file_that_two_entries_name_is_not_removed_with_one_of_them() {
        let dir = TestDir::new("shared");
        let db = dir.catalog();
        dir.add_clip(&db, "first", 1, GB);
        let mut second = dir.clip("first", 1, GB);
        second.id = "second".into();
        second.thumbnail_path = None;
        db.insert_clip(&second).unwrap();

        db.begin_delete("one", &[("second".into(), false)], Utc::now()).unwrap();
        let done = db
            .finish_deletes(Some("one"), Utc::now(), &|_| false, &mut |file, _| panic!("{}", file.display()))
            .unwrap();
        assert_eq!(done.gone, ["second"]);
        assert_eq!(listed(&db), ["first"]);
        assert_eq!(db.clip_files().unwrap().len(), 1, "or it would come back with the file");

        // The last one takes the file with it.
        db.begin_delete("two", &[("first".into(), false)], Utc::now()).unwrap();
        db.finish_deletes(Some("two"), Utc::now(), &|_| false, &mut |file, _| dir.recycle(file)).unwrap();
        assert!(dir.in_bin("first").exists());
    }

    /// "Take it back" and "the file is gone" have to survive a power cut: SQLite may lose the
    /// last commits otherwise.
    #[test]
    fn what_must_survive_a_power_cut_is_written_through() {
        let dir = TestDir::new("sync");
        let db = dir.catalog();
        let level = || -> i64 { db.conn.query_row("PRAGMA synchronous", [], |r| r.get(0)).unwrap() };
        const NORMAL: i64 = 1;
        const FULL: i64 = 2;
        assert_eq!(level(), NORMAL);
        assert_eq!(db.surely_written(|| Ok(level())).unwrap(), FULL);
        assert_eq!(level(), NORMAL);
        assert!(db.surely_written(|| -> Result<()> { anyhow::bail!("no") }).is_err());
        assert_eq!(level(), NORMAL, "also after an error");
    }

    #[test]
    fn a_file_that_comes_back_brings_its_clip_back_as_it_was() {
        let dir = TestDir::new("came_back");
        let db = dir.catalog();
        for id in ["by-hand", "by-us", "stays"] {
            let clip = ClipRecord {
                title: format!("The one with {id}"),
                starred: true,
                moment_ms: Some(9_000),
                edit: Some(serde_json::json!({ "v": 1, "start_ms": 100 })),
                ..dir.clip(id, 1, GB)
            };
            db.insert_clip(&clip).unwrap();
        }
        let look = || db.reconcile_missing_files(&dir.clips()).unwrap();
        // One is deleted in Explorer, one by LumaClip.
        dir.recycle(&dir.file("by-hand")).unwrap();
        db.begin_delete("batch", &[("by-us".into(), false)], Utc::now()).unwrap();
        db.finish_deletes(Some("batch"), Utc::now(), &|_| false, &mut |file, _| dir.recycle(file)).unwrap();
        assert_eq!(look(), Reconciled { missing: 1, ..Default::default() });
        assert_eq!(look(), Reconciled::default(), "said once");
        assert_eq!(listed(&db), ["stays"]);

        // A link that Discord gives while the clip is gone is kept with it.
        db.add_upload_record("by-hand", "discord", "https://example.com/1").unwrap();
        for id in ["by-hand", "by-us"] {
            std::fs::rename(dir.in_bin(id), dir.file(id)).unwrap();
        }
        let mut done = look();
        done.came_back.sort();
        assert_eq!(done.came_back, ["by-hand", "by-us"]);
        assert!(done.changed_the_library());
        for id in ["by-hand", "by-us"] {
            let clip = db.get_clip(id).unwrap().unwrap();
            assert_eq!((clip.title, clip.starred), (format!("The one with {id}"), true));
            assert_eq!((clip.moment_ms, clip.edit.is_some(), clip.markers.len()), (Some(9_000), true, 1));
        }
        assert_eq!(db.get_clip("by-hand").unwrap().unwrap().uploads.len(), 1);
        // The picture of the one that LumaClip deleted went with the file: a new one is due.
        assert!(db.get_clip("by-us").unwrap().unwrap().thumbnail_path.is_none());
        assert!(dir.picture("by-hand").exists());
    }

    #[test]
    fn a_file_that_has_the_name_of_a_deleted_one_does_not_bring_the_deleted_clip_back() {
        let dir = TestDir::new("same_name");
        let db = dir.catalog();
        let look = || db.reconcile_missing_files(&dir.clips()).unwrap().came_back;
        let trim = |id: &str, bytes: usize| {
            std::fs::write(dir.file("trim"), vec![0u8; bytes]).unwrap();
            let clip = make_test_clip(id, id, "Game", dir.file("trim"));
            db.insert_clip(&ClipRecord { file_size_bytes: bytes as u64, ..clip }).unwrap();
        };
        let delete = |id: &str| {
            db.begin_delete(id, &[(id.into(), false)], Utc::now()).unwrap();
            // While Undo is possible the file is there, and it is not the older clip's.
            assert!(look().is_empty());
            let mut remove = |file: &Path, _| dir.recycle(file);
            db.finish_deletes(Some(id), Utc::now(), &|_| false, &mut remove).unwrap();
        };

        trim("first", 100);
        delete("first");
        trim("second", 200);
        assert!(look().is_empty());
        assert_eq!(listed(&db), ["second"]);

        // Both are deleted, and the second one is put back.
        delete("second");
        std::fs::rename(dir.in_bin("trim"), dir.file("trim")).unwrap();
        assert_eq!(look(), ["second"]);
        assert!(look().is_empty());
        assert_eq!(listed(&db), ["second"]);
    }

    #[test]
    fn a_clip_is_forgotten_after_sixty_days_but_not_while_its_drive_is_away() {
        let dir = TestDir::new("sixty_days");
        let db = dir.catalog();
        for id in ["by-hand", "by-us", "waiting", "stays"] {
            dir.add_clip(&db, id, 100, GB);
        }
        let look = |days: i64| {
            let now = Utc::now() + ChronoDuration::days(days);
            db.reconcile_missing_files_asking(&dir.clips(), now, &mut ClipCatalog::is_clip_folder_available)
                .unwrap();
            let mut ids: Vec<String> = db.clip_files().unwrap().into_iter().map(|(id, _)| id).collect();
            ids.sort();
            ids
        };
        std::fs::remove_file(dir.file("by-hand")).unwrap();
        db.begin_delete("done", &[("by-us".into(), false)], Utc::now()).unwrap();
        db.finish_deletes(Some("done"), Utc::now(), &|_| false, &mut |file, _| dir.recycle(file)).unwrap();
        db.begin_delete("waiting", &[("waiting".into(), false)], Utc::now()).unwrap();

        assert_eq!(look(0), ["by-hand", "by-us", "stays", "waiting"]);
        assert_eq!(look(59).len(), 4);
        let away = dir.0.join("away");
        std::fs::rename(dir.clips(), &away).unwrap();
        assert_eq!(look(200).len(), 4, "the drive is away: nothing is known about its files");
        std::fs::rename(&away, dir.clips()).unwrap();
        db.conn.execute("UPDATE clips SET missing_since = 'once' WHERE id = 'by-us'", []).unwrap();
        assert_eq!(look(61), ["by-us", "stays", "waiting"], "nor about a time that cannot be read");
        assert!(!dir.picture("by-hand").exists(), "its picture goes with it");
        assert!(dir.file("waiting").exists() && dir.file("stays").exists());
    }

    /// Where a hidden clip counts and where it does not.
    #[test]
    fn a_hidden_clip_is_in_no_list_and_no_sum() {
        let dir = TestDir::new("hidden");
        let db = dir.catalog();
        for id in ["here", "undo-is-offered", "in-the-bin", "missing"] {
            dir.add_clip(&db, id, 30, GB);
        }
        db.conn.execute("UPDATE clips SET exact_codec = NULL", []).unwrap();
        db.begin_delete("one", &[("in-the-bin".into(), false)], Utc::now()).unwrap();
        db.finish_deletes(Some("one"), Utc::now(), &|_| false, &mut |file, _| dir.recycle(file)).unwrap();
        db.begin_delete("two", &[("undo-is-offered".into(), false)], Utc::now()).unwrap();
        std::fs::remove_file(dir.file("missing")).unwrap();
        db.reconcile_missing_files(&dir.clips()).unwrap();

        assert_eq!(listed(&db), ["here"]);
        let filtered = ClipQuery {
            game_name: Some("Game".into()),
            search: Some("i".into()),
            hdr_only: true,
            limit: Some(10),
            ..Default::default()
        };
        assert!(db.list_clips(&filtered).unwrap().is_empty(), "\"here\" has no i, the others are hidden");
        for id in ["undo-is-offered", "in-the-bin", "missing"] {
            assert!(db.get_clip(id).unwrap().is_none(), "{id}");
        }
        assert_eq!(db.library_files().unwrap().len(), 1);
        assert_eq!(db.stored_clips().unwrap().len(), 1);
        assert_eq!(db.clips_missing_exact_codec().unwrap().len(), 1);
        // None of the four is over the limit's gigabyte by itself: nothing goes.
        let receipt = db
            .tidy(&rules(&dir.clips(), 1, &|_| false), &mut |file| panic!("{}", file.display()))
            .unwrap();
        assert_eq!(receipt, TidyReceipt::default());

        // The editor's cache stays for a clip that can be back at once.
        let mut cached: Vec<String> = db.all_clip_ids().unwrap().into_iter().collect();
        cached.sort();
        assert_eq!(cached, ["here", "undo-is-offered"]);
        // And the files of all are known, or they would be offered as lost ones.
        assert_eq!(db.clip_files().unwrap().len(), 4);
    }

    #[test]
    fn the_storage_rule_takes_the_oldest_and_says_what_it_took() {
        let dir = TestDir::new("rule");
        let db = dir.catalog();
        let half = GB / 2;
        for (id, days) in [("b", 40), ("a", 50), ("c", 30), ("d", 20)] {
            dir.add_clip(&db, id, days, half);
        }
        let mut old_star = dir.clip("star", 90, 5 * GB);
        old_star.starred = true;
        db.insert_clip(&old_star).unwrap();
        dir.add_clip(&db, "deleted-by-hand", 60, half);
        std::fs::remove_file(dir.file("deleted-by-hand")).unwrap();

        // What Settings and the Library say beforehand is what then happens.
        let figures = storage_outlook(&db.stored_clips().unwrap(), 1, Utc::now());
        assert_eq!((figures.over_count, figures.over_bytes), (3, 3 * half), "with the missing one, not noticed yet");

        // No limit: nothing is even looked at.
        let nothing = |_: &str| false;
        let receipt = db.tidy(&rules(&dir.clips(), 0, &nothing), &mut |file| dir.recycle(file)).unwrap();
        assert_eq!(receipt, TidyReceipt::default());

        let mut taken = 0;
        let receipt = db
            .tidy(&rules(&dir.clips(), 1, &nothing), &mut |file| {
                taken += 1;
                // The second drive is nearly full: that file is deleted for good.
                if taken == 1 {
                    return dir.recycle(file);
                }
                std::fs::remove_file(file)?;
                Ok(false)
            })
            .unwrap();
        let went: Vec<_> = receipt.removed.iter().map(|c| (c.id.as_str(), c.for_good)).collect();
        assert_eq!(went, [("a", false), ("b", true)], "the oldest first");
        assert_eq!(receipt.removed[0].title, "a");
        assert_eq!((receipt.missing, receipt.freed_bytes, receipt.over_bytes), (1, GB, 0));
        assert!(!receipt.to_recycle_bin, "not all of them can be taken back");
        assert_eq!(listed(&db), ["c", "d", "star"]);
        assert!(!dir.picture("a").exists());

        // Nothing left to do, and the one in the bin can still come back.
        let again = db.tidy(&rules(&dir.clips(), 1, &nothing), &mut |file| dir.recycle(file)).unwrap();
        assert_eq!(again, TidyReceipt::default());
        std::fs::rename(dir.in_bin("a"), dir.file("a")).unwrap();
        let receipt = db.tidy(&rules(&dir.clips(), 1, &nothing), &mut |file| dir.recycle(file)).unwrap();
        assert_eq!(receipt.came_back, ["a"]);
        let went: Vec<_> = receipt.removed.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(went, ["c"], "not the one the user has just put back");
        assert!(receipt.to_recycle_bin);
    }

    #[test]
    fn a_drive_that_is_written_in_different_ways_is_the_same_one() {
        for (a, b, same) in [
            (r"D:\Clips\a.mp4", "d:/LumaClip", true),
            (r"\\?\D:\a.mp4", r"D:\", true),
            (r"\\nas\clips\a.mp4", r"\\NAS\Clips\2026", true),
            (r"\\?\UNC\nas\clips\a.mp4", r"\\nas\clips", true),
            (r"D:\a.mp4", r"E:\", false),
            (r"\\nas\clips\a.mp4", r"\\nas\films", false),
            (r"\\nas\clips\a.mp4", r"N:\", false),
            // Nobody knows which drive this is.
            ("Clips/a.mp4", "Clips", false),
        ] {
            assert_eq!(on_same_drive(Path::new(a), Path::new(b)), same, "{a}, {b}");
        }
    }

    #[test]
    fn the_storage_rule_is_about_the_drive_that_new_clips_go_to() {
        let Some(letter) = unused_drive_letter() else { return };
        let dir = TestDir::new("rule_drive");
        let db = dir.catalog();
        dir.add_clip(&db, "old", 50, GB);
        dir.add_clip(&db, "older", 60, GB);

        // Another folder was chosen: what is on this drive neither counts nor goes.
        let other = PathBuf::from(format!("{letter}:\\LumaClip\\Clips"));
        let receipt = db
            .tidy(&rules(&other, 1, &|_| false), &mut |file| panic!("{}", file.display()))
            .unwrap();
        assert_eq!(receipt, TidyReceipt::default());
        // Back again, and so is the rule.
        let receipt = db.tidy(&rules(&dir.clips(), 1, &|_| false), &mut |file| dir.recycle(file)).unwrap();
        assert_eq!(receipt.removed.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["older"]);
    }

    #[test]
    fn what_the_storage_rule_took_is_told_until_somebody_has_read_it() {
        let dir = TestDir::new("receipt");
        let db = dir.catalog();
        for (id, days) in [("a", 50), ("b", 40), ("c", 30), ("d", 20)] {
            dir.add_clip(&db, id, days, GB);
        }
        let unread = || dir.catalog().unread_receipt().unwrap();
        assert_eq!(unread(), None);

        // Two saves, and no window is open. The drive is nearly full at the second.
        let nothing = |_: &str| false;
        let first = db.tidy(&rules(&dir.clips(), 3, &nothing), &mut |file| dir.recycle(file)).unwrap();
        assert_eq!(unread(), Some(first.clone()));
        let second = db
            .tidy(&rules(&dir.clips(), 1, &nothing), &mut |file| {
                std::fs::remove_file(file)?;
                // One that another program was faster with is no work of the rule.
                anyhow::ensure!(!file.ends_with("c.mp4"), "it is not there");
                Ok(false)
            })
            .unwrap();
        let both = unread().unwrap();
        assert_eq!(both.removed, [first.removed, second.removed].concat());
        assert_eq!(both.removed.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        assert_eq!((both.freed_bytes, both.to_recycle_bin), (2 * GB, false));

        // Not forgotten with the clip, however long nobody looks.
        let look = |days: i64| {
            let then = Utc::now() + ChronoDuration::days(days);
            db.reconcile_missing_files_asking(&dir.clips(), then, &mut ClipCatalog::is_clip_folder_available)
                .unwrap();
        };
        look(REMEMBERED_DAYS + 1);
        assert_eq!(unread().unwrap().removed.len(), 2);
        // What the user takes back from the Recycle Bin is no news any more.
        std::fs::rename(dir.in_bin("a"), dir.file("a")).unwrap();
        look(REMEMBERED_DAYS + 2);
        assert_eq!(unread().unwrap().removed.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["b"]);

        db.receipt_was_read(&["b".into()]).unwrap();
        assert_eq!(unread(), None);
        assert_eq!(db.clip_files().unwrap().len(), 3, "it is known until the next look");
        look(REMEMBERED_DAYS + 3);
        assert_eq!(db.clip_files().unwrap().len(), 2);
    }

    #[test]
    fn the_storage_rule_spares_new_clips_and_says_that_the_limit_is_passed() {
        let dir = TestDir::new("rule_new");
        let db = dir.catalog();
        // A recording that was saved in three parts just now, and a week of clips.
        for (id, days) in [("part1", 0), ("part2", 0), ("part3", 0), ("six-days", 6), ("open", 80)] {
            dir.add_clip(&db, id, days, GB);
        }
        // Dated ahead by a clock that was wrong: as good as new.
        dir.add_clip(&db, "tomorrow", -1, GB);
        let keep = |id: &str| id == "part3" || id == "open";
        let receipt = db
            .tidy(&rules(&dir.clips(), 2, &keep), &mut |file| panic!("{}", file.display()))
            .unwrap();
        assert!(receipt.removed.is_empty() && !receipt.to_recycle_bin);
        assert_eq!(receipt.over_bytes, 4 * GB);
        assert_eq!(listed(&db).len(), 6);

        // A week later they are old enough, and only as many go as have to.
        let clips_dir = dir.clips();
        let later = TidyRules { now: Utc::now() + ChronoDuration::days(3), ..rules(&clips_dir, 5, &keep) };
        let receipt = db.tidy(&later, &mut |file| dir.recycle(file)).unwrap();
        assert_eq!(receipt.removed.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["six-days"]);
        assert_eq!(receipt.over_bytes, 0);
    }

    #[test]
    fn a_clip_that_is_starred_or_opened_at_the_last_moment_stays() {
        let dir = TestDir::new("last_moment");
        let db = dir.catalog();
        for (id, days) in [("first", 50), ("starred", 40), ("opened", 30), ("next", 20)] {
            dir.add_clip(&db, id, days, GB);
        }
        // Both happen while the first one is on its way, after the list was made.
        let window = dir.catalog();
        let open = std::cell::Cell::new("");
        let asked = std::cell::Cell::new(0);
        let keep = |id: &str| {
            // The editor opens it between the first look and the claim.
            asked.set(asked.get() + usize::from(id == "opened"));
            id == "opened" && open.get() == "opened" && asked.get() > 2
        };
        let receipt = db
            .tidy(&rules(&dir.clips(), 2, &keep), &mut |file| {
                window.set_starred(&["starred".into()], true).unwrap();
                open.set("opened");
                dir.recycle(file)
            })
            .unwrap();
        assert_eq!(receipt.removed.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["first", "next"]);
        assert_eq!(listed(&db), ["opened", "starred"]);
        assert!(dir.file("opened").exists() && dir.file("starred").exists());
        assert!(dir.picture("opened").exists());
    }

    #[test]
    fn a_clip_recorded_with_a_clock_in_the_past_is_not_the_first_to_go() {
        let dir = TestDir::new("rule_clock");
        let db = dir.catalog();
        // By the clock `days` ago; its footage ended two seconds before the save.
        let save = |id: &str, days: i64| {
            let clip = dir.clip(id, days, GB);
            let ended_at = clip.created_at - ChronoDuration::seconds(2);
            db.insert_new_clip(&ClipRecord { recorded_at: Some(ended_at), ..clip.clone() }).unwrap();
            let saved = db.get_clip(id).unwrap().unwrap();
            assert_eq!(saved.created_at - saved.recorded_at.unwrap(), ChronoDuration::seconds(2));
            (saved, clip.created_at)
        };
        for (id, days) in [("c1", 90), ("c2", 60), ("c3", 30)] {
            let (saved, by_the_clock) = save(id, days);
            assert_eq!(saved.created_at, by_the_clock);
        }
        // A film from years ago that was put into the folder says nothing about the clock.
        db.insert_clip(&ClipRecord { origin: ClipOrigin::Added, ..dir.clip("film", 9 * 365, GB) }).unwrap();

        let newest = db.get_clip("c3").unwrap().unwrap().created_at;
        let (first, _) = save("new1", 5 * 365);
        assert!(first.recorded_at.unwrap() > newest, "above the newest in the Library too");
        assert!(first.created_at < newest + ChronoDuration::seconds(3));
        let (second, _) = save("new2", 5 * 365);
        assert!(second.recorded_at.unwrap() > first.created_at);

        let receipt =
            db.tidy(&rules(&dir.clips(), 3, &|_| false), &mut |file| dir.recycle(file)).unwrap();
        let went: Vec<&str> = receipt.removed.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(went, ["film", "c1", "c2"]);
        assert_eq!(listed(&db), ["c3", "new1", "new2"]);
    }

    #[test]
    fn a_clock_that_was_ahead_once_leaves_the_dates_of_new_clips_alone() {
        let dir = TestDir::new("clock_ahead");
        let db = dir.catalog();
        for (id, days) in [("first of all", 3), ("ahead", -3650), ("now", 0)] {
            let clip = dir.clip(id, days, GB);
            db.insert_new_clip(&clip).unwrap();
            let saved = db.get_clip(id).unwrap().unwrap();
            assert_eq!((saved.created_at, saved.recorded_at), (clip.created_at, clip.recorded_at), "{id}");
        }
    }

    #[test]
    fn a_file_that_cannot_be_removed_keeps_its_clip_and_the_next_one_goes() {
        let dir = TestDir::new("rule_locked");
        let db = dir.catalog();
        for i in 0..14 {
            dir.add_clip(&db, &format!("c{i:02}"), 60 - i, GB);
        }
        let nothing = |_: &str| false;
        let locked = |file: &Path, up_to: &str| {
            anyhow::ensure!(file.file_stem().unwrap().to_str().unwrap() > up_to, "it is open somewhere");
            dir.recycle(file)
        };
        let receipt =
            db.tidy(&rules(&dir.clips(), 12, &nothing), &mut |file| locked(file, "c01")).unwrap();
        assert_eq!(receipt.removed.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["c02", "c03"]);
        assert_eq!((receipt.freed_bytes, receipt.over_bytes), (2 * GB, 0));
        assert_eq!(listed(&db).len(), 12);
        assert!(db.get_clip("c00").unwrap().is_some() && dir.file("c00").exists());

        // When nothing can be removed it stops trying, and says how far over the limit is.
        let mut tries = 0;
        let receipt = db
            .tidy(&rules(&dir.clips(), 1, &nothing), &mut |_| {
                tries += 1;
                anyhow::bail!("the drive is write-protected")
            })
            .unwrap();
        assert_eq!((tries, receipt.over_bytes), (RULE_GIVES_UP_AFTER, 11 * GB));
        assert_eq!(listed(&db).len(), 12);
    }

    #[test]
    fn two_saves_at_once_do_not_take_more_than_has_to_go() {
        let dir = TestDir::new("rule_twice");
        let db = dir.catalog();
        for i in 0..12 {
            dir.add_clip(&db, &format!("c{i:02}"), 60 - i, GB);
        }
        let start = std::sync::Barrier::new(2);
        let went: Vec<String> = std::thread::scope(|threads| {
            let saves = [dir.catalog(), dir.catalog()].map(|db| {
                let (dir, start) = (&dir, &start);
                threads.spawn(move || {
                    start.wait();
                    let receipt = db
                        .tidy(&rules(&dir.clips(), 7, &|_| false), &mut |file| {
                            std::thread::sleep(Duration::from_millis(5));
                            dir.recycle(file)
                        })
                        .unwrap();
                    assert_eq!(receipt.over_bytes, 0);
                    receipt.removed.into_iter().map(|c| c.id)
                })
            });
            let mut went: Vec<String> = saves.into_iter().flat_map(|s| s.join().unwrap()).collect();
            went.sort();
            went
        });
        assert_eq!(went, ["c00", "c01", "c02", "c03", "c04"], "the five oldest, each once");
        assert_eq!(listed(&db).len(), 7);
    }

    #[test]
    fn the_outlook_counts_as_the_rule_does() {
        let now = Utc::now();
        let clip = |id: &str, days: i64, bytes: u64| StoredClip {
            id: id.into(),
            title: id.into(),
            game_name: "Game".into(),
            file_path: PathBuf::from("C:\\a.mp4"),
            file_size_bytes: bytes,
            starred: false,
            created_at: now - ChronoDuration::days(days),
            recorded_at: now - ChronoDuration::days(days),
            taken_back_at: None,
        };
        let mb = GB / 1024;
        // Twenty usual clips of 200 MB and, before them, five long recordings.
        let mut clips: Vec<StoredClip> = (0..20).map(|i| clip(&format!("c{i:02}"), i, 200 * mb)).collect();
        clips.extend((0..5).map(|i| clip(&format!("long{i}"), 100 + i, 4 * GB)));
        clips.push(StoredClip { starred: true, ..clip("star", 300, 7 * GB) });
        clips.push(StoredClip { taken_back_at: Some(now), ..clip("taken-back", 400, 200 * mb) });

        let figures = storage_outlook(&clips, 50, now);
        assert_eq!(figures.used_bytes, 20 * GB + 21 * 200 * mb);
        assert_eq!((figures.starred_bytes, figures.cap_bytes), (7 * GB, 50 * GB));
        assert_eq!(figures.room_for, Some(132), "by the usual size, not by the average");
        assert_eq!(figures.next_ids.len(), 12);
        assert_eq!(figures.next_ids[..6], ["long4", "long3", "long2", "long1", "long0", "c19"]);
        assert_eq!(figures.next_bytes, 20 * GB + 7 * 200 * mb);
        assert_eq!((figures.over_count, figures.over_bytes), (0, 0));

        // A lower limit that is being tried in Settings: what it would cost.
        let tried = storage_outlook(&clips, 10, now);
        assert_eq!((tried.room_for, tried.over_count, tried.over_bytes), (Some(0), 4, 16 * GB));
        assert_eq!(tried.next_ids, figures.next_ids);
        // No limit: only what is there.
        let none = storage_outlook(&clips, 0, now);
        assert_eq!((none.used_bytes, none.room_for, none.next_ids.len()), (figures.used_bytes, None, 0));
        // Too few clips to say what is usual.
        assert_eq!(storage_outlook(&clips[..2], 50, now).room_for, None);
        assert_eq!(storage_outlook(&[], 50, now), StorageFigures { cap_bytes: 50 * GB, ..Default::default() });
    }

    /// The recorder, the window and the media server each open the catalogue at the first
    /// start, at the same moment.
    #[test]
    fn a_new_or_an_old_catalogue_can_be_opened_by_several_threads_at_once() {
        let version = |db: &ClipCatalog| db.user_version().unwrap();
        for round in 0..15 {
            let dir = TestDir::new("open");
            if round % 3 > 0 {
                let db = dir.catalog();
                dir.add_clip(&db, "old", 1, GB);
                db.conn.execute_batch(UNDO_VERSION_4).unwrap();
                if round % 3 == 2 {
                    db.conn
                        .execute_batch(
                            "DROP TABLE screenshots; ALTER TABLE clips DROP COLUMN exact_codec; PRAGMA user_version = 1;",
                        )
                        .unwrap();
                }
            }
            let start = std::sync::Barrier::new(4);
            std::thread::scope(|threads| {
                for i in 0..4 {
                    let (dir, start) = (&dir, &start);
                    threads.spawn(move || {
                        start.wait();
                        let db = dir.catalog();
                        assert_eq!(db.user_version().unwrap(), SCHEMA_VERSION);
                        dir.add_clip(&db, &format!("new{i}"), 0, GB);
                    });
                }
            });
            let db = dir.catalog();
            assert_eq!(version(&db), SCHEMA_VERSION);
            assert_eq!(listed(&db).len(), 4 + usize::from(round % 3 > 0), "round {round}");
        }
    }

    #[test]
    fn an_upgrade_that_fails_half_way_changes_nothing() {
        let dir = TestDir::new("half_upgrade");
        let path = dir.0.join("clips.db");
        {
            let db = dir.catalog();
            dir.add_clip(&db, "old", 1, GB);
            db.conn.execute_batch(UNDO_VERSION_4).unwrap();
            // A column that the upgrade wants to add is there already: it fails in the middle.
            db.conn.execute_batch("ALTER TABLE clips ADD COLUMN trashed_at TEXT").unwrap();
        }
        assert!(ClipCatalog::open(&path).is_err());
        let conn = Connection::open(&path).unwrap();
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(version, 3);
        assert!(conn.prepare("SELECT recorded_at FROM clips").is_err(), "nothing was half done");
        conn.execute_batch("ALTER TABLE clips DROP COLUMN trashed_at").unwrap();
        drop(conn);
        assert_eq!(listed(&dir.catalog()), ["old"]);
    }

    #[test]
    fn a_clip_can_be_named_and_its_name_taken_back() {
        let db = ClipCatalog::open_in_memory().unwrap();
        let recorded = Utc::now() - ChronoDuration::days(5);
        let automatic = automatic_title("Hades II", recorded);
        let clip = ClipRecord {
            title: automatic.clone(),
            recorded_at: Some(recorded),
            ..make_test_clip("a", "", "Hades II", PathBuf::from("C:\\a.mp4"))
        };
        db.insert_clip(&clip).unwrap();
        let clip = || db.get_clip("a").unwrap().unwrap();
        assert!(!clip().has_own_name());
        db.rename_clip("a", "  First win  ").unwrap();
        assert_eq!(clip().title, "First win");
        assert!(clip().has_own_name());
        for empty in ["", "   "] {
            db.rename_clip("a", empty).unwrap();
            assert_eq!(clip().title, automatic, "the title that earlier versions show too");
            assert!(!clip().has_own_name());
        }
        // A row from before `recorded_at`: by the time it was made.
        db.conn.execute("UPDATE clips SET recorded_at = NULL", []).unwrap();
        db.rename_clip("a", "").unwrap();
        assert_eq!(clip().title, automatic_title("Hades II", clip().created_at));
        db.rename_clip("no-such-clip", "").unwrap();
    }

    #[test]
    fn a_name_is_the_users_unless_lumaclip_made_it_up() {
        let game = "Hades II";
        for automatic in [
            "Hades II — Dec 25 21:04",
            "Hades II — Feb 29 00:00",
            "Hades II — Dec 25 21:04 (Trim)",
            "Hades II — Dec 25 21:04 (Trim) (Trim)",
            "Hades II",
            "",
            "  ",
        ] {
            assert!(is_automatic_title(automatic, game), "{automatic:?}");
        }
        for own in [
            "First win",
            "First win (Trim)",
            "Hades II — the first win",
            "Hades II — Dec 25",
            "Hades II — Dec 25 21:04 at last",
            "Hades — Dec 25 21:04",
            "Hades II Dec 25 21:04",
        ] {
            assert!(!is_automatic_title(own, game), "{own:?}");
        }
    }

    #[test]
    fn older_clips_get_the_name_that_their_game_has_now() {
        let db = ClipCatalog::open_in_memory().unwrap();
        let add = |title: &str, game: &str, game_exe: &str| {
            let id = Uuid::new_v4().to_string();
            let file = PathBuf::from(format!("C:\\{id}.mp4"));
            let clip = make_test_clip(&id, title, game, file);
            db.insert_clip(&ClipRecord { game_exe: game_exe.into(), ..clip }).unwrap();
            id
        };
        let clip = |id: &str| db.get_clip(id).unwrap().unwrap();
        let of = "ELDEN RING\u{2122}";
        let automatic =
            [" — Dec 24 21:14", " — Feb 29 00:00 (Trim)", " — Dec 24 21:14 (Trim) (Trim)", " (Trim)", ""]
                .map(|rest| (rest, add(&format!("{of}{rest}"), of, "eldenring.exe")));
        let untitled = add("", of, "EldenRing.exe");
        let own = ["First win", "ELDEN RING\u{2122} — the first win", "ELDEN RING\u{2122} — Dec 24 21:14 at last"]
            .map(|title| (title, add(title, of, "ELDENRING.EXE")));
        let deleted = add("ELDEN RING\u{2122} — Dec 24 21:15", of, "eldenring.exe");
        db.begin_delete("batch", &[(deleted.clone(), false)], Utc::now()).unwrap();
        let other = add("ELDEN RING\u{2122} — Dec 24 21:16", of, "another program.exe");

        assert_eq!(db.name_older_clips("eldenring.exe", "ELDEN RING").unwrap(), 10);
        for (rest, id) in &automatic {
            assert_eq!(clip(id).title, format!("ELDEN RING{rest}"));
        }
        for id in automatic.iter().map(|(_, id)| id).chain([&untitled]) {
            assert_eq!(clip(id).game_name, "ELDEN RING");
            assert!(!clip(id).has_own_name(), "{}", clip(id).title);
        }
        for (title, id) in &own {
            assert_eq!((clip(id).title.as_str(), clip(id).game_name.as_str()), (*title, "ELDEN RING"));
            assert!(clip(id).has_own_name());
        }
        assert_eq!(clip(&other).game_name, of);
        db.undo_delete("batch", Utc::now()).unwrap();
        assert_eq!(clip(&deleted).title, "ELDEN RING — Dec 24 21:15");
        assert_eq!(db.name_older_clips("eldenring.exe", "ELDEN RING").unwrap(), 0);
    }

    #[test]
    fn two_games_with_the_same_program_name_do_not_take_each_others_clips() {
        let db = ClipCatalog::open_in_memory().unwrap();
        let play = |id: &str, game: &str| {
            let now = Utc::now();
            let session = PlaySession {
                id: id.into(),
                game_name: game.into(),
                game_exe: "Portal2.exe".into(),
                started_at: now,
                ended_at: now,
                gaps: Vec::new(),
            };
            db.save_session(&session).unwrap();
            let named = db.name_older_clips("portal2.exe", game).unwrap();
            let clip = make_test_clip(id, "", game, PathBuf::from(format!("C:\\{id}.mp4")));
            db.insert_clip(&ClipRecord { game_exe: "portal2.exe".into(), ..clip }).unwrap();
            named
        };
        assert_eq!(play("a", "Portal 2"), 0);
        assert_eq!(play("b", "Portal Reloaded"), 0);
        assert_eq!(play("c", "Portal 2"), 0);
        let game = |id: &str| db.get_clip(id).unwrap().unwrap().game_name;
        assert_eq!([game("a"), game("b"), game("c")], ["Portal 2", "Portal Reloaded", "Portal 2"]);
    }

    #[test]
    fn what_the_user_sets_is_kept_and_nothing_else_changes() {
        let db = ClipCatalog::open_in_memory().unwrap();
        for id in ["a", "b", "c"] {
            db.insert_clip(&make_test_clip(id, id, "Game", PathBuf::from(format!("C:\\{id}.mp4")))).unwrap();
        }
        let clip = |id: &str| db.get_clip(id).unwrap().unwrap();
        let some = ["a".to_string(), "b".to_string(), "no-such-clip".to_string()];

        db.set_starred(&some, true).unwrap();
        assert_eq!([clip("a").starred, clip("b").starred, clip("c").starred], [true, true, false]);
        db.set_starred(&some[1..], false).unwrap();
        assert_eq!([clip("a").starred, clip("b").starred], [true, false]);

        let when = Utc::now();
        db.mark_reviewed(&some, when).unwrap();
        assert_eq!(clip("b").reviewed_at.map(|t| t.timestamp_millis()), Some(when.timestamp_millis()));
        assert_eq!(clip("c").reviewed_at, None);

        // The clips are a minute long, with a pin at 42.5 s.
        for (set, kept, moment) in
            [(Some(7_000), Some(7_000), 7_000), (Some(u64::MAX), Some(59_999), 59_999), (None, None, 42_500)]
        {
            db.set_moment("a", set).unwrap();
            assert_eq!((clip("a").moment_ms, clip("a").moment()), (kept, moment));
        }

        let edit = serde_json::json!({ "v": 1, "start_ms": 5, "note": "\u{201e}ä\u{201c} — 'x'" });
        db.save_edit("a", Some(&edit)).unwrap();
        assert_eq!(clip("a").edit, Some(edit));
        assert_eq!(clip("b").edit, None);
        db.save_edit("a", None).unwrap();
        assert_eq!(clip("a").edit, None);
        assert_eq!((clip("a").title, clip("a").duration_ms, clip("a").file_size_bytes), ("a".into(), 60_000, 200_000_000));
    }

    #[test]
    fn the_list_has_the_brightness_as_a_card_shows_it() {
        let db = ClipCatalog::open_in_memory().unwrap();
        let second = |s: u32, peak: u16| PerSecondNitSample { sec_offset: s, peak_nits: peak, avg_nits: 50 };
        let mut long = make_test_clip("long", "Long", "Game", PathBuf::from("C:\\long.mp4"));
        // Two hours at 200 nits with one bright second in the middle.
        long.nit_timeline = (0..7200).map(|s| second(s, if s == 3601 { 1000 } else { 200 })).collect();
        long.edit = Some(serde_json::json!({ "v": 1 }));
        let mut short = make_test_clip("short", "Short", "Game", PathBuf::from("C:\\short.mp4"));
        short.nit_timeline = (0..24).map(|s| second(s, 100 + s as u16)).collect();
        let sdr = ClipRecord { is_hdr: false, ..ClipRecord { id: "sdr".into(), ..long.clone() } };
        for clip in [&long, &short, &sdr] {
            db.insert_clip(clip).unwrap();
        }

        let listed = db.list_clips(&ClipQuery::default()).unwrap();
        let of = |id: &str| listed.iter().find(|c| c.id == id).unwrap();
        let light: Vec<(u32, u16)> =
            of("long").nit_timeline.iter().map(|s| (s.sec_offset, s.peak_nits)).collect();
        assert_eq!(light.len(), BARS_ON_A_CARD);
        assert_eq!(light[11..14], [(3300, 200), (3600, 1000), (3900, 200)], "the bright second is not lost");
        assert_eq!(of("short").nit_timeline.len(), 24);
        assert!(of("sdr").nit_timeline.is_empty(), "nothing is drawn for it");
        assert!(of("long").edit.is_some(), "a card says how much of a clip is kept");
        assert_eq!(db.get_clip("long").unwrap().unwrap().nit_timeline.len(), 7200);
        assert!(brightness_on_a_card(Vec::new()).is_empty());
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
        assert_eq!(db.stored_clips().unwrap().len(), 1);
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
