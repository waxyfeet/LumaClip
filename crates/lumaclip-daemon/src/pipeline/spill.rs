//! The file of a manual recording: what can be read from it, also when it is damaged, and
//! the small files beside it.

use super::*;
use lumaclip_buffer::SpillPart;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

/// Recordings that a thread of this process is saving right now. Without this the same one
/// could be saved twice at the same time and become two clips.
static SPILLS_BEING_SAVED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

pub(super) struct SpillSaveClaim(PathBuf);

impl SpillSaveClaim {
    /// `None` when somebody is at this recording already: another thread saves it, or it is
    /// still being made.
    pub(super) fn try_claim(path: &Path) -> Option<Self> {
        // The file is looked at while the list is locked, so that nobody who has claimed it
        // finds it closed to him in that moment.
        let mut claimed = SPILLS_BEING_SAVED.lock();
        if claimed.iter().any(|p| p == path) || is_open(path) {
            return None;
        }
        claimed.push(path.to_path_buf());
        Some(Self(path.to_path_buf()))
    }

    /// For the save of a recording that has just ended. Taken while its file is still open:
    /// nobody else can have it then.
    pub(super) fn claim_own(path: &Path) -> Self {
        SPILLS_BEING_SAVED.lock().push(path.to_path_buf());
        Self(path.to_path_buf())
    }
}

impl Drop for SpillSaveClaim {
    fn drop(&mut self) {
        SPILLS_BEING_SAVED.lock().retain(|p| p != &self.0);
    }
}

/// Whether a recording waits for somebody to save it: it is not being made or saved.
pub(super) fn is_left_over(path: &Path) -> bool {
    let claimed = SPILLS_BEING_SAVED.lock();
    !claimed.iter().any(|p| p == path) && !is_open(path)
}

/// Whether any program has the file open. The recorder does for as long as it records, also
/// one in another LumaClip.
fn is_open(path: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    let alone = std::fs::OpenOptions::new().read(true).share_mode(0).open(path);
    alone.is_err_and(|e| e.raw_os_error() == Some(ERROR_SHARING_VIOLATION))
}

fn beside(spill_path: &Path, what: &str) -> PathBuf {
    let mut name = spill_path.as_os_str().to_owned();
    name.push(".");
    name.push(what);
    PathBuf::from(name)
}

/// What is known about a recording besides its footage. Kept beside its file
/// (`manual_x.luma.about`) for when the clip cannot be made at once: the PC goes down, or
/// the clips drive is away.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct AboutFootage {
    pub(super) game_name: String,
    pub(super) game_exe: String,
    /// One moment on the clock on the wall and on the clock of the time stamps, which
    /// starts again with the PC.
    pub(super) wall: DateTime<Utc>,
    pub(super) clock_us: i64,
}

impl AboutFootage {
    pub(super) fn now(game_name: &str, game_exe: &str) -> Self {
        Self {
            game_name: game_name.into(),
            game_exe: game_exe.into(),
            wall: Utc::now(),
            clock_us: qpc_now_us(),
        }
    }

    /// When the picture with this time stamp was recorded.
    pub(super) fn time_of(&self, pts_us: i64) -> DateTime<Utc> {
        let since = chrono::Duration::microseconds(pts_us.saturating_sub(self.clock_us));
        self.wall.checked_add_signed(since).unwrap_or(self.wall).min(Utc::now())
    }

    pub(super) fn write_beside(&self, spill_path: &Path) {
        let text = serde_json::json!({
            "game": self.game_name,
            "exe": self.game_exe,
            "wall": self.wall.to_rfc3339(),
            "clock_us": self.clock_us,
        });
        if let Err(e) = std::fs::write(beside(spill_path, "about"), text.to_string()) {
            tracing::warn!("Could not note the game of the recording {}: {e}", spill_path.display());
        }
    }

    pub(super) fn read_beside(spill_path: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(beside(spill_path, "about")).ok()?;
        let note: serde_json::Value = serde_json::from_str(&text).ok()?;
        Some(Self {
            game_name: note["game"].as_str()?.into(),
            game_exe: note["exe"].as_str()?.into(),
            wall: DateTime::parse_from_rfc3339(note["wall"].as_str()?).ok()?.with_timezone(&Utc),
            clock_us: note["clock_us"].as_i64()?,
        })
    }

