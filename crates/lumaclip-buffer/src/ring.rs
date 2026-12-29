use crate::replay::{clips_of_a_replay, whole_ms, PieceInfo, ReplayNotes, StreamFormat};
use anyhow::{anyhow, Context, Result};
use lumaclip_core::{
    ClipCatalog, ColorSpaceEpoch, HdrLightStats, HighlightMarker, RingStorageMode, VideoCodec,
};
use parking_lot::{Condvar, Mutex};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{BufReader, BufWriter, ErrorKind, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const SUPERBLOCK_SIZE: u64 = 64;
const SUPERBLOCK_MAGIC: &[u8; 8] = b"LUMA_RNG";
const SUPERBLOCK_VERSION: u32 = 1;
const MIN_RING_CAPACITY_BYTES: u64 = 64 * 1024 * 1024;
const MAX_GOP_HEADER_BYTES: usize = 4 * 1024 * 1024;
const MAX_GOP_RECORD_BYTES: usize = 256 * 1024 * 1024;
/// Records go to the disk in steps of this size.
const WRITE_STEP_BYTES: usize = 1024 * 1024;
/// The ring keeps this much more footage than a full replay needs, so that a replay is still
/// complete when the oldest piece goes.
const SPARE_FOOTAGE_US: i64 = 4_000_000;

#[cfg(windows)]
extern "system" {
    fn GetDiskFreeSpaceExW(
        lpDirectoryName: *const u16,
        lpFreeBytesAvailableToCaller: *mut u64,
        lpTotalNumberOfBytes: *mut u64,
        lpTotalNumberOfFreeBytes: *mut u64,
    ) -> i32;
}

/// IEEE 802.3 CRC32 lookup table (polynomial 0xEDB88320), one byte at a time. This is
/// the definition of the checksum the ring and the recording files carry; the tests hold
/// [`crc32_ieee`] to it.
#[cfg(test)]
const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u32;
        let mut j = 0;
        while j < 8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
            j += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

/// The checksum of a GOP record (IEEE 802.3 CRC32, as in zip and PNG).
///
/// Every GOP is checksummed when it is written and again when it is read back. A loop that
/// handles one byte per step manages about 250 MB a second: more than a second for a
/// two-minute replay at 20 Mbps. `crc32fast` computes the same value with the processor's
/// carry-less multiply, many times faster.
#[inline]
pub fn crc32_ieee(data: &[u8]) -> u32 {
    crc32fast::hash(data)
}

/// The checksum as it was first written: one table step per byte.
#[cfg(test)]
fn crc32_ieee_bytewise(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        let idx = ((crc ^ b as u32) & 0xFF) as usize;
        crc = (crc >> 8) ^ CRC32_TABLE[idx];
    }
    !crc
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredVideoPacket {
    pub data: Vec<u8>,
    pub pts_us: i64,
    pub duration_us: i64,
    pub is_keyframe: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredAudioPacket {
    pub track_index: u8,
    pub track_name: String,
    pub data: Vec<u8>,
    pub pts_us: i64,
    pub duration_us: i64,
}

/// A few seconds of the recording that can be decoded on their own: pictures starting with a
/// keyframe, the sound of all tracks, what was measured of the brightness, and the marks set.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GopChunk {
    pub gop_id: u64,
    pub start_pts_us: i64,
    pub end_pts_us: i64,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub codec: VideoCodec,
    pub color_epoch: ColorSpaceEpoch,
    pub hdr_stats: HdrLightStats,
    pub sequence_header: Vec<u8>,
    pub video_packets: Vec<StoredVideoPacket>,
    pub audio_packets: Vec<StoredAudioPacket>,
    pub markers: Vec<HighlightMarker>,
}

/// A piece the way it is stored, in the ring and in the file of a manual recording. Files
/// written by earlier versions have to open, so this layout stays as it is:
/// - `0..4`: `b"LGOP"`
/// - `4..8`: `total_len` (`u32` LE, entire record including 4-byte CRC32 footer)
/// - `8..12`: `hdr_len` (`u32` LE, `<= 4 MiB`)
/// - `12..12+hdr_len`: JSON header metadata
/// - `12+hdr_len..total_len-4`: sequence_header + video packet payloads + audio packet payloads
/// - `total_len-4..total_len`: IEEE CRC32 (`u32` LE) over `0..total_len-4`
struct Record<'a> {
    gop: &'a GopChunk,
    header: Vec<u8>,
    total_len: u32,
}

impl<'a> Record<'a> {
    fn of(gop: &'a GopChunk) -> Result<Self> {
        #[derive(Serialize)]
        struct GopHeader<'a> {
            gop_id: u64,
            start_pts_us: i64,
            end_pts_us: i64,
            width: u32,
            height: u32,
            fps: u32,
            codec: VideoCodec,
            color_epoch: ColorSpaceEpoch,
            hdr_stats: HdrLightStats,
            seq_len: u32,
            video_meta: Vec<(i64, i64, bool, u32)>,
            audio_meta: Vec<(u8, &'a str, i64, i64, u32)>,
            markers: &'a [HighlightMarker],
        }

        let mut video_meta = Vec::with_capacity(gop.video_packets.len());
        let mut payload_len: usize = gop.sequence_header.len();
        for p in &gop.video_packets {
            let plen = u32::try_from(p.data.len())
                .context("Video packet length exceeds u32::MAX")?;
            payload_len = payload_len
                .checked_add(p.data.len())
                .context("GOP payload length overflow")?;
            video_meta.push((p.pts_us, p.duration_us, p.is_keyframe, plen));
        }

        let mut audio_meta = Vec::with_capacity(gop.audio_packets.len());
        for p in &gop.audio_packets {
            let plen = u32::try_from(p.data.len())
                .context("Audio packet length exceeds u32::MAX")?;
            payload_len = payload_len
                .checked_add(p.data.len())
                .context("GOP payload length overflow")?;
            audio_meta.push((
                p.track_index,
                p.track_name.as_str(),
                p.pts_us,
                p.duration_us,
                plen,
            ));
        }

        let seq_len = u32::try_from(gop.sequence_header.len())
            .context("Sequence header length exceeds u32::MAX")?;

        let header = serde_json::to_vec(&GopHeader {
            gop_id: gop.gop_id,
            start_pts_us: gop.start_pts_us,
            end_pts_us: gop.end_pts_us,
            width: gop.width,
            height: gop.height,
            fps: gop.fps,
            codec: gop.codec,
            color_epoch: gop.color_epoch,
            hdr_stats: gop.hdr_stats,
            seq_len,
            video_meta,
            audio_meta,
            markers: &gop.markers,
        })?;
        if header.len() > MAX_GOP_HEADER_BYTES {
            return Err(anyhow!(
                "GOP header size {} exceeds 4 MiB bound",
                header.len()
            ));
        }

        let total_len = 12usize
            .checked_add(header.len())
            .and_then(|v| v.checked_add(payload_len))
            .and_then(|v| v.checked_add(4))
            .context("GOP record total length overflow")?;
        // The readers refuse a longer one, and could not get past it to what follows.
        if total_len > MAX_GOP_RECORD_BYTES {
            return Err(anyhow!("GOP record of {total_len} bytes exceeds the 256 MiB bound"));
        }
        Ok(Self {
            gop,
            header,
            total_len: total_len as u32,
        })
    }

    /// The packets go to `out` one by one: a piece can be 50 MB, and gathering it in one
    /// buffer first would copy all of it.
    fn write_to(&self, out: &mut impl Write) -> std::io::Result<()> {
        let mut checksum = crc32fast::Hasher::new();
        let mut put = |bytes: &[u8]| {
            checksum.update(bytes);
            out.write_all(bytes)
        };
        put(b"LGOP")?;
        put(&self.total_len.to_le_bytes())?;
        put(&(self.header.len() as u32).to_le_bytes())?;
        put(&self.header)?;
        put(&self.gop.sequence_header)?;
        for vp in &self.gop.video_packets {
            put(&vp.data)?;
        }
        for ap in &self.gop.audio_packets {
            put(&ap.data)?;
        }
        out.write_all(&checksum.finalize().to_le_bytes())
    }

    /// Writes the record into `file`, in large steps.
    fn write_at(&self, mut file: &File, offset: u64) -> std::io::Result<()> {
        file.seek(SeekFrom::Start(offset))?;
        let mut out = BufWriter::with_capacity(WRITE_STEP_BYTES, file);
        let result = self.write_to(&mut out).and_then(|()| out.flush());
        // After an error the buffer still holds data, and dropping it would write that data
        // after all, wherever the file stands by then.
        let _ = out.into_parts();
        result
    }
}

impl GopChunk {
    pub fn decode_binary(buf: &[u8]) -> Result<Self> {
        if buf.len() < 16 || &buf[..4] != b"LGOP" {
            return Err(anyhow!("Corrupt GOP record magic in circular ring"));
        }
        let total_len = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]) as usize;
        if total_len < 16 || total_len != buf.len() {
            return Err(anyhow!(
                "GOP record length mismatch: header declares {total_len} bytes, buffer is {} bytes",
                buf.len()
            ));
        }

        let payload_and_hdr_end = total_len - 4;
        let expected_crc = u32::from_le_bytes([
            buf[payload_and_hdr_end],
            buf[payload_and_hdr_end + 1],
            buf[payload_and_hdr_end + 2],
            buf[payload_and_hdr_end + 3],
        ]);
        let actual_crc = crc32_ieee(&buf[..payload_and_hdr_end]);
        if actual_crc != expected_crc {
            return Err(anyhow!(
                "GOP CRC32 corruption detected: expected 0x{expected_crc:08X}, computed 0x{actual_crc:08X}"
            ));
        }

        let hdr_len = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]) as usize;
        if hdr_len > MAX_GOP_HEADER_BYTES {
            return Err(anyhow!(
                "GOP header length {hdr_len} exceeds 4 MiB safety limit"
            ));
        }
        let hdr_end = 12usize
            .checked_add(hdr_len)
            .context("GOP header end overflow")?;
        if hdr_end > payload_and_hdr_end {
            return Err(anyhow!("Truncated GOP header in circular ring"));
        }

        #[derive(Deserialize)]
        struct GopHeaderOwned {
            gop_id: u64,
            start_pts_us: i64,
            end_pts_us: i64,
            width: u32,
            height: u32,
            fps: u32,
            codec: VideoCodec,
            color_epoch: ColorSpaceEpoch,
            hdr_stats: HdrLightStats,
            seq_len: u32,
            video_meta: Vec<(i64, i64, bool, u32)>,
            audio_meta: Vec<(u8, String, i64, i64, u32)>,
            markers: Vec<HighlightMarker>,
        }

        let header: GopHeaderOwned = serde_json::from_slice(&buf[12..hdr_end])?;
        let mut cursor = hdr_end;

        let seq_end = cursor
            .checked_add(header.seq_len as usize)
            .context("Sequence header end overflow")?;
        if seq_end > payload_and_hdr_end {
            return Err(anyhow!("Truncated sequence header in GOP"));
        }
        let sequence_header = buf[cursor..seq_end].to_vec();
        cursor = seq_end;

        let mut video_packets = Vec::with_capacity(header.video_meta.len());
        for (pts_us, duration_us, is_keyframe, len) in header.video_meta {
            let end = cursor
                .checked_add(len as usize)
                .context("Video packet end overflow")?;
            if end > payload_and_hdr_end {
                return Err(anyhow!("Truncated video packet in GOP"));
            }
            video_packets.push(StoredVideoPacket {
                data: buf[cursor..end].to_vec(),
                pts_us,
                duration_us,
                is_keyframe,
            });
            cursor = end;
        }

        let mut audio_packets = Vec::with_capacity(header.audio_meta.len());
        for (track_index, track_name, pts_us, duration_us, len) in header.audio_meta {
            let end = cursor
                .checked_add(len as usize)
                .context("Audio packet end overflow")?;
            if end > payload_and_hdr_end {
                return Err(anyhow!("Truncated audio packet in GOP"));
            }
            audio_packets.push(StoredAudioPacket {
                track_index,
                track_name,
                data: buf[cursor..end].to_vec(),
                pts_us,
                duration_us,
            });
            cursor = end;
        }

        if cursor != payload_and_hdr_end {
            return Err(anyhow!(
                "GOP payload byte count mismatch: parsed {cursor}, expected {payload_and_hdr_end}"
            ));
        }

        Ok(Self {
            gop_id: header.gop_id,
            start_pts_us: header.start_pts_us,
            end_pts_us: header.end_pts_us,
            width: header.width,
            height: header.height,
            fps: header.fps,
            codec: header.codec,
            color_epoch: header.color_epoch,
            hdr_stats: header.hdr_stats,
            sequence_header,
            video_packets,
            audio_packets,
            markers: header.markers,
        })
    }
}

/// One piece in the ring: what is known about it, and where its footage is.
#[derive(Clone)]
struct StoredPiece {
    info: PieceInfo,
    footage: Footage,
}

#[derive(Clone)]
enum Footage {
    /// A record in the ring file.
    InFile { offset: u64, len: u64 },
    InMemory(Arc<GopChunk>),
}

fn piece_memory_bytes(footage: &Footage) -> u64 {
    match footage {
        Footage::InFile { .. } => 0,
        Footage::InMemory(gop) => {
            let seq = gop.sequence_header.len() as u64;
            let video: u64 = gop.video_packets.iter().map(|p| p.data.len() as u64).sum();
            let audio: u64 = gop.audio_packets.iter().map(|p| p.data.len() as u64).sum();
            seq.saturating_add(video).saturating_add(audio)
        }
    }
}

/// The list of pieces. Its lock is held for microseconds: never while the disk is busy, and
/// never while footage is copied or freed.
#[derive(Default)]
struct RingIndex {
    /// Oldest first.
    pieces: VecDeque<StoredPiece>,
    /// How much footage they have together.
    footage_us: i64,
    /// Bytes held by in-memory pieces currently in the ring.
    footage_bytes: u64,
    /// The newest piece that was stored and the newest that could not be. Known even when
    /// the pieces themselves are gone.
    stored_id: Option<u64>,
    lost_id: Option<u64>,
    /// Footage that could not be stored since the last piece that was.
    lost_us: i64,
    failure: Option<String>,
    /// The ring file, open for reading. Every save gets a share of it, and what it holds
    /// stays readable to that save when the recorder deletes or replaces the file.
    file: Option<Arc<File>>,
    orders: Vec<Order>,
}

/// A save that waits for the last piece of its footage.
struct Order {
    last_gop: Option<u64>,
    replay_us: i64,
    replay: Arc<Mutex<Option<ReplaySnapshot>>>,
}

impl RingIndex {
    fn add(&mut self, piece: StoredPiece) {
        self.footage_us += piece.info.footage_us();
        self.footage_bytes = self.footage_bytes.saturating_add(piece_memory_bytes(&piece.footage));
        self.pieces.push_back(piece);
    }

    fn drop_oldest(&mut self) -> Option<StoredPiece> {
        let oldest = self.pieces.pop_front()?;
        self.footage_us -= oldest.info.footage_us();
        self.footage_bytes = self.footage_bytes.saturating_sub(piece_memory_bytes(&oldest.footage));
        Some(oldest)
    }

    /// Takes out what a replay of `replay_us` no longer reaches, with a little to spare, and
    /// enforces `max_ram_bytes` while always keeping at least the newest piece.
    fn drop_surplus(
        &mut self,
        replay_us: i64,
        max_ram_bytes: Option<u64>,
    ) -> (Vec<StoredPiece>, bool) {
        let mut surplus = Vec::new();
        while let Some(oldest) = self.pieces.front() {
            if self.footage_us - oldest.info.footage_us() < replay_us + SPARE_FOOTAGE_US {
                break;
            }
            surplus.extend(self.drop_oldest());
        }
        let mut evicted_for_ram = false;
        while max_ram_bytes.is_some_and(|cap| self.footage_bytes > cap) && self.pieces.len() > 1 {
            surplus.extend(self.drop_oldest());
            evicted_for_ram = true;
        }
        (surplus, evicted_for_ram)
    }

    /// See [`clips_of_a_replay`].
    fn clips(&self, replay_us: i64) -> Vec<(Range<usize>, ReplayNotes)> {
        let pieces: Vec<PieceInfo> = self.pieces.iter().map(|p| p.info).collect();
        clips_of_a_replay(&pieces, replay_us)
    }

    fn replay(&self, replay_us: i64) -> ReplaySnapshot {
        let mut clips = self.clips(replay_us).into_iter().map(|(pieces, notes)| ReplaySnapshot {
            notes,
            before: Vec::new(),
            pieces: self.pieces.range(pieces).cloned().collect(),
            file: self.file.clone(),
        });
        let mut replay = clips.next().unwrap_or_default();
        replay.before = clips.collect();
        if let Some(oldest) = replay.before.last() {
            replay.notes.left_out = oldest.notes.left_out;
        }
        replay.notes.lost_at_end_ms = whole_ms(self.lost_us);
        replay
    }

    /// Hands their footage to the saves whose last piece is through, stored or lost. To
    /// `all` of them when the footage is about to go.
    fn serve_orders(&mut self, all: bool) {
        let through = self.stored_id.max(self.lost_id);
        for n in (0..self.orders.len()).rev() {
            if all || through >= self.orders[n].last_gop {
                let order = self.orders.swap_remove(n);
                *order.replay.lock() = Some(self.replay(order.replay_us));
            }
        }
    }
}

/// What the writer and the readers of a ring share.
struct RingShared {
    index: Mutex<RingIndex>,
    /// Rung when a piece was stored or could not be, and when the ring was cleared.
    changed: Condvar,
    /// The length of a full replay.
    replay_us: i64,
    /// Optional byte ceiling for in-memory rings.
    max_ram_bytes: Option<u64>,
    /// Disk-space limit determined when opening the ring.
    static_limited_to_secs: Option<u32>,
    /// Less than the length asked for when the drive or memory ceiling cannot hold all of it.
    /// `u32::MAX` means no active limit.
    limited_to_secs: AtomicU32,
    // Shown while recording. The thread that captures the frames asks for these, and it must
    // not have to wait for a lock.
    saveable_secs: AtomicU32,
    failed_writes: AtomicU32,
    file_bytes: AtomicU64,
}

impl RingShared {
    /// To be called after every change to the list of pieces.
    fn recount(&self, index: &RingIndex) {
        let footage_ms: u64 = index.clips(self.replay_us).iter().map(|(_, notes)| notes.footage_ms).sum();
        let secs = if index.pieces.is_empty() { 0 } else { ((footage_ms + 500) / 1000).max(1) };
        self.saveable_secs.store(secs as u32, Ordering::Relaxed);
    }
}

/// The file of a ring that is kept on the disk: a fixed size, written round and round.
struct RingFile {
    path: PathBuf,
    file: File,
    capacity_bytes: u64,
    /// Where the next record goes.
    cursor: u64,
}

impl RingFile {
    /// Writes a piece over the oldest ones.
    fn store(&mut self, gop: &GopChunk, shared: &RingShared) -> Result<Footage> {
        let record = Record::of(gop)?;
        let len = u64::from(record.total_len);
        if SUPERBLOCK_SIZE + len > self.capacity_bytes {
            // The ring is only ever this small when the drive had no room for a larger one.
            return Err(anyhow::Error::new(std::io::Error::from(ErrorKind::StorageFull)).context(
                format!("GOP of {len} bytes in a ring of {} bytes", self.capacity_bytes),
            ));
        }
        let wraps = self.cursor + len > self.capacity_bytes;
        let offset = if wraps { SUPERBLOCK_SIZE } else { self.cursor };

        // The pieces that are about to be written over go first: a save that starts now must
        // not count on them. One that is already running notices when it reads them.
        {
            let mut index = shared.index.lock();
            while let Some(Footage::InFile { offset: at, len: size }) =
                index.pieces.front().map(|p| &p.footage)
            {
                let left_behind = wraps && *at >= self.cursor;
                let written_over = *at < offset + len && at + size > offset;
                if !left_behind && !written_over {
                    break;
                }
                index.drop_oldest();
            }
        }

        record
            .write_at(&self.file, offset)
            .context("Failed to write to the ring file")?;
        self.cursor = offset + len;
        Ok(Footage::InFile { offset, len })
    }
}

/// Stores the footage. Lives on a thread of its own, because a disk can keep it waiting.
pub struct RingWriter {
    shared: Arc<RingShared>,
    /// `None`: the ring is kept in memory.
    file: Option<RingFile>,
}

/// Looks at the ring from any thread (`Clone + Send + Sync`), without ever waiting for the
/// writer's disk.
#[derive(Clone)]
pub struct RingSnapshotter {
    mode: RingStorageMode,
    shared: Arc<RingShared>,
}

/// Free bytes available to the current user on the volume holding `dir`, if it can be queried.
pub fn free_space_bytes(dir: &Path) -> Option<u64> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let mut wide: Vec<u16> = dir.as_os_str().encode_wide().collect();
        wide.push(0);
        let mut free_avail: u64 = 0;
        let mut total_bytes: u64 = 0;
        let mut total_free: u64 = 0;
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                wide.as_ptr(),
                &mut free_avail,
                &mut total_bytes,
                &mut total_free,
            )
        };
        (ok != 0).then_some(free_avail)
    }
    #[cfg(not(windows))]
    {
        let _ = dir;
        None
    }
}

/// Opens a ring that holds a replay of `max_duration_secs`: the writer for the thread that
/// stores the footage, and the handle everybody else looks at it with.
///
/// On the disk it is a file of a fixed size at `ring_path`. One that is there from before is
/// deleted, also when a save is still reading it: that save keeps what it needs.
pub fn open_split(
    mode: RingStorageMode,
    ring_path: &Path,
    max_duration_secs: u32,
    max_bitrate_kbps: u32,
) -> Result<(RingWriter, RingSnapshotter)> {
    open_split_with_ram_limit(mode, ring_path, max_duration_secs, max_bitrate_kbps, None)
}

/// Like [`open_split`], but applies an optional `max_ram_bytes` ceiling when `mode` is
/// [`RingStorageMode::RamOnly`]. Ignored for disk-backed rings.
pub fn open_split_with_ram_limit(
    mode: RingStorageMode,
    ring_path: &Path,
    max_duration_secs: u32,
    max_bitrate_kbps: u32,
    max_ram_bytes: Option<u64>,
) -> Result<(RingWriter, RingSnapshotter)> {
    if mode == RingStorageMode::RamOnly {
        return Ok(ring_of(mode, max_duration_secs, None, max_ram_bytes, None));
    }
    let folder = match ring_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => {
            std::fs::create_dir_all(parent)?;
            parent
        }
        _ => Path::new("."),
    };
    let (path, file) = create_ring_file(ring_path)?;

    // Asked after the ring from before is deleted, so that it does not count as used space.
    let free_bytes = free_space_bytes(folder);
    let RingSize {
        capacity_bytes,
        limited_to_secs,
    } = ring_size(max_duration_secs, max_bitrate_kbps, free_bytes);
    if let Some(secs) = limited_to_secs {
        tracing::warn!(
            "Low disk space ({} MB free): the ring gets {} MB, enough for about {secs}s of {max_duration_secs}s",
            free_bytes.unwrap_or(0) / (1024 * 1024),
            capacity_bytes / (1024 * 1024),
        );
    }

    let file = prepare_ring_file(path, file, capacity_bytes)?;
    tracing::info!(
        "Pre-allocated circular disk ring at {} ({} MB, {}s window)",
        file.0.path.display(),
        capacity_bytes / (1024 * 1024),
        max_duration_secs
    );
    Ok(ring_of(mode, max_duration_secs, limited_to_secs, None, Some(file)))
}