    /// For a recording without such a note: an earlier version made it. Its file was
    /// written for the last time when its footage ended.
    pub(super) fn guess(spill_path: &Path, footage_ends_us: i64) -> Self {
        let written = std::fs::metadata(spill_path).and_then(|m| m.modified());
        Self {
            game_name: "Recovered Recording".into(),
            game_exe: "unknown.exe".into(),
            wall: written.map_or_else(|_| Utc::now(), DateTime::from),
            clock_us: footage_ends_us,
        }
    }
}

/// Beside a recording: how much of it is already saved as clips. A recording that changes
/// format is saved as several clips; if a later one fails, the next try must not save the
/// earlier ones again (on every start, for a part that can never be saved).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(super) struct SpillProgress {
    /// How many of its pieces.
    pub(super) pieces: usize,
    /// Where the next one begins in its file. 0 when that is not known: earlier versions
    /// noted only the number.
    pub(super) bytes: u64,
}

pub(super) fn spill_progress_path(spill_path: &Path) -> PathBuf {
    beside(spill_path, "saved")
}

impl SpillProgress {
    /// Nothing, when there is no note.
    pub(super) fn read_beside(spill_path: &Path) -> Self {
        let note = std::fs::read_to_string(spill_progress_path(spill_path)).unwrap_or_default();
        let mut numbers = note.split_whitespace().map_while(|number| number.parse::<u64>().ok());
        Self {
            pieces: numbers.next().unwrap_or(0) as usize,
            bytes: numbers.next().unwrap_or(0),
        }
    }

    /// How many of these pieces are saved. Where they lie decides when that is known: the
    /// number is wrong as soon as one before that place cannot be read any more.
    pub(super) fn among(self, parts: &[SpillPart]) -> usize {
        if self.bytes == 0 {
            return self.pieces;
        }
        let next = parts.iter().find(|part| part.offset >= self.bytes);
        next.map_or_else(|| pieces_in(parts), |part| part.first_gop)
    }

    pub(super) fn write_beside(self, spill_path: &Path) {
        let note = format!("{} {}", self.pieces, self.bytes);
        if let Err(e) = std::fs::write(spill_progress_path(spill_path), note) {
            tracing::warn!(
                "Could not note save progress for {}: {e}",
                spill_path.display()
            );
        }
    }
}

/// How many pieces the parts of a recording have together.
pub(super) fn pieces_in(parts: &[SpillPart]) -> usize {
    parts.last().map_or(0, |part| part.first_gop + part.gops)
}

pub(super) fn spill_size(spill_path: &Path) -> u64 {
    std::fs::metadata(spill_path).map_or(0, |file| file.len())
}

/// How much of the file of a recording is not in a clip yet.
pub(super) fn bytes_to_save(spill_path: &Path) -> u64 {
    spill_size(spill_path).saturating_sub(SpillProgress::read_beside(spill_path).bytes)
}

/// Beside a recording: on how many occasions saving it has failed.
pub(super) fn spill_failures_path(spill_path: &Path) -> PathBuf {
    beside(spill_path, "failures")
}

/// Removes the file of a recording that is safely saved (or holds nothing), with its notes.
/// `false`: it is still there, because another program holds it. Its notes stay with it, so
/// that the next look sees what was saved and removes it instead of saving it again.
pub(super) fn remove_spill_and_notes(spill_path: &Path) -> bool {
    match std::fs::remove_file(spill_path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            tracing::warn!(
                "Could not remove the recording file {} yet: {e}",
                spill_path.display()
            );
            return false;
        }
    }
    remove_notes(spill_path);
    true
}

pub(super) fn remove_notes(spill_path: &Path) {
    for what in ["about", "saved", "failures"] {
        let _ = std::fs::remove_file(beside(spill_path, what));
    }
}

/// What the file of a recording holds.
#[derive(Debug, Default)]
pub(super) struct SpillContents {
    /// Its intact pieces, in the order they were recorded in.
    pub(super) pieces: Vec<SpillPart>,
    /// When the last picture in them ends, on the clock of the time stamps.
    pub(super) end_us: i64,
    /// There is damage in it, and more than the piece that was being written when the PC
    /// went down.
    pub(super) damaged: bool,
    /// How much footage that cost, as far as it can be told.
    pub(super) lost_ms: u64,
    /// Why reading ended early, when that says nothing about the footage: the drive does
    /// not answer any more. There may be more after this point. Marked [`SpillReadFailure`].
    pub(super) read_failure: Option<anyhow::Error>,
}