fn ring_of(
    mode: RingStorageMode,
    max_duration_secs: u32,
    limited_to_secs: Option<u32>,
    max_ram_bytes: Option<u64>,
    file: Option<(RingFile, File)>,
) -> (RingWriter, RingSnapshotter) {
    let (file, reader) = file.unzip();
    let effective_ram_limit = (mode == RingStorageMode::RamOnly)
        .then_some(max_ram_bytes)
        .flatten();
    let shared = Arc::new(RingShared {
        index: Mutex::new(RingIndex {
            file: reader.map(Arc::new),
            ..RingIndex::default()
        }),
        changed: Condvar::new(),
        replay_us: i64::from(max_duration_secs) * 1_000_000,
        max_ram_bytes: effective_ram_limit,
        static_limited_to_secs: limited_to_secs,
        limited_to_secs: AtomicU32::new(limited_to_secs.unwrap_or(u32::MAX)),
        saveable_secs: AtomicU32::new(0),
        failed_writes: AtomicU32::new(0),
        file_bytes: AtomicU64::new(file.as_ref().map_or(0, |f| f.capacity_bytes)),
    });
    let writer = RingWriter {
        shared: Arc::clone(&shared),
        file,
    };
    (writer, RingSnapshotter { mode, shared })
}

#[derive(Debug, PartialEq, Eq)]
struct RingSize {
    capacity_bytes: u64,
    limited_to_secs: Option<u32>,
}

/// Room for the whole length at the highest bitrate and a third more, at least 64 MB; but no
/// more than 80% of what is free, so that the drive is not filled to the brim.
fn ring_size(max_duration_secs: u32, max_bitrate_kbps: u32, free_bytes: Option<u64>) -> RingSize {
    let bytes_per_sec = (max_bitrate_kbps as u64 + 1024) * 1000 / 8;
    let replay_bytes = (max_duration_secs as u64).saturating_mul(bytes_per_sec);
    let wanted_bytes = (replay_bytes.saturating_mul(135) / 100).max(MIN_RING_CAPACITY_BYTES);
    let capacity_bytes = match free_bytes {
        Some(free) => wanted_bytes.min((free / 100 * 80).max(MIN_RING_CAPACITY_BYTES)),
        None => wanted_bytes,
    };
    // Two pieces of three seconds do not count: the one that is being written over, and what
    // stays empty at the end of the file because the next piece does not fit there.
    let secs = (capacity_bytes / bytes_per_sec).saturating_sub(6);
    let too_small = capacity_bytes < wanted_bytes && secs < max_duration_secs as u64;
    RingSize {
        capacity_bytes,
        limited_to_secs: too_small.then_some(secs as u32),
    }
}

/// `ring.luma`, then `ring-1.luma` and so on. The others are only used while the first name
/// is taken.
fn ring_file_names(ring_path: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    let part = |p: Option<&std::ffi::OsStr>| p.unwrap_or_default().to_string_lossy().into_owned();
    let (stem, extension) = (part(ring_path.file_stem()), part(ring_path.extension()));
    std::iter::once(ring_path.to_path_buf())
        .chain((1..4).map(move |n| ring_path.with_file_name(format!("{stem}-{n}.{extension}"))))
}

/// Deletes what is left of a ring at `ring_path`. A ring deletes its own file; there is only
/// something left after a power cut, or from a version that did not do that.
pub fn delete_ring_files(ring_path: &Path) {
    for path in ring_file_names(ring_path) {
        let _ = std::fs::remove_file(path);
    }
}

/// Makes an empty file for a new ring.
///
/// A save may still be reading the ring from before. Its footage stays readable to that save,
/// but its name may not be free again until the save is done: then the new ring gets the
/// next one.
fn create_ring_file(ring_path: &Path) -> Result<(PathBuf, File)> {
    delete_ring_files(ring_path);
    let mut options = OpenOptions::new();
    options.create_new(true).read(true).write(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Windows deletes the file when the last one who has it open lets go of it. That is
        // the case after a crash too.
        const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
        options.custom_flags(FILE_FLAG_DELETE_ON_CLOSE);
    }
    let mut first_error = None;
    for path in ring_file_names(ring_path) {
        match options.open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(e) => first_error = first_error.or(Some(e)),
        }
    }
    let error = first_error.map_or_else(|| anyhow!("no name left for it"), anyhow::Error::new);
    Err(error.context(format!("Failed to create the ring file {}", ring_path.display())))
}

/// Gives the new file its size and opens it a second time for the readers: with one handle
/// for both, a save that reads would keep the writer waiting.
fn prepare_ring_file(path: PathBuf, mut file: File, capacity_bytes: u64) -> Result<(RingFile, File)> {
    let mut superblock = [0u8; SUPERBLOCK_SIZE as usize];
    superblock[0..8].copy_from_slice(SUPERBLOCK_MAGIC);
    superblock[8..12].copy_from_slice(&SUPERBLOCK_VERSION.to_le_bytes());
    superblock[16..24].copy_from_slice(&capacity_bytes.to_le_bytes());
    let reader = file
        .set_len(capacity_bytes)
        .and_then(|()| file.write_all(&superblock))
        .and_then(|()| File::open(&path))
        .context("Failed to pre-allocate circular ring file")?;
    let ring = RingFile {
        path,
        file,
        capacity_bytes,
        cursor: SUPERBLOCK_SIZE,
    };
    Ok((ring, reader))
}

impl RingWriter {
    /// Stores one piece. An error means that this piece is lost; the next one may work
    /// again. The readers see the failure too ([`RingSnapshotter::failed_writes`]).
    pub fn push_gop(&mut self, gop: impl Into<Arc<GopChunk>>) -> Result<()> {
        let gop = gop.into();
        let info = PieceInfo::of(&gop);
        let stored = match &mut self.file {
            Some(ring) => ring.store(&gop, &self.shared).map_err(|e| {
                let why = why_not_written(&e, &ring.path);
                (e, why)
            }),
            None => Ok(Footage::InMemory(gop)),
        };

        let shared = &*self.shared;
        let mut surplus = Vec::new();
        let mut evicted_for_ram = false;
        let result = {
            let mut index = shared.index.lock();
            let result = match stored {
                Ok(footage) => {
                    index.add(StoredPiece { info, footage });
                    (surplus, evicted_for_ram) =
                        index.drop_surplus(shared.replay_us, shared.max_ram_bytes);
                    index.stored_id = Some(info.gop_id);
                    index.lost_us = 0;
                    index.failure = None;
                    shared.failed_writes.store(0, Ordering::Relaxed);
                    Ok(())
                }
                Err((e, why)) => {
                    index.lost_id = Some(info.gop_id);
                    index.lost_us += info.footage_us();
                    index.failure = Some(why);
                    shared.failed_writes.fetch_add(1, Ordering::Relaxed);
                    Err(e)
                }
            };
            index.serve_orders(false);
            shared.recount(&index);
            if result.is_ok() {
                let target = (shared.replay_us / 1_000_000) as u32;
                let secs = shared.saveable_secs.load(Ordering::Relaxed);
                if evicted_for_ram {
                    let limit = if secs < target {
                        secs
                    } else {
                        shared.static_limited_to_secs.unwrap_or(u32::MAX)
                    };
                    shared.limited_to_secs.store(limit, Ordering::Relaxed);
                } else if shared.max_ram_bytes.is_some() && secs >= target {
                    shared.limited_to_secs.store(
                        shared.static_limited_to_secs.unwrap_or(u32::MAX),
                        Ordering::Relaxed,
                    );
                }
            }
            result
        };
        shared.changed.notify_all();
        // Only now that the lock is free: in memory these are megabytes to hand back.
        drop(surplus);
        result
    }

    /// Another game begins: nothing that was stored until now may get into a replay any
    /// more, except into those that were ordered before. To be called right before the first
    /// piece of the new game.
    pub fn begin_session(&mut self) {
        self.clear();
    }

    /// Forgets everything, except what was ordered before. A ring in memory gives that
    /// memory back to Windows.
    pub fn clear(&mut self) {
        let mut index = self.shared.index.lock();
        index.serve_orders(true);
        index.footage_us = 0;
        index.footage_bytes = 0;
        index.lost_us = 0;
        let pieces = std::mem::take(&mut index.pieces);
        self.shared.limited_to_secs.store(
            self.shared.static_limited_to_secs.unwrap_or(u32::MAX),
            Ordering::Relaxed,
        );
        self.shared.recount(&index);
        drop(index);
        self.shared.changed.notify_all();
        // In memory this is the whole replay: freed without the lock.
        drop(pieces);
    }

    /// Closes the ring and deletes its file: the last minutes must not stay on the disk when
    /// nobody records any more. A save that still needs them keeps them, and the file goes
    /// when that save is done. Simply dropping the writer does the same.
    pub fn discard(self) {}
}

impl Drop for RingWriter {
    fn drop(&mut self) {
        self.clear();
        self.shared.file_bytes.store(0, Ordering::Relaxed);
        // The snapshotters may live on. They must not keep the file open.
        let _reader = self.shared.index.lock().file.take();
    }
}

impl RingSnapshotter {
    /// Seconds of footage a save of the whole length would really hold right now: what
    /// [`Self::snapshot`] would hand out in all its clips, without the breaks in them. Never
    /// waits.
    pub fn saveable_secs(&self) -> u32 {
        self.shared.saveable_secs.load(Ordering::Relaxed)
    }

    /// How many pieces in a row could not be stored: 0 as long as the last one was. The
    /// footage from before is still there meanwhile, but it gets older. Never waits.
    pub fn failed_writes(&self) -> u32 {
        self.shared.failed_writes.load(Ordering::Relaxed)
    }

    /// Why the last piece could not be stored, in words for the user.
    pub fn failure(&self) -> Option<String> {
        self.shared.index.lock().failure.clone()
    }

    /// How many seconds fit for certain, when the drive has too little free space or an
    /// in-memory ring hits its byte ceiling before reaching the length that was asked for.
    pub fn limited_to_secs(&self) -> Option<u32> {
        match self.shared.limited_to_secs.load(Ordering::Relaxed) {
            u32::MAX => None,
            secs => Some(secs),
        }
    }

    /// Size of the ring file. Never waits.
    pub fn disk_footprint_mb(&self) -> f32 {
        self.shared.file_bytes.load(Ordering::Relaxed) as f32 / (1024.0 * 1024.0)
    }

    /// The backend this ring really uses. It can differ from the configured storage mode when
    /// the disk ring could not be opened and the recorder fell back to RAM.
    pub fn mode(&self) -> RingStorageMode {
        self.mode
    }

    /// The newest `secs` seconds of footage as they are now, and what the user should know
    /// about them. Copies no footage: the recorder goes on, and [`ReplaySnapshot::read`]
    /// fetches the pieces when they are needed.
    pub fn snapshot(&self, secs: u32) -> ReplaySnapshot {
        self.shared.index.lock().replay(i64::from(secs) * 1_000_000)
    }

    /// Orders the replay for a save: the newest `secs` seconds up to and including GOP
    /// `last_gop`, which may still be on its way to the disk (`None`: as it is now).
    ///
    /// To be called when the user saves, by the thread that sends the pieces off. Whatever
    /// comes after that (another game, [`RingWriter::clear`], [`RingWriter::discard`]) does
    /// not take the footage from this save any more. Never waits.
    pub fn order_replay(&self, secs: u32, last_gop: Option<u64>) -> ReplayOrder {
        let order = ReplayOrder {
            shared: Arc::clone(&self.shared),
            replay_us: i64::from(secs) * 1_000_000,
            replay: Arc::default(),
        };
        let mut index = self.shared.index.lock();
        index.orders.push(Order {
            last_gop,
            replay_us: order.replay_us,
            replay: Arc::clone(&order.replay),
        });
        index.serve_orders(false);
        drop(index);
        order
    }
}

/// A replay that was ordered with [`RingSnapshotter::order_replay`].
pub struct ReplayOrder {
    shared: Arc<RingShared>,
    replay_us: i64,
    replay: Arc<Mutex<Option<ReplaySnapshot>>>,
}

impl ReplayOrder {
    /// Waits until the last piece is stored or lost, and hands out the footage. When that
    /// takes longer than `timeout` (a slow disk, or the piece never arrived), it is what the
    /// ring holds by then.
    pub fn wait(self, timeout: Duration) -> ReplaySnapshot {
        let deadline = Instant::now() + timeout;
        let mut index = self.shared.index.lock();
        let waiting = |_: &mut RingIndex| self.replay.lock().is_none();
        self.shared.changed.wait_while_until(&mut index, waiting, deadline);
        let replay = self.replay.lock().take();
        replay.unwrap_or_else(|| {
            tracing::warn!(
                "The newest footage was not in the replay buffer within {} ms; saving what is there",
                timeout.as_millis()
            );
            index.replay(self.replay_us)
        })
    }
}

/// The footage of one replay, as it was when the snapshot was taken.
#[derive(Default)]
pub struct ReplaySnapshot {
    pub notes: ReplayNotes,
    /// What was recorded before that within the length asked for, in another picture size or
    /// other colours. One file cannot hold both, so each of these is a clip of its own. The
    /// newest first.
    pub before: Vec<ReplaySnapshot>,
    pieces: Vec<StoredPiece>,
    file: Option<Arc<File>>,
}

impl ReplaySnapshot {
    pub fn is_empty(&self) -> bool {
        self.pieces.is_empty()
    }

    /// Number of pieces.
    pub fn len(&self) -> usize {
        self.pieces.len()
    }

    /// About how large a file with this footage is.
    pub fn size_bytes(&self) -> u64 {
        let size = |piece: &StoredPiece| match &piece.footage {
            Footage::InFile { len, .. } => *len,
            Footage::InMemory(gop) => {
                let video = gop.video_packets.iter().map(|p| p.data.len());
                let audio = gop.audio_packets.iter().map(|p| p.data.len());
                video.chain(audio).sum::<usize>() as u64
            }
        };
        self.pieces.iter().map(size).sum()
    }

    /// Reads the pieces, oldest first.
    pub fn read(&self) -> ReplayPieces<'_> {
        ReplayPieces {
            snapshot: self,
            next: 0,
            record: Vec::new(),
            read_any: false,
            unreadable_us: 0,
            first_error: None,
        }
    }
}

/// The pieces of a snapshot, one after another.
///
/// The recorder goes on writing to the ring file meanwhile and may have written over a
/// piece before it is read, or the drive fails. That costs the replay this piece and no
/// other. An error is only what comes when not a single one could be read.
pub struct ReplayPieces<'a> {
    snapshot: &'a ReplaySnapshot,
    next: usize,
    /// One buffer for the records of all pieces.
    record: Vec<u8>,
    read_any: bool,
    unreadable_us: i64,
    first_error: Option<anyhow::Error>,
}

impl ReplayPieces<'_> {
    /// How much footage could not be read so far.
    pub fn unreadable_ms(&self) -> u64 {
        whole_ms(self.unreadable_us)
    }

    fn load(&mut self, piece: &StoredPiece) -> Result<Arc<GopChunk>> {
        match &piece.footage {
            Footage::InMemory(gop) => Ok(Arc::clone(gop)),
            Footage::InFile { offset, len } => {
                let file = self.snapshot.file.as_ref().context("the ring file is closed")?;
                self.record.resize(*len as usize, 0);
                read_exact_at(file, &mut self.record, *offset)?;
                let gop = GopChunk::decode_binary(&self.record)?;
                // An intact record, but is it still the one from the snapshot?
                if gop.gop_id != piece.info.gop_id {
                    return Err(anyhow!("the recorder has written GOP {} over it", gop.gop_id));
                }
                Ok(Arc::new(gop))
            }
        }
    }
}

impl Iterator for ReplayPieces<'_> {
    type Item = Result<Arc<GopChunk>>;

    fn next(&mut self) -> Option<Self::Item> {
        while let Some(piece) = self.snapshot.pieces.get(self.next) {
            self.next += 1;
            match self.load(piece) {
                Ok(gop) => {
                    self.read_any = true;
                    return Some(Ok(gop));
                }
                Err(e) => {
                    self.unreadable_us += piece.info.footage_us();
                    if self.first_error.is_none() {
                        tracing::warn!("GOP {} is missing from the replay: {e:#}", piece.info.gop_id);
                        self.first_error = Some(e);
                    }
                }
            }
        }
        if self.read_any {
            return None;
        }
        let error = self.first_error.take()?;
        Some(Err(error.context("the replay could not be read")))
    }
}

/// Reads without moving a position that others share: several saves use one open file.
fn read_exact_at(file: &File, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        let mut done = 0;
        while done < buf.len() {
            match file.seek_read(&mut buf[done..], offset + done as u64)? {
                0 => return Err(std::io::ErrorKind::UnexpectedEof.into()),
                n => done += n,
            }
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        std::os::unix::fs::FileExt::read_exact_at(file, buf, offset)
    }
}

/// "Drive D:", or the name of the share for a folder on another computer.
pub fn drive_name(path: &Path) -> String {
    use std::path::{Component, Prefix};
    match path.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                format!("Drive {}:", letter.to_ascii_uppercase() as char)
            }
            _ => prefix.as_os_str().to_string_lossy().into_owned(),
        },
        _ => "The drive".into(),
    }
}

/// Why the file at `path` could not be written, in words for the user.
pub fn why_not_written(error: &anyhow::Error, path: &Path) -> String {
    let folder = path.parent().unwrap_or(path);
    let drive = drive_name(path);
    if ClipCatalog::offline_drive(folder).is_some() {
        return format!("{drive} is not connected.");
    }
    let kind = error
        .downcast_ref::<std::io::Error>()
        .map(std::io::Error::kind);
    match kind {
        // What a drive says when one file gets too large for it (4 GB on FAT32).
        Some(ErrorKind::StorageFull) if free_space_bytes(folder).is_some_and(|b| b > (1 << 30)) => {
            format!("{drive} cannot hold a file this large.")
        }
        Some(ErrorKind::FileTooLarge) => format!("{drive} cannot hold a file this large."),
        Some(ErrorKind::StorageFull) => format!("{drive} is full."),
        _ => format!("{drive} could not be written to ({}).", error.root_cause()),
    }
}

/// A stretch of a recording that fits into one clip. The next one begins where the recording
/// changed its picture size, frame rate, codec, HDR state or stream header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpillPart {
    /// Index of its first piece.
    pub first_gop: usize,
    pub gops: usize,
    /// Where it begins in the file, for [`GopSpillIter::open_at`].
    pub offset: u64,
}

/// Disk-spilled GOP sequence file for unbounded-duration manual recordings without RAM bloat.
/// Writes length-prefixed CRC32-verified `LGOP` records sequentially and streams them back on demand.
pub struct GopSpillFile {
    path: PathBuf,
    file: File,
    count: usize,
    /// Length of the whole records in the file.
    bytes: u64,
    format: Option<StreamFormat>,
    parts: Vec<SpillPart>,
}

impl GopSpillFile {
    pub fn create(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(path)
            .with_context(|| format!("Failed to create GOP spill file {}", path.display()))?;
        Ok(Self {
            path: path.to_path_buf(),
            file,
            count: 0,
            bytes: 0,
            format: None,
            parts: Vec::new(),
        })
    }

    /// Appends one piece. When that fails, the file still ends with the last whole one.
    pub fn push_gop(&mut self, gop: &GopChunk) -> Result<()> {
        let record = Record::of(gop)?;
        if let Err(e) = record.write_at(&self.file, self.bytes) {
            let _ = self.file.set_len(self.bytes);
            return Err(anyhow::Error::new(e).context("Failed to write to the recording's file"));
        }
        let format = StreamFormat::of(gop);
        let goes_on = self.format.as_mut().is_some_and(|current| current.take_in(&format));
        match self.parts.last_mut() {
            Some(part) if goes_on => part.gops += 1,
            _ => {
                self.format = Some(format);
                self.parts.push(SpillPart {
                    first_gop: self.count,
                    gops: 1,
                    offset: self.bytes,
                });
            }
        }
        self.count += 1;
        self.bytes += u64::from(record.total_len);
        Ok(())
    }

    pub fn flush(&mut self) -> Result<()> {
        self.file.flush()?;
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The clips this recording makes, in order: one, unless its format changed on the way.
    pub fn parts(&self) -> &[SpillPart] {
        &self.parts
    }

    /// Flushes any buffered writes and returns a re-entrant streaming iterator over all stored GOPs.
    pub fn iter_gops(&mut self) -> Result<GopSpillIter> {
        self.flush()?;
        GopSpillIter::open(&self.path)
    }
}

/// Streaming reader over a `GopSpillFile` verifying each record's `LGOP` magic, `total_len`, and CRC32.
pub struct GopSpillIter {
    reader: BufReader<File>,
    eof_reached: bool,
}

impl GopSpillIter {
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path)
            .with_context(|| format!("Failed to open GOP spill file {}", path.display()))?;
        Ok(Self {
            reader: BufReader::with_capacity(512 * 1024, file),
            eof_reached: false,
        })
    }

    /// Opens the file at the beginning of a part (see [`GopSpillFile::parts`]).
    pub fn open_at(path: &Path, offset: u64) -> Result<Self> {
        let mut records = Self::open(path)?;
        records.reader.seek(SeekFrom::Start(offset))?;
        Ok(records)
    }

    /// Opens the file positioned after its first `skip` records. Unlike `Iterator::skip`,
    /// which drops errors along with the records, a record that cannot be read or is
    /// damaged on the way there is an error: the caller must not take "could not get
    /// that far" for "nothing follows".
    pub fn open_skipping(path: &Path, skip: usize) -> Result<Self> {
        let mut records = Self::open(path)?;
        for index in 0..skip {
            match records.next() {
                Some(Ok(_)) => {}
                Some(Err(e)) => {
                    return Err(e.context(format!(
                        "Failed to read record {index} of GOP spill file {}",
                        path.display()
                    )))
                }
                None => {
                    return Err(anyhow!(
                        "GOP spill file {} ends after {index} records; {skip} were expected to precede the rest",
                        path.display()
                    ))
                }
            }
        }
        Ok(records)
    }
}

/// Marks an error of [`GopSpillIter`] as "the file could not be read" (the drive, a lock,
/// a network share), as opposed to "the file ends here or holds damaged data". Find it with
/// `err.downcast_ref::<SpillReadFailure>()`. The difference decides whether what was read
/// so far is all there is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpillReadFailure;

impl std::fmt::Display for SpillReadFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the recording's spill file could not be read")
    }
}

/// Number of intact GOP records at the start of a spill file. A spill cut short by a crash or
/// a full disk ends in a damaged record; everything before it is still perfectly usable.
///
/// A read that fails is an error, not the end of the recording: counting only up to it
/// would let the caller save a part (or nothing) and then delete footage that is still
/// there and readable once the drive is.
pub fn count_readable_spill_gops(path: &Path) -> Result<usize> {
    count_readable(GopSpillIter::open(path)?)
        .with_context(|| format!("Failed to read GOP spill file {}", path.display()))
}

fn count_readable(records: impl Iterator<Item = Result<GopChunk>>) -> Result<usize> {
    let scan = scan_records(records);
    match scan.read_failure {
        Some(e) => Err(e),
        None => Ok(scan.readable),
    }
}

/// What a spill file holds, as far as it could be read.
#[derive(Debug)]
pub struct SpillScan {
    /// Intact records at the start of the file.
    pub readable: usize,
    /// Set when the scan stopped because a read failed (see [`SpillReadFailure`]), not
    /// because the file ended or its data is damaged: more footage may follow that spot.
    pub read_failure: Option<anyhow::Error>,
}

/// Like [`count_readable_spill_gops`], but a read that fails part-way is reported next to
/// the number of records before it, so the caller can save those and keep the file.
/// An error only when the file cannot be opened.
pub fn scan_spill_gops(path: &Path) -> Result<SpillScan> {
    let mut scan = scan_records(GopSpillIter::open(path)?);
    scan.read_failure = scan
        .read_failure
        .map(|e| e.context(format!("Failed to read GOP spill file {}", path.display())));
    Ok(scan)
}

fn scan_records(records: impl Iterator<Item = Result<GopChunk>>) -> SpillScan {
    let mut scan = SpillScan {
        readable: 0,
        read_failure: None,
    };
    for record in records {
        match record {
            Ok(_) => scan.readable += 1,
            Err(e) if e.downcast_ref::<SpillReadFailure>().is_some() => {
                scan.read_failure = Some(e);
                break;
            }
            Err(_) => break, // damaged or cut short: the recording ends before this record
        }
    }
    scan
}