/// The largest piece there is; the readers refuse anything larger.
const LARGEST_PIECE_BYTES: u64 = 256 << 20;
/// How much is read at a time when the next intact piece is looked for, and how much is
/// skipped at a spot that the drive cannot read.
const SEARCH_STEP: usize = 1 << 20;
/// After so many of those the drive is at fault and not a spot on it.
const MOST_BAD_SPOTS: u32 = 8;

/// The spots of a file that the drive could not read.
#[derive(Default)]
struct BadSpots {
    count: u32,
    /// Why, when no intact piece was found after the last one.
    since_last_piece: Option<std::io::Error>,
}

/// Reads a recording from beginning to end and says what is in it. An error only when the
/// file cannot be opened. As soon as `is_over` it stops where it is.
pub(super) fn look_into_spill(spill_path: &Path, is_over: &dyn Fn() -> bool) -> Result<SpillContents> {
    let mut file = File::open(spill_path)
        .with_context(|| format!("Could not open the recording {}", spill_path.display()))?;
    let len = file.metadata()?.len();
    Ok(look_through(&mut file, len, is_over))
}

/// Goes from piece to piece, and past what is damaged: each one begins with a mark and its
/// length and ends with a checksum, so the next intact one can be told from everything else.
pub(super) fn look_through(
    file: &mut (impl Read + Seek),
    len: u64,
    is_over: &dyn Fn() -> bool,
) -> SpillContents {
    let mut found = SpillContents::default();
    let (mut intact_bytes, mut intact_us, mut largest) = (0u64, 0i64, 0u64);
    // Damage that no time stamps around it say the length of.
    let mut unknown_bytes = 0;
    let mut damaged_from = None;
    let mut lost_us = 0;
    let mut bad = BadSpots::default();
    let mut at = 0;
    while at < len && !is_over() {
        // Tried twice, because a drive can stumble.
        let here = read_piece(file, at, len).or_else(|_| read_piece(file, at, len));
        let here = here.unwrap_or_else(|e| {
            bad.since_last_piece = Some(e);
            None
        });
        if let Some((piece, size)) = here {
            let (begins_us, ends_us) = pictures_of(&piece);
            if let Some(from) = damaged_from.take() {
                found.damaged = true;
                if found.pieces.is_empty() {
                    unknown_bytes += at - from;
                } else {
                    lost_us += begins_us.saturating_sub(found.end_us).max(0);
                }
            }
            found.pieces.push(SpillPart {
                first_gop: found.pieces.len(),
                gops: 1,
                offset: at,
            });
            found.end_us = ends_us;
            intact_us += ends_us.saturating_sub(begins_us).max(0);
            intact_bytes += size;
            largest = largest.max(size);
            at += size;
            bad.since_last_piece = None;
            continue;
        }
        damaged_from.get_or_insert(at);
        match next_piece(file, at + 1, len, &mut bad, is_over) {
            Some(next) => at = next,
            None => break,
        }
    }
    // No piece was found after a spot that cannot be read: nobody knows what is there.
    found.read_failure = bad.since_last_piece.map(|e| {
        anyhow::Error::new(e).context("Could not read all of the recording").context(SpillReadFailure)
    });
    if let (Some(from), None) = (damaged_from, &found.read_failure) {
        // One piece is cut short whenever the PC goes down while it records.
        let one_piece = if largest > 0 { 2 * largest } else { LARGEST_PIECE_BYTES };
        if len - from > one_piece {
            found.damaged = true;
            unknown_bytes += len - from;
        }
    }
    if intact_bytes > 0 {
        let us = i128::from(unknown_bytes) * i128::from(intact_us) / i128::from(intact_bytes);
        lost_us = lost_us.saturating_add(us as i64);
    }
    found.lost_ms = (lost_us / 1000) as u64;
    found
}

/// From when to when there are pictures. A piece can be closed long after its last one.
fn pictures_of(piece: &GopChunk) -> (i64, i64) {
    match (piece.video_packets.first(), piece.video_packets.last()) {
        (Some(first), Some(last)) => (first.pts_us, last.pts_us.saturating_add(last.duration_us)),
        _ => (piece.start_pts_us, piece.end_pts_us),
    }
}