impl Iterator for GopSpillIter {
    type Item = Result<GopChunk>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.eof_reached {
            return None;
        }
        let mut prefix = [0u8; 8];
        match read_exact_or_eof(&mut self.reader, &mut prefix) {
            Ok(false) => {
                self.eof_reached = true;
                return None;
            }
            Ok(true) => {}
            Err(e) => {
                self.eof_reached = true;
                // An I/O error is the read failing; the file merely ending inside the
                // prefix is reported without one.
                let read_failed = e.downcast_ref::<std::io::Error>().is_some();
                return Some(Err(if read_failed { e.context(SpillReadFailure) } else { e }));
            }
        }

        if &prefix[0..4] != b"LGOP" {
            self.eof_reached = true;
            return Some(Err(anyhow!("Corrupt LGOP magic in spill file")));
        }
        let total_len = u32::from_le_bytes([prefix[4], prefix[5], prefix[6], prefix[7]]) as usize;
        if total_len < 16 || total_len > MAX_GOP_RECORD_BYTES {
            self.eof_reached = true;
            return Some(Err(anyhow!(
                "Invalid LGOP total_len {total_len} in spill file"
            )));
        }

        let mut buf = vec![0u8; total_len];
        buf[0..8].copy_from_slice(&prefix);
        if let Err(e) = self.reader.read_exact(&mut buf[8..]) {
            self.eof_reached = true;
            if e.kind() != std::io::ErrorKind::UnexpectedEof {
                return Some(Err(anyhow::Error::new(e).context(SpillReadFailure)));
            }
            return Some(Err(anyhow!("Truncated LGOP record in spill file: {e}")));
        }

        match GopChunk::decode_binary(&buf) {
            Ok(gop) => Some(Ok(gop)),
            Err(e) => {
                self.eof_reached = true;
                Some(Err(e))
            }
        }
    }
}