/// The piece that begins at `at`, with its size. `None`: there is no intact one.
fn read_piece(
    file: &mut (impl Read + Seek),
    at: u64,
    len: u64,
) -> std::io::Result<Option<(GopChunk, u64)>> {
    let mut head = [0u8; 8];
    if len - at < head.len() as u64 {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(at))?;
    file.read_exact(&mut head)?;
    let size = u64::from(u32::from_le_bytes([head[4], head[5], head[6], head[7]]));
    if head[..4] != PIECE_BEGINS_WITH || !(16..=LARGEST_PIECE_BYTES.min(len - at)).contains(&size) {
        return Ok(None);
    }
    let mut record = vec![0u8; size as usize];
    record[..8].copy_from_slice(&head);
    file.read_exact(&mut record[8..])?;
    Ok(GopChunk::decode_binary(&record).ok().map(|piece| (piece, size)))
}

const PIECE_BEGINS_WITH: [u8; 4] = *b"LGOP";

/// Where the next piece may begin, from `from` on. `None`: there is none, or the drive does
/// not answer any more.
fn next_piece(
    file: &mut (impl Read + Seek),
    from: u64,
    len: u64,
    bad: &mut BadSpots,
    is_over: &dyn Fn() -> bool,
) -> Option<u64> {
    let mut step = vec![0u8; SEARCH_STEP];
    let mut at = from;
    while len.saturating_sub(at) >= PIECE_BEGINS_WITH.len() as u64 && !is_over() {
        let size = (len - at).min(SEARCH_STEP as u64) as usize;
        let read = file
            .seek(SeekFrom::Start(at))
            .and_then(|_| file.read_exact(&mut step[..size]));
        match read {
            Ok(()) => {
                let mut places = step[..size].windows(PIECE_BEGINS_WITH.len());
                if let Some(place) = places.position(|bytes| bytes == PIECE_BEGINS_WITH) {
                    return Some(at + place as u64);
                }
                // One may begin in the last bytes of this step.
                at += size as u64 - (PIECE_BEGINS_WITH.len() as u64 - 1);
            }
            Err(e) => {
                bad.count += 1;
                bad.since_last_piece = Some(e);
                if bad.count >= MOST_BAD_SPOTS {
                    return None;
                }
                at += size as u64;
            }
        }
    }
    None
}

/// Reads the pieces of a recording from number `from` on. `parts` says where they are: the
/// ones the recording was made of, or the intact ones that [`look_into_spill`] has found.
pub(super) fn pieces_from<'a>(
    spill_path: &'a Path,
    parts: &'a [SpillPart],
    from: usize,
) -> Result<SpillPieces<'a>> {
    let holds = |part: &SpillPart| (part.first_gop..part.first_gop + part.gops).contains(&from);
    let part = parts.iter().position(holds).context("The recording has no such piece")?;
    let mut pieces = SpillPieces {
        spill_path,
        parts: &parts[part..],
        open: None,
    };
    for _ in parts[part].first_gop..from {
        pieces.next().context("The recording ends too early")??;
    }
    Ok(pieces)
}

pub(super) struct SpillPieces<'a> {
    spill_path: &'a Path,
    /// The parts that have not been begun.
    parts: &'a [SpillPart],
    /// The one being read, and how many of its pieces are to come.
    open: Option<(GopSpillIter, usize)>,
}

impl Iterator for SpillPieces<'_> {
    type Item = Result<GopChunk>;

    fn next(&mut self) -> Option<Self::Item> {
        let (records, left) = match &mut self.open {
            Some((records, left)) if *left > 0 => (records, left),
            open => {
                let (part, rest) = self.parts.split_first()?;
                self.parts = rest;
                match GopSpillIter::open_at(self.spill_path, part.offset) {
                    Ok(records) => {
                        let (records, left) = open.insert((records, part.gops));
                        (records, left)
                    }
                    Err(e) => return Some(Err(e)),
                }
            }
        };
        *left -= 1;
        // All of them were there a moment ago. Taking this for the end of the recording
        // would cut the clip short without a word.
        let ended = || Some(Err(anyhow!("The recording's file has become shorter")));
        records.next().or_else(ended)
    }
}