fn read_exact_or_eof<R: Read>(r: &mut R, buf: &mut [u8]) -> Result<bool> {
    let mut read_so_far = 0;
    while read_so_far < buf.len() {
        let n = r.read(&mut buf[read_so_far..])?;
        if n == 0 {
            if read_so_far == 0 {
                return Ok(false);
            }
            return Err(anyhow!("Unexpected EOF in middle of LGOP record prefix"));
        }
        read_so_far += n;
    }
    Ok(true)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::replay::ClipGap;
    use lumaclip_core::{BufferConfig, MasteringDisplayMetadata};
    use std::sync::atomic::AtomicBool;

    const SEC: i64 = 1_000_000;

    /// A folder of its own for a test, removed when the test is over.
    pub(crate) struct Folder(PathBuf);

    impl Folder {
        pub(crate) fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("lumaclip_{name}_{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        pub(crate) fn file(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }

        fn names(&self) -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(&self.0)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    pub(crate) fn make_gop(id: u64, hdr: bool) -> GopChunk {
        make_gop_with(id, 3840, 2160, 60, VideoCodec::Av110Bit, hdr, 4096)
    }

    /// One second of footage, starting at second `id`: a single picture that lasts that long.
    fn make_gop_with(
        id: u64,
        width: u32,
        height: u32,
        fps: u32,
        codec: VideoCodec,
        hdr: bool,
        payload_bytes: usize,
    ) -> GopChunk {
        let start = (id as i64) * SEC;
        GopChunk {
            gop_id: id,
            start_pts_us: start,
            end_pts_us: start + SEC,
            width,
            height,
            fps,
            codec,
            color_epoch: if hdr {
                hdr_epoch(240.0)
            } else {
                ColorSpaceEpoch::SdrRec709
            },
            hdr_stats: HdrLightStats {
                max_cll: 850,
                max_fall: 220,
            },
            sequence_header: vec![0x0A, 0x0E, 0x00, 0x00, 0x00],
            video_packets: vec![StoredVideoPacket {
                data: vec![id as u8; payload_bytes],
                pts_us: start,
                duration_us: SEC,
                is_keyframe: true,
            }],
            audio_packets: vec![StoredAudioPacket {
                track_index: 0,
                track_name: "Game".into(),
                data: vec![0xAA; 256],
                pts_us: start,
                duration_us: 21_333,
            }],
            markers: vec![],
        }
    }

    fn hdr_epoch(sdr_white_level_nits: f32) -> ColorSpaceEpoch {
        ColorSpaceEpoch::HdrRec2020Pq {
            mastering_display: MasteringDisplayMetadata::default(),
            sdr_white_level_nits,
        }
    }

    /// `length_us` of footage from `start_us` on, closed with an end that is far too late:
    /// that is what a piece looks like when the pictures had stopped coming.
    fn gop_at(id: u64, start_us: i64, length_us: i64) -> GopChunk {
        let mut gop = make_gop(id, true);
        gop.start_pts_us = start_us;
        gop.end_pts_us = start_us + length_us + 40 * SEC;
        gop.video_packets[0].pts_us = start_us;
        gop.video_packets[0].duration_us = length_us;
        gop.audio_packets[0].pts_us = start_us;
        gop
    }

    /// A ring file of any size. A real one has 64 MB at least, and that takes long to fill.
    fn small_ring(path: &Path, capacity_bytes: u64, secs: u32) -> (RingWriter, RingSnapshotter) {
        let (path, file) = create_ring_file(path).unwrap();
        let file = prepare_ring_file(path, file, capacity_bytes).unwrap();
        ring_of(RingStorageMode::DiskCircular, secs, None, None, Some(file))
    }

    /// A ring in memory, then one on the disk: where the footage is makes no difference.
    fn in_both_modes(name: &str, secs: u32, test: impl Fn(RingWriter, RingSnapshotter)) {
        let folder = Folder::new(name);
        let path = folder.file("ring.luma");
        let (writer, snapshotter) = open_split(RingStorageMode::RamOnly, &path, secs, 5_000).unwrap();
        assert_eq!(snapshotter.mode(), RingStorageMode::RamOnly);
        test(writer, snapshotter);
        assert!(folder.names().is_empty(), "a ring in memory leaves the disk alone");
        let (writer, snapshotter) = small_ring(&path, 4 * 1024 * 1024, secs);
        assert_eq!(snapshotter.mode(), RingStorageMode::DiskCircular);
        test(writer, snapshotter);
    }

    impl ReplaySnapshot {
        /// Writes something else over a piece in the ring file, as the recorder does when it
        /// overtakes a save, or as a failing drive does.
        pub(crate) fn damage(&self, ring_file: &Path, piece: usize) {
            let Footage::InFile { offset, .. } = self.pieces[piece].footage else {
                panic!("a ring in memory has no file");
            };
            let mut file = OpenOptions::new().write(true).open(ring_file).unwrap();
            file.seek(SeekFrom::Start(offset + 900)).unwrap();
            file.write_all(&[0x5A]).unwrap();
        }
    }

    fn ids(snapshot: &ReplaySnapshot) -> Vec<u64> {
        snapshot.read().map(|gop| gop.unwrap().gop_id).collect()
    }

    #[test]
    fn a_pause_keeps_what_came_before_it() {
        in_both_modes("ring_pause", 120, |mut writer, snapshotter| {
            // 30 seconds, a private window for 5 seconds, 9 seconds, and a dropped piece.
            let mut id = 0;
            let mut push = |start_secs: i64| {
                writer.push_gop(gop_at(id, start_secs * SEC, 3 * SEC)).unwrap();
                id += 1;
            };
            (0..10).for_each(|n| push(n * 3));
            (0..3).for_each(|n| push(35 + n * 3));
            push(47);

            assert_eq!(snapshotter.saveable_secs(), 42, "what was recorded, not 50");
            let snapshot = snapshotter.snapshot(120);
            assert_eq!(ids(&snapshot), (0..14).collect::<Vec<_>>());
            assert_eq!(snapshot.len(), 14);
            assert_eq!(snapshot.notes.footage_ms, 42_000);
            assert_eq!(
                snapshot.notes.gaps,
                [
                    ClipGap { at_ms: 30_000, length_ms: 5_000 },
                    ClipGap { at_ms: 39_000, length_ms: 3_000 },
                ]
            );
            assert_eq!((snapshot.notes.left_out, snapshot.notes.lost_at_end_ms), (None, 0));
            assert_eq!(snapshot.notes.end_pts_us, 50 * SEC);

            // A shorter one reaches over the pauses in the same way.
            assert_eq!(ids(&snapshotter.snapshot(15)), [9, 10, 11, 12, 13]);
        });
    }

    #[test]
    fn a_change_of_format_makes_two_clips_of_a_replay() {
        in_both_modes("ring_format", 120, |mut writer, snapshotter| {
            for id in 0..3 {
                writer.push_gop(make_gop(id, false)).unwrap();
            }
            // As soon as there is anything new: the light must not promise what a save would
            // leave out, and a save must not leave out what the light promises.
            writer.push_gop(make_gop(3, true)).unwrap();
            let snapshot = snapshotter.snapshot(120);
            assert_eq!(ids(&snapshot), [3]);
            assert_eq!(snapshot.before.iter().map(ids).collect::<Vec<_>>(), [[0, 1, 2]]);
            assert_eq!(snapshotter.saveable_secs(), 4);

            for id in 4..9 {
                writer.push_gop(make_gop(id, true)).unwrap();
            }
            let snapshot = snapshotter.snapshot(120);
            assert_eq!(ids(&snapshot), [3, 4, 5, 6, 7, 8]);
            assert_eq!(snapshot.notes.left_out, None, "all of it is in a clip");
            assert_eq!(snapshot.before.iter().map(ids).collect::<Vec<_>>(), [[0, 1, 2]]);
            assert_eq!(snapshot.before[0].notes.end_pts_us, 3 * SEC);
            assert_eq!(snapshotter.saveable_secs(), 9);
            // Not more than what was asked for.
            assert!(snapshotter.snapshot(6).before.is_empty());

            // The brightness slider: Windows' white is not part of the stream.
            for id in 9..20 {
                let mut gop = make_gop(id, true);
                gop.color_epoch = hdr_epoch(320.0);
                writer.push_gop(gop).unwrap();
            }
            let snapshot = snapshotter.snapshot(120);
            assert_eq!(ids(&snapshot), (3..20).collect::<Vec<_>>());
            assert_eq!(snapshot.notes.sdr_white_nits, Some(320.0));
            assert_eq!(snapshotter.saveable_secs(), 20);
        });
    }

    #[test]
    fn another_game_starts_with_an_empty_replay() {
        in_both_modes("ring_session", 120, |mut writer, snapshotter| {
            for id in 0..5 {
                writer.push_gop(make_gop(id, true)).unwrap();
            }
            writer.begin_session();
            assert_eq!(snapshotter.saveable_secs(), 0);
            assert!(snapshotter.snapshot(120).is_empty());
            assert!(snapshotter.snapshot(120).read().next().is_none());

            // Without a pause in between, and in the same format.
            for id in 5..8 {
                writer.push_gop(make_gop(id, true)).unwrap();
            }
            let snapshot = snapshotter.snapshot(120);
            assert_eq!(ids(&snapshot), [5, 6, 7]);
            assert_eq!(snapshot.notes.left_out, None);

            writer.clear();
            assert!(snapshotter.snapshot(120).is_empty());
            assert_eq!(snapshotter.saveable_secs(), 0);
            // A snapshot from before is a save that is running: it keeps its footage.
            assert_eq!(ids(&snapshot), [5, 6, 7]);
            writer.push_gop(make_gop(8, true)).unwrap();
            assert_eq!(ids(&snapshotter.snapshot(120)), [8]);
        });
    }

    #[test]
    fn the_seconds_that_are_ready_are_the_seconds_a_save_holds() {
        in_both_modes("ring_ready", 30, |mut writer, snapshotter| {
            let mut seed = 0x9E37_79B9_7F4A_7C15u64;
            let mut dice = move |sides: u64| {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (seed >> 33) % sides
            };
            assert_eq!(snapshotter.saveable_secs(), 0);
            let mut now_us = 0;
            let mut longest = 0;
            for id in 0..600 {
                now_us += match dice(12) {
                    0 => 400_000,
                    1 => 1_900_000,
                    2 => 45 * SEC,
                    3 if dice(4) == 0 => 301 * SEC,
                    _ => 0,
                };
                if dice(60) == 0 {
                    writer.begin_session();
                }
                let length_us = 100_000 + dice(2_900_000) as i64;
                let mut gop = gop_at(id, now_us, length_us);
                gop.fps = if (id / 70) % 2 == 0 { 60 } else { 120 };
                writer.push_gop(gop).unwrap();
                now_us += length_us;

                let snapshot = snapshotter.snapshot(30);
                let mut held_us = 0;
                for clip in std::iter::once(&snapshot).chain(&snapshot.before) {
                    let of_this: i64 =
                        clip.read().map(|gop| gop.unwrap().video_packets[0].duration_us).sum();
                    assert_eq!(clip.notes.footage_ms, whole_ms(of_this));
                    held_us += of_this;
                }
                let ready = i64::from(snapshotter.saveable_secs());
                assert!((ready * SEC - held_us).abs() <= SEC, "{ready} s for {held_us} us");
                assert!(ready >= 1, "a little is more than nothing");
                longest = longest.max(ready);
            }
            assert!((30..=33).contains(&longest), "{longest}");
        });
    }

    #[test]
    fn a_ring_in_memory_keeps_one_replay_and_little_more() {
        let (mut writer, snapshotter) =
            open_split(RingStorageMode::RamOnly, Path::new("unused"), 30, 5_000).unwrap();
        for id in 0..200 {
            // A pause after every piece: footage counts, not the time that has passed.
            writer.push_gop(gop_at(id, id as i64 * 60 * SEC, 3 * SEC)).unwrap();
        }
        let all = snapshotter.snapshot(u32::MAX).notes.footage_ms;
        assert!((34_000..37_000).contains(&all), "{all} ms are kept for 30 s");
        assert_eq!(snapshotter.saveable_secs(), 30);
    }

    #[test]
    fn a_save_from_memory_shares_the_pieces_instead_of_copying_them() {
        let (mut writer, snapshotter) =
            open_split(RingStorageMode::RamOnly, Path::new("unused"), 30, 5_000).unwrap();
        let piece = Arc::new(make_gop(0, true));
        // A manual recording can hold on to the same piece.
        writer.push_gop(Arc::clone(&piece)).unwrap();
        let first = snapshotter.snapshot(30);
        let second = snapshotter.snapshot(30);
        for snapshot in [&first, &second] {
            let read = snapshot.read().next().unwrap().unwrap();
            assert!(Arc::ptr_eq(&read, &piece));
        }
    }

    #[test]
    fn a_snapshot_knows_about_how_large_its_clip_will_be() {
        let folder = Folder::new("snapshot_size");
        let piece = make_gop_with(0, 1920, 1080, 60, VideoCodec::Av110Bit, true, 100_000);
        for mode in [RingStorageMode::RamOnly, RingStorageMode::DiskCircular] {
            let (mut writer, snapshotter) =
                open_split(mode, &folder.file("ring.luma"), 30, 5_000).unwrap();
            assert_eq!(snapshotter.snapshot(30).size_bytes(), 0);
            for _ in 0..2 {
                writer.push_gop(piece.clone()).unwrap();
            }
            let size = snapshotter.snapshot(30).size_bytes();
            assert!((200_000..220_000).contains(&size), "{mode:?}: {size}");
        }
    }

    #[test]
    fn a_ring_that_goes_round_many_times_keeps_the_newest_pieces() {
        let folder = Folder::new("ring_laps");
        let path = folder.file("ring.luma");
        const CAPACITY: u64 = 1024 * 1024;
        let (mut writer, snapshotter) = small_ring(&path, CAPACITY, 600);
        // Pieces of very different sizes, so that every lap ends somewhere else.
        let size = |id: u64| 500 + (id as usize * 48_271) % 160_000;
        let mut written = 0;
        for id in 0..400u64 {
            writer
                .push_gop(make_gop_with(id, 3840, 2160, 60, VideoCodec::Av110Bit, true, size(id)))
                .unwrap();
            written += size(id) as u64;

            let snapshot = snapshotter.snapshot(600);
            let mut expected = id + 1 - snapshot.len() as u64;
            let mut held = 0;
            for gop in snapshot.read() {
                let gop = gop.expect("nobody writes meanwhile: every piece is there");
                assert_eq!(gop.gop_id, expected);
                assert_eq!(gop.video_packets[0].data, vec![expected as u8; size(expected)]);
                held += size(expected) as u64;
                expected += 1;
            }
            assert_eq!(expected, id + 1, "up to the newest piece");
            assert_eq!(snapshotter.saveable_secs() as usize, snapshot.len());
            if written > 2 * CAPACITY {
                assert!(held > CAPACITY / 2, "only {held} bytes are in use at piece {id}");
            }
        }
        assert!(written > 25 * CAPACITY, "went round {} times", written / CAPACITY);

        let mut superblock = [0u8; 64];
        File::open(&path).unwrap().read_exact(&mut superblock).unwrap();
        assert_eq!(&superblock[0..8], b"LUMA_RNG");
        assert_eq!(u32::from_le_bytes(superblock[8..12].try_into().unwrap()), 1);
        assert_eq!(u64::from_le_bytes(superblock[16..24].try_into().unwrap()), CAPACITY);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), CAPACITY, "it never grows");
    }

    #[test]
    fn a_save_gets_the_right_pieces_while_the_recorder_writes_over_them() {
        let folder = Folder::new("ring_stress");
        // The recorder goes round about every 20 pieces.
        let (mut writer, snapshotter) = small_ring(&folder.file("ring.luma"), 1024 * 1024, 600);
        let size = |id: u64| 20_000 + (id as usize * 7_919) % 60_000;
        let done = AtomicBool::new(false);
        let (saves, read, overtaken_ms) = std::thread::scope(|scope| {
            let reader = scope.spawn(|| {
                let (mut saves, mut read, mut overtaken_ms) = (0u64, 0u64, 0u64);
                while !done.load(Ordering::Relaxed) {
                    let snapshot = snapshotter.snapshot(600);
                    if saves % 2 == 1 {
                        // A slow save: the recorder is most of a lap further by now.
                        let newest = snapshot.pieces.last().map_or(0, |p| p.info.gop_id);
                        let later = snapshotter.order_replay(1, Some(newest + 12));
                        later.wait(Duration::from_millis(500));
                    }
                    let mut pieces = snapshot.read();
                    let mut last_id = None;
                    for gop in pieces.by_ref() {
                        // Either the right piece, or an error when none could be read.
                        let Ok(gop) = gop else { continue };
                        assert!(Some(gop.gop_id) > last_id);
                        assert_eq!(
                            gop.video_packets[0].data,
                            vec![gop.gop_id as u8; size(gop.gop_id)]
                        );
                        last_id = Some(gop.gop_id);
                        read += 1;
                    }
                    overtaken_ms += pieces.unreadable_ms();
                    saves += 1;
                }
                (saves, read, overtaken_ms)
            });
            for id in 0..3_000u64 {
                writer
                    .push_gop(make_gop_with(id, 1920, 1080, 60, VideoCodec::Av110Bit, false, size(id)))
                    .unwrap();
            }
            done.store(true, Ordering::Relaxed);
            reader.join().unwrap()
        });
        assert!(saves > 2 && read > 0, "{saves} saves read {read} pieces");
        assert!(overtaken_ms > 0, "the recorder was never faster than a save");
    }

    #[test]
    fn a_piece_that_was_written_over_costs_a_save_only_that_piece() {
        let folder = Folder::new("ring_overtaken");
        let (mut writer, snapshotter) = small_ring(&folder.file("ring.luma"), 1024 * 1024, 600);
        let push = |writer: &mut RingWriter, ids: std::ops::Range<u64>| {
            for id in ids {
                writer
                    .push_gop(make_gop_with(id, 1920, 1080, 60, VideoCodec::Av110Bit, false, 100_000))
                    .unwrap();
            }
        };
        // Ten pieces of equal size fill the ring; the save starts, and three more arrive
        // before it reads.
        push(&mut writer, 10..20);
        let snapshot = snapshotter.snapshot(600);
        assert_eq!(snapshot.len(), 10);
        push(&mut writer, 20..23);
        let mut pieces = snapshot.read();
        let read: Vec<u64> = pieces.by_ref().map(|gop| gop.unwrap().gop_id).collect();
        assert_eq!(read, [13, 14, 15, 16, 17, 18, 19]);
        assert_eq!(pieces.unreadable_ms(), 3_000);

        // Overtaken in the middle of its work: what it has read already stays.
        let snapshot = snapshotter.snapshot(600);
        let mut pieces = snapshot.read();
        let mut read: Vec<u64> = pieces.by_ref().take(2).map(|gop| gop.unwrap().gop_id).collect();
        push(&mut writer, 23..28);
        read.extend(pieces.by_ref().map(|gop| gop.unwrap().gop_id));
        assert_eq!(read, [13, 14, 18, 19, 20, 21, 22]);
        assert_eq!(pieces.unreadable_ms(), 3_000);

        // Nothing left at all is an error, and only one.
        let snapshot = snapshotter.snapshot(600);
        push(&mut writer, 28..40);
        let mut pieces = snapshot.read();
        let error = pieces.next().unwrap().expect_err("every piece is gone");
        assert!(format!("{error:#}").contains("could not be read"), "{error:#}");
        assert!(pieces.next().is_none());
        assert_eq!(pieces.unreadable_ms(), snapshot.notes.footage_ms);
    }

    #[test]
    fn a_damaged_piece_is_left_out_and_the_rest_is_saved() {
        let folder = Folder::new("ring_damaged");
        let path = folder.file("ring.luma");
        let (mut writer, snapshotter) = small_ring(&path, 1024 * 1024, 600);
        for id in 0..5 {
            writer.push_gop(make_gop(id, false)).unwrap();
        }
        let snapshot = snapshotter.snapshot(600);
        snapshot.damage(&path, 2);

        let mut pieces = snapshot.read();
        let read: Vec<u64> = pieces.by_ref().map(|gop| gop.unwrap().gop_id).collect();
        assert_eq!(read, [0, 1, 3, 4]);
        assert_eq!(pieces.unreadable_ms(), 1_000);
    }

    #[test]
    fn a_discarded_ring_is_gone_from_the_disk_and_a_running_save_still_reads_it() {
        let folder = Folder::new("ring_discard");
        let path = folder.file("ring.luma");
        let (mut writer, snapshotter) = small_ring(&path, 1024 * 1024, 600);
        for id in 0..5 {
            writer.push_gop(make_gop(id, false)).unwrap();
        }
        let snapshot = snapshotter.snapshot(600);
        let mut pieces = snapshot.read();
        assert_eq!(pieces.next().unwrap().unwrap().gop_id, 0);

        writer.discard();
        assert!(File::open(&path).is_err(), "nobody else can get at the footage any more");
        assert!(snapshotter.snapshot(600).is_empty());
        assert_eq!(snapshotter.saveable_secs(), 0);
        assert_eq!(snapshotter.disk_footprint_mb(), 0.0);

        let rest: Vec<u64> = pieces.map(|gop| gop.unwrap().gop_id).collect();
        assert_eq!(rest, [1, 2, 3, 4], "the save gets everything it started with");
        drop(snapshot);
        assert!(folder.names().is_empty(), "{:?}", folder.names());

        // And without a save that reads it.
        let (mut writer, _snapshotter) = small_ring(&path, 1024 * 1024, 600);
        writer.push_gop(make_gop(0, false)).unwrap();
        writer.discard();
        assert!(folder.names().is_empty(), "{:?}", folder.names());
    }

    #[test]
    fn a_new_ring_in_the_same_place_does_not_disturb_a_running_save() {
        let folder = Folder::new("ring_replaced");
        let path = folder.file("ring.luma");
        let (mut writer, snapshotter) = small_ring(&path, 1024 * 1024, 600);
        for id in 0..5 {
            writer.push_gop(make_gop(id, false)).unwrap();
        }
        let snapshot = snapshotter.snapshot(600);
        drop(writer);

        // The user picks another replay length: a smaller ring, which fills at once.
        let (mut writer, new_snapshotter) = small_ring(&path, 64 * 1024, 30);
        for id in 5..40 {
            writer.push_gop(make_gop(id, false)).unwrap();
        }
        assert_eq!(ids(&snapshot), [0, 1, 2, 3, 4]);
        assert_eq!(new_snapshotter.snapshot(1).notes.end_pts_us, 40 * SEC);
        drop(snapshot);
        drop(snapshotter);
        writer.discard();
        assert!(folder.names().is_empty(), "{:?}", folder.names());
    }

    /// A program that keeps the old ring file open for itself, as a backup can.
    #[cfg(windows)]
    #[test]
    fn a_ring_file_that_cannot_be_deleted_does_not_stop_the_recorder() {
        use std::os::windows::fs::OpenOptionsExt;
        let folder = Folder::new("ring_held");
        let path = folder.file("ring.luma");
        std::fs::write(&path, b"from before").unwrap();
        let holder = OpenOptions::new().read(true).share_mode(1).open(&path).unwrap();

        let (mut writer, snapshotter) = small_ring(&path, 1024 * 1024, 600);
        writer.push_gop(make_gop(0, false)).unwrap();
        assert_eq!(ids(&snapshotter.snapshot(600)), [0]);
        assert_eq!(folder.names(), ["ring-1.luma", "ring.luma"]);
        drop((writer, snapshotter, holder));
        assert_eq!(folder.names(), ["ring.luma"], "its own file it has deleted");

        // The next time the other one is cleared away.
        let (writer, _snapshotter) = small_ring(&path, 1024 * 1024, 600);
        assert_eq!(folder.names(), ["ring.luma"]);
        writer.discard();
        assert!(folder.names().is_empty(), "{:?}", folder.names());
    }

    #[test]
    fn the_ring_is_as_large_as_a_replay_needs_or_as_the_drive_allows() {
        const GB: u64 = 1_000_000_000;
        // Ten minutes at 55 Mbit/s: 4.2 GB, and a third more.
        let full = ring_size(600, 55_000, Some(100 * GB));
        assert_eq!(full, RingSize { capacity_bytes: 5_672_430_000, limited_to_secs: None });
        assert_eq!(ring_size(600, 55_000, None), full);
        // What Settings shows the user is the same figure.
        assert_eq!(BufferConfig::estimate_ring_bytes(600, 55_000), full.capacity_bytes);
        // The extra third is what goes first: the whole length still fits.
        assert_eq!(ring_size(600, 55_000, Some(6 * GB)).limited_to_secs, None);
        // Less than that: say how much of it fits.
        assert_eq!(
            ring_size(600, 55_000, Some(4 * GB)),
            RingSize { capacity_bytes: 3_200_000_000, limited_to_secs: Some(450) }
        );
        assert_eq!(
            ring_size(120, 55_000, Some(0)),
            RingSize { capacity_bytes: MIN_RING_CAPACITY_BYTES, limited_to_secs: Some(3) }
        );
        assert_eq!(ring_size(10, 5_000, Some(0)).limited_to_secs, None, "64 MB are enough");
    }

    #[test]
    fn a_ring_left_behind_by_a_power_cut_is_replaced() {
        let folder = Folder::new("ring_restart");
        let path = folder.file("ring.luma");
        std::fs::write(&path, b"from before").unwrap();
        std::fs::write(folder.file("ring-2.luma"), b"from before").unwrap();
        let (mut writer, snapshotter) =
            open_split(RingStorageMode::DiskCircular, &path, 10, 5_000).unwrap();
        assert_eq!(folder.names(), ["ring.luma"]);
        assert!(snapshotter.snapshot(10).is_empty());
        assert_eq!(snapshotter.disk_footprint_mb(), 64.0);
        assert_eq!(snapshotter.limited_to_secs(), None);
        writer.push_gop(make_gop(0, false)).unwrap();
        assert_eq!(ids(&snapshotter.snapshot(10)), [0]);

        // The recorder ends without a word: that deletes the file as well.
        drop(writer);
        assert!(folder.names().is_empty(), "{:?}", folder.names());
        std::fs::write(&path, b"from before").unwrap();
        delete_ring_files(&path);
        assert!(folder.names().is_empty(), "{:?}", folder.names());
    }

    /// The other half of the test below: a recorder that is ended from outside.
    #[test]
    #[ignore = "started by a_recorder_that_is_killed_leaves_no_footage_behind"]
    fn record_and_get_killed() {
        let Some(path) = std::env::var_os("LUMACLIP_TEST_RING").map(PathBuf::from) else {
            return;
        };
        let (mut writer, snapshotter) = small_ring(&path, 1024 * 1024, 600);
        writer.push_gop(make_gop(0, false)).unwrap();
        let _save = snapshotter.snapshot(600);
        assert!(path.exists());
        // Like a kill, this runs nothing of what the recorder does when it ends.
        std::process::exit(77);
    }

    #[test]
    fn a_recorder_that_is_killed_leaves_no_footage_behind() {
        let folder = Folder::new("ring_killed");
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "ring::tests::record_and_get_killed", "--ignored"])
            .env("LUMACLIP_TEST_RING", folder.file("ring.luma"))
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(77), "the recorder got as far as it should");
        assert!(folder.names().is_empty(), "{:?}", folder.names());
    }

    #[test]
    fn a_save_gets_the_footage_up_to_the_moment_it_was_asked_for() {
        in_both_modes("ring_order", 120, |mut writer, snapshotter| {
            for id in 0..3 {
                writer.push_gop(make_gop(id, true)).unwrap();
            }
            // Already there, and nothing in particular to wait for: at once.
            for last_gop in [Some(2), None] {
                let replay = snapshotter.order_replay(120, last_gop).wait(Duration::ZERO);
                assert_eq!(ids(&replay), [0, 1, 2]);
            }

            // The last piece is on its way. Then another game begins, before the save has
            // got round to look.
            let order = snapshotter.order_replay(2, Some(3));
            writer.push_gop(make_gop(3, true)).unwrap();
            writer.begin_session();
            writer.push_gop(make_gop(4, true)).unwrap();
            assert_eq!(ids(&order.wait(Duration::from_secs(20))), [2, 3]);
            assert_eq!(ids(&snapshotter.snapshot(120)), [4]);

            // The piece never arrives: what is there, when the time is up.
            let asked = Instant::now();
            let replay = snapshotter.order_replay(120, Some(9)).wait(Duration::from_millis(50));
            assert_eq!(ids(&replay), [4]);
            assert!(asked.elapsed() >= Duration::from_millis(50));

            // While the save waits, the piece arrives; and the recorder ends.
            let (order, last) = (
                snapshotter.order_replay(120, Some(5)),
                snapshotter.order_replay(120, Some(6)),
            );
            std::thread::scope(|scope| {
                let save = scope.spawn(|| ids(&order.wait(Duration::from_secs(20))));
                std::thread::sleep(Duration::from_millis(30));
                writer.push_gop(make_gop(5, true)).unwrap();
                assert_eq!(save.join().unwrap(), [4, 5]);
            });
            writer.discard();
            assert_eq!(ids(&last.wait(Duration::from_secs(20))), [4, 5]);
            assert!(snapshotter.snapshot(120).is_empty());
        });
    }

    #[cfg(windows)]
    extern "system" {
        fn LockFile(
            file: std::os::windows::io::RawHandle,
            offset_low: u32,
            offset_high: u32,
            bytes_low: u32,
            bytes_high: u32,
        ) -> i32;
    }

    /// Makes a stretch of a file fail for everybody else, as a dying drive would: a Windows
    /// byte-range lock, which holds until the returned handle is dropped.
    #[cfg(windows)]
    pub(crate) fn break_file(path: &Path, from: u64, bytes: u32) -> File {
        use std::os::windows::io::AsRawHandle;
        let holder = OpenOptions::new().read(true).write(true).open(path).unwrap();
        let locked = unsafe {
            LockFile(holder.as_raw_handle(), from as u32, (from >> 32) as u32, bytes, 0)
        };
        assert_ne!(locked, 0, "could not lock a part of {}", path.display());
        holder
    }

    #[cfg(windows)]
    #[test]
    fn a_drive_that_takes_no_more_data_is_noticed_and_so_is_its_return() {
        let folder = Folder::new("ring_failing");
        let path = folder.file("ring.luma");
        let (mut writer, snapshotter) = small_ring(&path, 1024 * 1024, 600);
        for id in 0..4 {
            writer.push_gop(make_gop(id, true)).unwrap();
        }
        assert_eq!((snapshotter.failed_writes(), snapshotter.failure()), (0, None));

        let from = writer.file.as_ref().unwrap().cursor;
        let broken = break_file(&path, from, (1024 * 1024 - from) as u32);
        for id in 4..7 {
            assert!(writer.push_gop(make_gop(id, true)).is_err());
            assert_eq!(u64::from(snapshotter.failed_writes()), id - 3);
            // A save that waits for this piece does not wait in vain.
            let asked = Instant::now();
            let replay = snapshotter.order_replay(600, Some(id)).wait(Duration::from_secs(20));
            assert_eq!(ids(&replay), [0, 1, 2, 3]);
            assert_eq!(replay.notes.lost_at_end_ms, (id - 3) * 1000);
            assert!(asked.elapsed() < Duration::from_secs(10));
        }
        let why = snapshotter.failure().unwrap();
        assert!(why.starts_with("Drive ") && why.ends_with('.'), "{why}");
        // The footage from before can still be saved, but not as the latest.
        let snapshot = snapshotter.snapshot(600);
        assert_eq!(ids(&snapshot), [0, 1, 2, 3]);
        assert_eq!(snapshot.notes.lost_at_end_ms, 3_000);
        assert_eq!(snapshotter.saveable_secs(), 4);

        drop(broken);
        writer.push_gop(make_gop(7, true)).unwrap();
        assert_eq!((snapshotter.failed_writes(), snapshotter.failure()), (0, None));
        let snapshot = snapshotter.snapshot(600);
        assert_eq!(ids(&snapshot), [0, 1, 2, 3, 7]);
        assert_eq!(snapshot.notes.lost_at_end_ms, 0);
        assert_eq!(snapshot.notes.gaps, [ClipGap { at_ms: 4_000, length_ms: 3_000 }]);
    }

    #[test]
    fn the_user_is_told_in_plain_words_why_a_drive_takes_no_more_data() {
        let folder = Folder::new("ring_words");
        let here = folder.file("ring.luma");
        let drive = drive_name(&here);
        let failed = |kind: ErrorKind| {
            anyhow::Error::new(std::io::Error::from(kind)).context("Failed to write")
        };
        assert_eq!(drive_name(Path::new(r"d:\buffer\ring.luma")), "Drive D:");
        assert_eq!(drive_name(Path::new(r"\\nas\clips\ring.luma")), r"\\nas\clips");
        let too_large = format!("{drive} cannot hold a file this large.");
        assert_eq!(why_not_written(&failed(ErrorKind::FileTooLarge), &here), too_large);
        let full = why_not_written(&failed(ErrorKind::StorageFull), &here);
        assert!(full == format!("{drive} is full.") || full == too_large, "{full}");
        let other = why_not_written(&failed(ErrorKind::PermissionDenied), &here);
        assert!(other.starts_with(&format!("{drive} could not be written to (")), "{other}");

        let gone = ('F'..='Z').rev().find(|d| !Path::new(&format!("{d}:\\")).exists());
        if let Some(letter) = gone {
            let path = PathBuf::from(format!("{letter}:\\buffer\\ring.luma"));
            assert_eq!(
                why_not_written(&failed(ErrorKind::NotFound), &path),
                format!("Drive {letter}: is not connected.")
            );
        }
    }

    fn record_of(gop: &GopChunk) -> Vec<u8> {
        let mut record = Vec::new();
        Record::of(gop).unwrap().write_to(&mut record).unwrap();
        record
    }

    /// The ring and every recording file on disk carry this checksum, so the fast routine
    /// has to give exactly what the original loop gave, whatever the length and wherever
    /// the data starts.
    #[test]
    fn the_fast_checksum_is_the_one_the_files_carry() {
        // The published check value of CRC-32 (IEEE 802.3).
        assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32_ieee_bytewise(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32_ieee(b""), 0);

        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let data: Vec<u8> = (0..(1usize << 20) + 77)
            .map(|_| {
                seed = seed
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (seed >> 56) as u8
            })
            .collect();
        // A vectorised checksum handles short inputs, the unaligned head and the tail in
        // separate code: every small length, a few around block sizes, and a large one.
        for start in 0..17usize {
            let lens = (0..300usize).chain([4095, 4096, 4097, 65_536, data.len() - 17]);
            for len in lens {
                let part = &data[start..start + len];
                assert_eq!(
                    crc32_ieee(part),
                    crc32_ieee_bytewise(part),
                    "start {start}, length {len}"
                );
            }
        }

        // A record written with the original loop still reads back.
        let gop = make_gop(7, true);
        let mut record = record_of(&gop);
        let body = record.len() - 4;
        let old_crc = crc32_ieee_bytewise(&record[..body]);
        assert_eq!(record[body..], old_crc.to_le_bytes());
        record[body..].copy_from_slice(&old_crc.to_le_bytes());
        assert_eq!(GopChunk::decode_binary(&record).unwrap().gop_id, 7);
    }

    #[test]
    fn a_record_with_an_absurd_header_length_is_refused() {
        let mut bad = vec![0u8; 32];
        bad[0..4].copy_from_slice(b"LGOP");
        bad[4..8].copy_from_slice(&32u32.to_le_bytes());
        bad[8..12].copy_from_slice(&((5 * 1024 * 1024) as u32).to_le_bytes());
        let crc = crc32_ieee(&bad[..28]);
        bad[28..32].copy_from_slice(&crc.to_le_bytes());
        let err = GopChunk::decode_binary(&bad).unwrap_err();
        assert!(err.to_string().contains("4 MiB"), "got: {err}");
    }

    #[test]
    fn a_recording_knows_the_clips_it_makes() {
        let folder = Folder::new("spill_parts");
        let path = folder.file("manual_x.luma");
        let mut spill = GopSpillFile::create(&path).unwrap();
        assert!(spill.parts().is_empty());
        // The game switches HDR on after three pieces, and later goes to a window.
        for id in 0..10 {
            let mut gop = make_gop(id, id >= 3);
            if id >= 8 {
                gop.width = 1920;
            }
            spill.push_gop(&gop).unwrap();
        }
        let parts: Vec<(usize, usize)> = spill.parts().iter().map(|p| (p.first_gop, p.gops)).collect();
        assert_eq!(parts, [(0, 3), (3, 5), (8, 2)]);
        for part in spill.parts() {
            let gops = GopSpillIter::open_at(&path, part.offset).unwrap().take(part.gops);
            let read: Vec<u64> = gops.map(|gop| gop.unwrap().gop_id).collect();
            let expected: Vec<u64> = (part.first_gop as u64..).take(part.gops).collect();
            assert_eq!(read, expected);
        }
    }

    #[test]
    fn gop_spill_file_roundtrip_and_crc_verification() {
        let tmp = std::env::temp_dir().join("lumaclip_test_spill.luma");
        let _ = std::fs::remove_file(&tmp);

        {
            let mut spill = GopSpillFile::create(&tmp).unwrap();
            for i in 0..5u64 {
                spill.push_gop(&make_gop(i, i >= 2)).unwrap();
            }
            assert_eq!(spill.len(), 5);

            let read_back: Vec<GopChunk> = spill
                .iter_gops()
                .unwrap()
                .collect::<Result<Vec<_>>>()
                .unwrap();
            assert_eq!(read_back.len(), 5);
            for (i, g) in read_back.iter().enumerate() {
                assert_eq!(g.gop_id, i as u64);
                assert_eq!(g.color_epoch.is_hdr(), i >= 2);
            }
        }

        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn count_readable_spill_gops_salvages_everything_before_a_truncated_tail() {
        let dir = std::env::temp_dir().join(format!("lumaclip_spill_salvage_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("manual_x.luma");

        let mut spill = GopSpillFile::create(&path).unwrap();
        for id in 0..3 {
            spill.push_gop(&make_gop(id, false)).unwrap();
        }
        spill.flush().unwrap();
        drop(spill);
        assert_eq!(count_readable_spill_gops(&path).unwrap(), 3);

        // Simulate a crash in the middle of writing the last record.
        let full_len = std::fs::metadata(&path).unwrap().len();
        let f = OpenOptions::new().write(true).open(&path).unwrap();
        f.set_len(full_len - 100).unwrap();
        drop(f);
        assert_eq!(count_readable_spill_gops(&path).unwrap(), 2);
        let salvaged: Vec<GopChunk> = GopSpillIter::open(&path)
            .unwrap()
            .take(2)
            .collect::<Result<_>>()
            .unwrap();
        assert_eq!(salvaged.iter().map(|g| g.gop_id).collect::<Vec<_>>(), vec![0, 1]);

        std::fs::write(&path, b"not a spill file").unwrap();
        assert_eq!(count_readable_spill_gops(&path).unwrap(), 0);
        assert!(count_readable_spill_gops(&dir.join("missing.luma")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A stretch of the file that cannot be read, as a failing disk sector would be: a
    /// Windows byte-range lock held through another handle (released when it is dropped).
    #[cfg(windows)]
    #[test]
    fn a_spill_with_an_unreadable_stretch_reports_what_comes_before_it() {
        let dir = std::env::temp_dir().join(format!("lumaclip_spill_badpart_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("manual_x.luma");
        let mut spill = GopSpillFile::create(&path).unwrap();
        spill.push_gop(&make_gop(0, false)).unwrap();
        spill.push_gop(&make_gop(1, false)).unwrap();
        // Large, so that reading ahead while on the first two records stays clear of the
        // locked bytes at its end.
        spill
            .push_gop(&make_gop_with(2, 3840, 2160, 60, VideoCodec::Av110Bit, false, 1_500_000))
            .unwrap();
        spill.flush().unwrap();
        drop(spill);
        let len = std::fs::metadata(&path).unwrap().len();

        let holder = break_file(&path, len - 4096, 4096);

        let scan = scan_spill_gops(&path).unwrap();
        assert_eq!(scan.readable, 2, "the records before the unreadable stretch");
        let failure = scan.read_failure.expect("the read failure is reported");
        assert!(failure.downcast_ref::<SpillReadFailure>().is_some(), "{failure:#}");
        // The plain count refuses to call that the length of the recording.
        assert!(count_readable_spill_gops(&path).is_err());

        drop(holder);
        let scan = scan_spill_gops(&path).unwrap();
        assert_eq!(scan.readable, 3);
        assert!(scan.read_failure.is_none());

        // A damaged tail is not a read failure: the recording simply ends before it.
        let f = OpenOptions::new().write(true).open(&path).unwrap();
        f.set_len(len - 100).unwrap();
        drop(f);
        let scan = scan_spill_gops(&path).unwrap();
        assert_eq!(scan.readable, 2);
        assert!(scan.read_failure.is_none());
        assert!(scan_spill_gops(&dir.join("missing.luma")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // Windows byte-range locks are mandatory: a second handle's reads really fail.
    #[cfg(windows)]
    #[test]
    fn a_spill_that_cannot_be_read_is_an_error_not_an_empty_recording() {
        let dir = std::env::temp_dir().join(format!("lumaclip_spill_locked_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("manual_x.luma");
        let mut spill = GopSpillFile::create(&path).unwrap();
        for id in 0..3 {
            spill.push_gop(&make_gop(id, false)).unwrap();
        }
        spill.flush().unwrap();
        drop(spill);

        // Another program holds the file locked: opening works, every read fails.
        let holder = OpenOptions::new().read(true).write(true).open(&path).unwrap();
        holder.lock().unwrap();
        let err = count_readable_spill_gops(&path).expect_err("a failed read is not a count");
        assert!(err.downcast_ref::<SpillReadFailure>().is_some(), "{err:#}");
        assert!(
            err.chain().any(|c| c.downcast_ref::<std::io::Error>().is_some()),
            "the I/O error itself is kept for the caller: {err:#}"
        );
        let first = GopSpillIter::open(&path).unwrap().next().unwrap();
        assert!(first.unwrap_err().downcast_ref::<SpillReadFailure>().is_some());
        // Skipping over records that cannot be read fails too, instead of yielding nothing.
        let skipped = GopSpillIter::open_skipping(&path, 1).err().expect("not an empty stream");
        assert!(skipped.downcast_ref::<SpillReadFailure>().is_some(), "{skipped:#}");
        holder.unlock().unwrap();
        drop(holder);
        assert_eq!(count_readable_spill_gops(&path).unwrap(), 3, "readable again, all there");
        let rest: Vec<u64> = GopSpillIter::open_skipping(&path, 1)
            .unwrap()
            .map(|gop| gop.unwrap().gop_id)
            .collect();
        assert_eq!(rest, vec![1, 2]);
        assert!(GopSpillIter::open_skipping(&path, 4).is_err(), "fewer records than skipped");

        // A read that fails part-way does not turn into "the recording is this long".
        let read_error = || {
            anyhow::Error::new(std::io::Error::other("drive went away")).context(SpillReadFailure)
        };
        let records = vec![Ok(make_gop(0, false)), Ok(make_gop(1, false)), Err(read_error())];
        assert!(count_readable(records.into_iter()).is_err());
        // Damaged data does: what came before it is the recording.
        let records = vec![Ok(make_gop(0, false)), Err(anyhow!("Corrupt LGOP magic")), Ok(make_gop(2, false))];
        assert_eq!(count_readable(records.into_iter()).unwrap(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ram_limit_evicts_oldest_gops_and_keeps_newest() {
        let (mut writer, snapshotter) = open_split_with_ram_limit(
            RingStorageMode::RamOnly,
            Path::new("unused"),
            60,
            20_000,
            Some(25_000),
        )
        .unwrap();
        // Each GOP holds 5 + 10_000 + 256 = 10_261 bytes.
        for id in 0..5 {
            writer
                .push_gop(make_gop_with(
                    id,
                    1920,
                    1080,
                    60,
                    VideoCodec::Av110Bit,
                    false,
                    10_000,
                ))
                .unwrap();
        }
        assert_eq!(ids(&snapshotter.snapshot(60)), [3, 4]);
        assert!(writer.shared.index.lock().footage_bytes <= 25_000);
        assert_eq!(snapshotter.limited_to_secs(), Some(2));
    }

    #[test]
    fn ram_limit_never_evicts_the_only_gop() {
        let (mut writer, snapshotter) = open_split_with_ram_limit(
            RingStorageMode::RamOnly,
            Path::new("unused"),
            60,
            20_000,
            Some(1_000),
        )
        .unwrap();
        writer
            .push_gop(make_gop_with(
                0,
                1920,
                1080,
                60,
                VideoCodec::Av110Bit,
                false,
                10_000,
            ))
            .unwrap();
        assert_eq!(ids(&snapshotter.snapshot(60)), [0]);
        assert_eq!(writer.shared.index.lock().footage_bytes, 10_261);
        assert_eq!(snapshotter.limited_to_secs(), None);
    }

    #[test]
    fn clear_resets_footage_bytes_and_ram_limit() {
        let (mut writer, snapshotter) = open_split_with_ram_limit(
            RingStorageMode::RamOnly,
            Path::new("unused"),
            60,
            20_000,
            Some(25_000),
        )
        .unwrap();
        for id in 0..4 {
            writer
                .push_gop(make_gop_with(
                    id,
                    1920,
                    1080,
                    60,
                    VideoCodec::Av110Bit,
                    false,
                    10_000,
                ))
                .unwrap();
        }
        assert_eq!(snapshotter.limited_to_secs(), Some(2));
        assert!(writer.shared.index.lock().footage_bytes > 0);
        writer.clear();
        assert_eq!(writer.shared.index.lock().footage_bytes, 0);
        assert_eq!(snapshotter.limited_to_secs(), None);
        assert_eq!(snapshotter.saveable_secs(), 0);
    }
}
