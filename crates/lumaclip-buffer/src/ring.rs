use anyhow::{anyhow, Context, Result};
use lumaclip_core::{
    ColorSpaceEpoch, HdrLightStats, HighlightMarker, RingStorageMode, VideoCodec,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const SUPERBLOCK_SIZE: u64 = 64;
const SUPERBLOCK_MAGIC: &[u8; 8] = b"LUMA_RNG";
const SUPERBLOCK_VERSION: u32 = 1;
const MIN_RING_CAPACITY_BYTES: u64 = 64 * 1024 * 1024;
const MAX_GOP_HEADER_BYTES: usize = 4 * 1024 * 1024;
const MAX_GOP_RECORD_BYTES: usize = 256 * 1024 * 1024;
const GOP_GAP_TOLERANCE_US: i64 = 500_000;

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
/// Every GOP is checksummed when it is written to the ring and again each time it is read
/// back, and saving a clip reads the whole replay twice. The table-driven loop this used
/// to be handles one byte per step, about 250 MB a second: a two-minute replay at 20 Mbps
/// spent over two of its three seconds here. `crc32fast` computes the same value with the
/// processor's carry-less multiply, many times faster.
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

/// Self-contained 1-second GOP unit starting on an IDR keyframe with synchronized multi-track audio,
/// HDR metadata snapshot, measured p99.9 light stats, and highlight markers.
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

impl GopChunk {
    pub fn duration_us(&self) -> i64 {
        (self.end_pts_us - self.start_pts_us).max(0)
    }

    /// Compact binary serialization with total-length framing and IEEE CRC32 footer.
    /// Layout:
    /// - `0..4`: `b"LGOP"`
    /// - `4..8`: `total_len` (`u32` LE, entire record including 4-byte CRC32 footer)
    /// - `8..12`: `hdr_len` (`u32` LE, `<= 4 MiB`)
    /// - `12..12+hdr_len`: JSON header metadata
    /// - `12+hdr_len..total_len-4`: sequence_header + video packet payloads + audio packet payloads
    /// - `total_len-4..total_len`: IEEE CRC32 (`u32` LE) over `0..total_len-4`
    pub fn encode_binary(&self) -> Result<Vec<u8>> {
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

        let mut video_meta = Vec::with_capacity(self.video_packets.len());
        let mut payload_len: usize = self.sequence_header.len();
        for p in &self.video_packets {
            let plen = u32::try_from(p.data.len())
                .context("Video packet length exceeds u32::MAX")?;
            payload_len = payload_len
                .checked_add(p.data.len())
                .context("GOP payload length overflow")?;
            video_meta.push((p.pts_us, p.duration_us, p.is_keyframe, plen));
        }

        let mut audio_meta = Vec::with_capacity(self.audio_packets.len());
        for p in &self.audio_packets {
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

        let seq_len = u32::try_from(self.sequence_header.len())
            .context("Sequence header length exceeds u32::MAX")?;

        let header = GopHeader {
            gop_id: self.gop_id,
            start_pts_us: self.start_pts_us,
            end_pts_us: self.end_pts_us,
            width: self.width,
            height: self.height,
            fps: self.fps,
            codec: self.codec,
            color_epoch: self.color_epoch,
            hdr_stats: self.hdr_stats,
            seq_len,
            video_meta,
            audio_meta,
            markers: &self.markers,
        };

        let hdr_bytes = serde_json::to_vec(&header)?;
        if hdr_bytes.len() > MAX_GOP_HEADER_BYTES {
            return Err(anyhow!(
                "GOP header size {} exceeds 4 MiB bound",
                hdr_bytes.len()
            ));
        }
        let hdr_len = u32::try_from(hdr_bytes.len()).context("GOP header exceeds u32")?;

        let total_len_usize = 12usize
            .checked_add(hdr_bytes.len())
            .and_then(|v| v.checked_add(payload_len))
            .and_then(|v| v.checked_add(4))
            .context("GOP record total length overflow")?;
        let total_len =
            u32::try_from(total_len_usize).context("GOP record exceeds u32::MAX bytes")?;

        let mut out = Vec::with_capacity(total_len_usize);
        out.extend_from_slice(b"LGOP");
        out.extend_from_slice(&total_len.to_le_bytes());
        out.extend_from_slice(&hdr_len.to_le_bytes());
        out.extend_from_slice(&hdr_bytes);
        out.extend_from_slice(&self.sequence_header);
        for vp in &self.video_packets {
            out.extend_from_slice(&vp.data);
        }
        for ap in &self.audio_packets {
            out.extend_from_slice(&ap.data);
        }
        let crc = crc32_ieee(&out);
        out.extend_from_slice(&crc.to_le_bytes());
        Ok(out)
    }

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

#[derive(Debug, Clone, Copy)]
pub struct DiskSlot {
    pub offset: u64,
    pub len: u64,
    pub gop_id: u64,
    pub start_pts_us: i64,
    pub end_pts_us: i64,
    pub crc32: u32,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub codec: VideoCodec,
    pub is_hdr: bool,
    pub sdr_white_level_nits_bits: u32,
}

impl DiskSlot {
    fn sdr_white_bits(epoch: ColorSpaceEpoch) -> u32 {
        match epoch {
            ColorSpaceEpoch::SdrRec709 => 0,
            ColorSpaceEpoch::HdrRec2020Pq {
                sdr_white_level_nits,
                ..
            } => sdr_white_level_nits.to_bits(),
        }
    }
}

struct RingIndex {
    mode: RingStorageMode,
    capacity_bytes: u64,
    max_duration_secs: u32,
    slots: VecDeque<DiskSlot>,
    gops: VecDeque<GopChunk>,
    total_bytes: u64,
}

enum WriterBackend {
    DiskCircular {
        writer: File,
        capacity_bytes: u64,
        write_cursor: u64,
    },
    RamOnly,
}

/// Exclusive disk-ring writer handle (`lumaclip-ring-io`).
/// Never holds `RingIndex` mutex across disk `seek`/`write_all`.
pub struct RingWriter {
    backend: WriterBackend,
    index: Arc<Mutex<RingIndex>>,
}

/// Non-blocking snapshot handle (`Clone + Send + Sync`) safe to share with save-muxer threads
/// and telemetry readers without blocking on writer disk I/O.
#[derive(Clone)]
pub struct RingSnapshotter {
    mode: RingStorageMode,
    ring_path: Arc<PathBuf>,
    index: Arc<Mutex<RingIndex>>,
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

/// Opens a split non-blocking circular ring (`RingWriter` for the I/O thread,
/// `RingSnapshotter` for telemetry & off-thread save muxing).
pub fn open_split(
    mode: RingStorageMode,
    ring_path: &Path,
    max_duration_secs: u32,
    max_bitrate_kbps: u32,
) -> Result<(RingWriter, RingSnapshotter)> {
    match mode {
        RingStorageMode::DiskCircular => {
            if let Some(parent) = ring_path.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)?;
                }
            }

            // Size ring file with 1.35x headroom over max duration * max bitrate (min 64 MB)
            let est_bytes = (max_duration_secs as u64)
                .saturating_mul((max_bitrate_kbps as u64 + 1024) * 1000 / 8);
            let requested_bytes = ((est_bytes.saturating_mul(135)) / 100).max(MIN_RING_CAPACITY_BYTES);
            let capacity_bytes = clamp_capacity_by_free_space(ring_path, requested_bytes);

            let mut writer = OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .open(ring_path)
                .with_context(|| {
                    format!("Failed to open circular ring file {}", ring_path.display())
                })?;
            writer
                .set_len(capacity_bytes)
                .context("Failed to pre-allocate circular ring file")?;

            // Write 64-byte superblock header at offset 0..64
            let mut superblock = [0u8; SUPERBLOCK_SIZE as usize];
            superblock[0..8].copy_from_slice(SUPERBLOCK_MAGIC);
            superblock[8..12].copy_from_slice(&SUPERBLOCK_VERSION.to_le_bytes());
            superblock[16..24].copy_from_slice(&capacity_bytes.to_le_bytes());
            writer.seek(SeekFrom::Start(0))?;
            writer.write_all(&superblock)?;
            writer.flush()?;

            tracing::info!(
                "Pre-allocated circular disk ring at {} ({} MB, {}s window)",
                ring_path.display(),
                capacity_bytes / (1024 * 1024),
                max_duration_secs
            );

            let path_buf = ring_path.to_path_buf();
            let index = Arc::new(Mutex::new(RingIndex {
                mode,
                capacity_bytes,
                max_duration_secs,
                slots: VecDeque::with_capacity(max_duration_secs as usize + 8),
                gops: VecDeque::new(),
                total_bytes: 0,
            }));

            let rw = RingWriter {
                backend: WriterBackend::DiskCircular {
                    writer,
                    capacity_bytes,
                    write_cursor: SUPERBLOCK_SIZE,
                },
                index: Arc::clone(&index),
            };
            let rs = RingSnapshotter {
                mode,
                ring_path: Arc::new(path_buf),
                index,
            };
            Ok((rw, rs))
        }
        RingStorageMode::RamOnly => {
            let path_buf = ring_path.to_path_buf();
            let index = Arc::new(Mutex::new(RingIndex {
                mode,
                capacity_bytes: 0,
                max_duration_secs,
                slots: VecDeque::new(),
                gops: VecDeque::with_capacity(max_duration_secs as usize + 8),
                total_bytes: 0,
            }));

            let rw = RingWriter {
                backend: WriterBackend::RamOnly,
                index: Arc::clone(&index),
            };
            let rs = RingSnapshotter {
                mode,
                ring_path: Arc::new(path_buf),
                index,
            };
            Ok((rw, rs))
        }
    }
}

fn clamp_capacity_by_free_space(ring_path: &Path, requested_bytes: u64) -> u64 {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let dir = ring_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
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
        if ok != 0 && free_avail > 0 {
            let max_safe = (free_avail.saturating_mul(80) / 100).max(MIN_RING_CAPACITY_BYTES);
            if requested_bytes > max_safe {
                tracing::warn!(
                    "Low disk space ({} MB free): clamping ring capacity from {} MB to {} MB",
                    free_avail / (1024 * 1024),
                    requested_bytes / (1024 * 1024),
                    max_safe / (1024 * 1024)
                );
                return max_safe;
            }
        }
    }
    #[cfg(not(windows))]
    let _ = ring_path;

    requested_bytes.max(MIN_RING_CAPACITY_BYTES)
}

impl RingWriter {
    /// Appends one completed 1-second GOP into the ring.
    /// Encodes and writes to disk **without** holding `RingIndex` mutex, and only updates
    /// `RingIndex` / evicts overwritten slots after `write_all` succeeds.
    pub fn push_gop(&mut self, gop: GopChunk) -> Result<()> {
        match &mut self.backend {
            WriterBackend::DiskCircular {
                writer,
                capacity_bytes,
                write_cursor,
            } => {
                let encoded = gop.encode_binary()?;
                let len = encoded.len() as u64;
                let data_capacity = capacity_bytes.saturating_sub(SUPERBLOCK_SIZE);
                if len > data_capacity {
                    return Err(anyhow!(
                        "Single GOP ({len} bytes) exceeds ring data capacity ({data_capacity} bytes)"
                    ));
                }

                let crc32 = u32::from_le_bytes([
                    encoded[encoded.len() - 4],
                    encoded[encoded.len() - 3],
                    encoded[encoded.len() - 2],
                    encoded[encoded.len() - 1],
                ]);

                let prev_cursor = *write_cursor;
                let wrapped = prev_cursor + len > *capacity_bytes;
                let start_off = if wrapped { SUPERBLOCK_SIZE } else { prev_cursor };
                let end_off = start_off + len;

                // Perform disk I/O without holding RingIndex mutex
                writer.seek(SeekFrom::Start(start_off))?;
                writer.write_all(&encoded)?;
                *write_cursor = end_off;

                let new_slot = DiskSlot {
                    offset: start_off,
                    len,
                    gop_id: gop.gop_id,
                    start_pts_us: gop.start_pts_us,
                    end_pts_us: gop.end_pts_us,
                    crc32,
                    width: gop.width,
                    height: gop.height,
                    fps: gop.fps,
                    codec: gop.codec,
                    is_hdr: gop.color_epoch.is_hdr(),
                    sdr_white_level_nits_bits: DiskSlot::sdr_white_bits(gop.color_epoch),
                };

                // Lock RingIndex briefly only after write_all succeeds
                let mut idx = self.index.lock();
                if wrapped {
                    while let Some(front) = idx.slots.front() {
                        if front.offset >= prev_cursor {
                            idx.slots.pop_front();
                        } else {
                            break;
                        }
                    }
                }
                while let Some(front) = idx.slots.front() {
                    let f_end = front.offset + front.len;
                    if front.offset < end_off && f_end > start_off {
                        idx.slots.pop_front();
                    } else {
                        break;
                    }
                }

                idx.slots.push_back(new_slot);

                let max_window_us = (idx.max_duration_secs as i64 + 4) * 1_000_000;
                let newest_end = gop.end_pts_us;
                while idx.slots.len() > 2 {
                    if let Some(front) = idx.slots.front() {
                        if newest_end - front.end_pts_us > max_window_us {
                            idx.slots.pop_front();
                            continue;
                        }
                    }
                    break;
                }
                Ok(())
            }
            WriterBackend::RamOnly => {
                let approx_sz: u64 = gop
                    .video_packets
                    .iter()
                    .map(|v| v.data.len() as u64)
                    .sum::<u64>()
                    + gop
                        .audio_packets
                        .iter()
                        .map(|a| a.data.len() as u64)
                        .sum::<u64>();
                let newest_end = gop.end_pts_us;

                let mut idx = self.index.lock();
                idx.gops.push_back(gop);
                idx.total_bytes += approx_sz;

                let max_window_us = (idx.max_duration_secs as i64 + 4) * 1_000_000;
                while idx.gops.len() > 2 {
                    if let Some(front) = idx.gops.front() {
                        if newest_end - front.end_pts_us > max_window_us {
                            if let Some(evicted) = idx.gops.pop_front() {
                                let ev_sz: u64 = evicted
                                    .video_packets
                                    .iter()
                                    .map(|v| v.data.len() as u64)
                                    .sum::<u64>()
                                    + evicted
                                        .audio_packets
                                        .iter()
                                        .map(|a| a.data.len() as u64)
                                        .sum::<u64>();
                                idx.total_bytes = idx.total_bytes.saturating_sub(ev_sz);
                            }
                            continue;
                        }
                    }
                    break;
                }
                Ok(())
            }
        }
    }
}

impl RingSnapshotter {
    pub fn buffered_secs(&self) -> u32 {
        let idx = self.index.lock();
        match idx.mode {
            RingStorageMode::DiskCircular => {
                let (Some(front), Some(back)) = (idx.slots.front(), idx.slots.back()) else {
                    return 0;
                };
                let span = (back.end_pts_us - front.start_pts_us).max(0);
                (((span + 500_000) / 1_000_000).max(1)) as u32
            }
            RingStorageMode::RamOnly => {
                let (Some(front), Some(back)) = (idx.gops.front(), idx.gops.back()) else {
                    return 0;
                };
                let span = (back.end_pts_us - front.start_pts_us).max(0);
                (((span + 500_000) / 1_000_000).max(1)) as u32
            }
        }
    }

    /// Seconds of footage a save of the whole length would really hold: what
    /// [`Self::snapshot_slots`] would hand out, with the breaks in it left out.
    pub fn saveable_secs(&self) -> u32 {
        self.buffered_secs()
    }

    pub fn disk_footprint_mb(&self) -> f32 {
        let idx = self.index.lock();
        match idx.mode {
            RingStorageMode::DiskCircular => idx.capacity_bytes as f32 / (1024.0 * 1024.0),
            RingStorageMode::RamOnly => 0.0,
        }
    }

    /// Id of the newest GOP committed to the ring index (`None` while the ring is empty).
    pub fn newest_gop_id(&self) -> Option<u64> {
        let idx = self.index.lock();
        match idx.mode {
            RingStorageMode::DiskCircular => idx.slots.back().map(|s| s.gop_id),
            RingStorageMode::RamOnly => idx.gops.back().map(|g| g.gop_id),
        }
    }

    /// Waits until GOP `gop_id` (or a newer one) has been committed by the ring I/O thread.
    /// Returns `false` if it did not arrive within `timeout` (e.g. the GOP was dropped because
    /// the I/O channel was full); callers should then save whatever is already in the ring.
    pub fn wait_for_gop(&self, gop_id: u64, timeout: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if self.newest_gop_id().is_some_and(|newest| newest >= gop_id) {
                return true;
            }
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// The backend this ring really uses. It can differ from the configured storage mode when
    /// the disk ring could not be opened and the recorder fell back to RAM.
    pub fn mode(&self) -> RingStorageMode {
        self.mode
    }

    /// Snapshots metadata slots for the last `duration_secs` of the latest consistent epoch
    /// and contiguous post-gap run without reading disk payloads.
    pub fn snapshot_slots(&self, duration_secs: u32) -> Result<Vec<DiskSlot>> {
        let target_us = (duration_secs as i64) * 1_000_000;
        let idx = self.index.lock();
        if idx.mode != RingStorageMode::DiskCircular {
            return Ok(Vec::new());
        }
        let Some(newest) = idx.slots.back() else {
            return Ok(Vec::new());
        };
        let newest_end = newest.end_pts_us;
        let newest_id = newest.gop_id;
        let selected: Vec<DiskSlot> = idx
            .slots
            .iter()
            .copied()
            .filter(|s| newest_end - s.end_pts_us < target_us || s.gop_id == newest_id)
            .collect();
        drop(idx);

        Ok(filter_latest_consistent_slot_epoch(selected))
    }

    /// Reads and CRC32-verifies one `DiskSlot` from `ring.luma`, also verifying `gop_id == slot.gop_id`
    /// to detect concurrent ring wraparound overwrite.
    pub fn read_gop_slot(&self, slot: &DiskSlot) -> Result<GopChunk> {
        self.slot_reader()?.read(slot)
    }

    /// For reading many slots of one snapshot, as a clip save does (every slot, twice, with
    /// a reader for each of the two passes): a reader opens the ring file once and uses one
    /// buffer for all the slots it reads, instead of an open and a fresh buffer the size of
    /// a GOP for each.
    pub fn slot_reader(&self) -> Result<SlotReader> {
        if self.mode != RingStorageMode::DiskCircular {
            return Err(anyhow!("read_gop_slot is only valid in DiskCircular mode"));
        }
        let file = File::open(&*self.ring_path).with_context(|| {
            format!(
                "Failed to open ring for slot read: {}",
                self.ring_path.display()
            )
        })?;
        Ok(SlotReader {
            file,
            scratch: Vec::new(),
        })
    }

    /// Reads the last `duration_secs` of GOPs cleanly from the ring (always starting on an IDR keyframe)
    /// filtered to the latest consistent epoch and contiguous post-gap run.
    pub fn snapshot_last(&self, duration_secs: u32) -> Result<Vec<GopChunk>> {
        let target_us = (duration_secs as i64) * 1_000_000;
        let raw_gops = match self.mode {
            RingStorageMode::DiskCircular => {
                let selected = self.snapshot_slots(duration_secs)?;
                if selected.is_empty() {
                    return Ok(Vec::new());
                }
                let mut reader = File::open(&*self.ring_path).with_context(|| {
                    format!(
                        "Failed to open ring for read: {}",
                        self.ring_path.display()
                    )
                })?;
                let mut out = Vec::with_capacity(selected.len());
                let mut scratch = Vec::new();
                for slot in selected {
                    out.push(read_gop_slot_with_file(&mut reader, &slot, &mut scratch)?);
                }
                out
            }
            RingStorageMode::RamOnly => {
                let idx = self.index.lock();
                let Some(newest) = idx.gops.back() else {
                    return Ok(Vec::new());
                };
                let newest_end = newest.end_pts_us;
                let newest_id = newest.gop_id;
                idx.gops
                    .iter()
                    .filter(|g| newest_end - g.end_pts_us < target_us || g.gop_id == newest_id)
                    .cloned()
                    .collect()
            }
        };

        Ok(filter_latest_consistent_epoch(raw_gops))
    }
}

/// An open ring file and a buffer, for reading the slots of a snapshot one after another
/// (see [`RingSnapshotter::slot_reader`]). The recorder keeps writing to the same file
/// meanwhile; a slot it has overwritten since the snapshot is reported as an error, as
/// with [`RingSnapshotter::read_gop_slot`].
pub struct SlotReader {
    file: File,
    scratch: Vec<u8>,
}

impl SlotReader {
    pub fn read(&mut self, slot: &DiskSlot) -> Result<GopChunk> {
        read_gop_slot_with_file(&mut self.file, slot, &mut self.scratch)
    }
}

fn read_gop_slot_with_file(
    reader: &mut File,
    slot: &DiskSlot,
    scratch: &mut Vec<u8>,
) -> Result<GopChunk> {
    if slot.len < 16 || slot.len as usize > MAX_GOP_RECORD_BYTES {
        return Err(anyhow!("Invalid DiskSlot length {}", slot.len));
    }
    if slot.offset < SUPERBLOCK_SIZE {
        return Err(anyhow!(
            "Invalid DiskSlot offset {} (overlaps superblock)",
            slot.offset
        ));
    }
    scratch.resize(slot.len as usize, 0);
    reader.seek(SeekFrom::Start(slot.offset))?;
    reader.read_exact(scratch)?;

    let gop = GopChunk::decode_binary(scratch)?;
    let disk_crc = u32::from_le_bytes([
        scratch[scratch.len() - 4],
        scratch[scratch.len() - 3],
        scratch[scratch.len() - 2],
        scratch[scratch.len() - 1],
    ]);
    if disk_crc != slot.crc32 {
        return Err(anyhow!(
            "Concurrent ring overwrite detected (CRC mismatch: slot 0x{:08X} != disk 0x{:08X})",
            slot.crc32,
            disk_crc
        ));
    }
    if gop.gop_id != slot.gop_id {
        return Err(anyhow!(
            "Concurrent ring overwrite detected (gop_id {} != slot {})",
            gop.gop_id,
            slot.gop_id
        ));
    }
    Ok(gop)
}

/// Pre-allocated circular disk ring (`ring.luma`) keeping daemon RAM flat at <25 MB
/// regardless of replay duration, plus optional RAM-only backend behind the same API.
pub struct ReplayRing {
    writer: RingWriter,
    snapshotter: RingSnapshotter,
}

impl ReplayRing {
    /// Creates either a pre-allocated `DiskCircular` ring or `RamOnly`.
    pub fn open(
        mode: RingStorageMode,
        ring_path: &Path,
        max_duration_secs: u32,
        max_bitrate_kbps: u32,
    ) -> Result<Self> {
        let (writer, snapshotter) =
            open_split(mode, ring_path, max_duration_secs, max_bitrate_kbps)?;
        Ok(Self {
            writer,
            snapshotter,
        })
    }

    pub fn push_gop(&mut self, gop: GopChunk) -> Result<()> {
        self.writer.push_gop(gop)
    }

    pub fn snapshot_last(&self, duration_secs: u32) -> Result<Vec<GopChunk>> {
        self.snapshotter.snapshot_last(duration_secs)
    }

    pub fn buffered_secs(&self) -> u32 {
        self.snapshotter.buffered_secs()
    }

    pub fn disk_footprint_mb(&self) -> f32 {
        self.snapshotter.disk_footprint_mb()
    }
}

/// Disk-spilled GOP sequence file for unbounded-duration manual recordings without RAM bloat.
/// Writes length-prefixed CRC32-verified `LGOP` records sequentially and streams them back on demand.
pub struct GopSpillFile {
    path: PathBuf,
    writer: BufWriter<File>,
    count: usize,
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
            writer: BufWriter::with_capacity(512 * 1024, file),
            count: 0,
        })
    }

    pub fn push_gop(&mut self, gop: &GopChunk) -> Result<()> {
        let encoded = gop.encode_binary()?;
        self.writer.write_all(&encoded)?;
        self.count += 1;
        Ok(())
    }

    pub fn flush(&mut self) -> Result<()> {
        self.writer.flush()?;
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

fn is_contiguous_pts(prev_start: i64, prev_end: i64, curr_start: i64) -> bool {
    let gap = curr_start - prev_end;
    curr_start >= prev_start && gap <= GOP_GAP_TOLERANCE_US && gap >= -100_000
}

fn filter_latest_consistent_slot_epoch(slots: Vec<DiskSlot>) -> Vec<DiskSlot> {
    let Some(last) = slots.last() else {
        return Vec::new();
    };
    let (w, h, fps, codec, is_hdr, white_bits) = (
        last.width,
        last.height,
        last.fps,
        last.codec,
        last.is_hdr,
        last.sdr_white_level_nits_bits,
    );

    let mut start_idx = slots.len() - 1;
    for i in (0..slots.len() - 1).rev() {
        let curr = &slots[i];
        let next = &slots[i + 1];
        let epoch_match = curr.width == w
            && curr.height == h
            && curr.fps == fps
            && curr.codec == codec
            && curr.is_hdr == is_hdr
            && curr.sdr_white_level_nits_bits == white_bits;
        if epoch_match && is_contiguous_pts(curr.start_pts_us, curr.end_pts_us, next.start_pts_us) {
            start_idx = i;
        } else {
            break;
        }
    }
    slots.into_iter().skip(start_idx).collect()
}

/// Keeps only the trailing contiguous post-gap run of GOPs matching the latest
/// `width`, `height`, `fps`, `codec`, and `color_epoch`.
pub fn filter_latest_consistent_epoch(gops: Vec<GopChunk>) -> Vec<GopChunk> {
    let Some(last) = gops.last() else {
        return Vec::new();
    };
    let (w, h, fps, codec, epoch) = (
        last.width,
        last.height,
        last.fps,
        last.codec,
        last.color_epoch,
    );

    let mut start_idx = gops.len() - 1;
    for i in (0..gops.len() - 1).rev() {
        let curr = &gops[i];
        let next = &gops[i + 1];
        let epoch_match = curr.width == w
            && curr.height == h
            && curr.fps == fps
            && curr.codec == codec
            && curr.color_epoch == epoch;
        if epoch_match && is_contiguous_pts(curr.start_pts_us, curr.end_pts_us, next.start_pts_us) {
            start_idx = i;
        } else {
            break;
        }
    }
    gops.into_iter().skip(start_idx).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumaclip_core::MasteringDisplayMetadata;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    fn make_gop(id: u64, hdr: bool) -> GopChunk {
        make_gop_with(id, 3840, 2160, 60, VideoCodec::Av110Bit, hdr, 4096)
    }

    fn make_gop_with(
        id: u64,
        width: u32,
        height: u32,
        fps: u32,
        codec: VideoCodec,
        hdr: bool,
        payload_bytes: usize,
    ) -> GopChunk {
        let start = (id as i64) * 1_000_000;
        GopChunk {
            gop_id: id,
            start_pts_us: start,
            end_pts_us: start + 1_000_000,
            width,
            height,
            fps,
            codec,
            color_epoch: if hdr {
                ColorSpaceEpoch::HdrRec2020Pq {
                    mastering_display: MasteringDisplayMetadata::default(),
                    sdr_white_level_nits: 240.0,
                }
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
                duration_us: 16_667,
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

    #[test]
    fn circular_disk_ring_wraps_and_filters_hdr_epoch_cleanly() {
        let tmp = std::env::temp_dir().join("lumaclip_test_ring.luma");
        let _ = std::fs::remove_file(&tmp);

        let mut ring = ReplayRing::open(RingStorageMode::DiskCircular, &tmp, 10, 5_000).unwrap();
        // Verify 64-byte superblock header
        let mut sb = [0u8; 64];
        File::open(&tmp).unwrap().read_exact(&mut sb).unwrap();
        assert_eq!(&sb[0..8], b"LUMA_RNG");
        assert_eq!(u32::from_le_bytes([sb[8], sb[9], sb[10], sb[11]]), 1);
        let cap = u64::from_le_bytes(sb[16..24].try_into().unwrap());
        assert!(cap >= MIN_RING_CAPACITY_BYTES);

        // Push 3 SDR GOPs then 6 HDR GOPs
        for i in 0..3 {
            ring.push_gop(make_gop(i, false)).unwrap();
        }
        for i in 3..9 {
            ring.push_gop(make_gop(i, true)).unwrap();
        }

        let snap = ring.snapshot_last(10).unwrap();
        // Should cleanly drop the 3 pre-switch SDR GOPs and keep all 6 HDR GOPs
        assert_eq!(snap.len(), 6);
        assert_eq!(snap.first().unwrap().gop_id, 3);
        assert_eq!(snap.last().unwrap().gop_id, 8);
        assert!(snap.iter().all(|g| g.color_epoch.is_hdr()));

        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn multi_lap_vbr_ring_wraparound_preserves_latest_gops_and_superblock() {
        let tmp = std::env::temp_dir().join("lumaclip_test_multilap.luma");
        let _ = std::fs::remove_file(&tmp);

        // Minimum ring is 64 MB; write 25 variable-size ~4 MB GOPs (~100 MB total -> wraps across superblock!)
        let (mut writer, snapshotter) =
            open_split(RingStorageMode::DiskCircular, &tmp, 30, 5_000).unwrap();
        let mut expected_ids = Vec::new();
        for i in 0..25u64 {
            let sz = if i % 2 == 0 {
                4 * 1024 * 1024
            } else {
                3 * 1024 * 1024 + 512 * 1024
            };
            writer
                .push_gop(make_gop_with(i, 3840, 2160, 60, VideoCodec::Av110Bit, true, sz))
                .unwrap();
            expected_ids.push(i);
        }

        // Superblock must remain untouched after wraparound
        let mut sb = [0u8; 64];
        File::open(&tmp).unwrap().read_exact(&mut sb).unwrap();
        assert_eq!(&sb[0..8], b"LUMA_RNG");

        let snap = snapshotter.snapshot_last(10).unwrap();
        assert!(!snap.is_empty());
        assert_eq!(snap.last().unwrap().gop_id, 24);
        // Must have evicted wrapped-over oldest slots and kept contiguous latest GOPs
        for w in snap.windows(2) {
            assert_eq!(w[1].gop_id, w[0].gop_id + 1);
        }

        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn crc32_corruption_and_stale_slot_overwrite_are_detected() {
        let tmp = std::env::temp_dir().join("lumaclip_test_crc.luma");
        let _ = std::fs::remove_file(&tmp);

        let (mut writer, snapshotter) =
            open_split(RingStorageMode::DiskCircular, &tmp, 10, 5_000).unwrap();
        writer.push_gop(make_gop(0, false)).unwrap();
        writer.push_gop(make_gop(1, false)).unwrap();

        let slots = snapshotter.snapshot_slots(10).unwrap();
        assert_eq!(slots.len(), 2);
        let first_slot = slots[0];
        assert!(snapshotter.read_gop_slot(&first_slot).is_ok());

        // Corrupt 1 payload byte inside slot[0] on disk
        {
            let mut f = OpenOptions::new().read(true).write(true).open(&tmp).unwrap();
            let corrupt_off = first_slot.offset + 200;
            let mut byte = [0u8; 1];
            f.seek(SeekFrom::Start(corrupt_off)).unwrap();
            f.read_exact(&mut byte).unwrap();
            byte[0] ^= 0x5A;
            f.seek(SeekFrom::Start(corrupt_off)).unwrap();
            f.write_all(&byte).unwrap();
            f.flush().unwrap();
        }

        let err = snapshotter.read_gop_slot(&first_slot).unwrap_err();
        assert!(
            err.to_string().contains("CRC32"),
            "expected CRC32 error, got: {err}"
        );
        assert!(snapshotter.snapshot_last(10).is_err());

        // Also test decode_binary hdr_len > 4 MiB guard
        let mut bad = vec![0u8; 32];
        bad[0..4].copy_from_slice(b"LGOP");
        bad[4..8].copy_from_slice(&32u32.to_le_bytes());
        bad[8..12].copy_from_slice(&((5 * 1024 * 1024) as u32).to_le_bytes());
        let crc = crc32_ieee(&bad[..28]);
        bad[28..32].copy_from_slice(&crc.to_le_bytes());
        let err = GopChunk::decode_binary(&bad).unwrap_err();
        assert!(err.to_string().contains("4 MiB"), "got: {err}");

        // Stale DiskSlot overwritten by wraparound must fail read_gop_slot with overwrite/CRC error
        let wrap_tmp = std::env::temp_dir().join("lumaclip_test_stale_slot.luma");
        let _ = std::fs::remove_file(&wrap_tmp);
        let (mut w2, s2) = open_split(RingStorageMode::DiskCircular, &wrap_tmp, 30, 5_000).unwrap();
        w2.push_gop(make_gop_with(10, 3840, 2160, 60, VideoCodec::Av110Bit, false, 4 * 1024 * 1024))
            .unwrap();
        let stale_slot = s2.snapshot_slots(30).unwrap()[0];
        assert!(s2.read_gop_slot(&stale_slot).is_ok());
        // Write 17 x 4 MB GOPs (~68 MB) to wrap around 64 MB ring and overwrite slot 10
        for id in 11..28u64 {
            w2.push_gop(make_gop_with(id, 3840, 2160, 60, VideoCodec::Av110Bit, false, 4 * 1024 * 1024))
                .unwrap();
        }
        assert!(
            s2.read_gop_slot(&stale_slot).is_err(),
            "stale slot overwritten by ring wrap must fail verification"
        );
        let _ = std::fs::remove_file(&wrap_tmp);

        let _ = std::fs::remove_file(&tmp);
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
        let mut record = gop.encode_binary().unwrap();
        let body = record.len() - 4;
        let old_crc = crc32_ieee_bytewise(&record[..body]);
        assert_eq!(record[body..], old_crc.to_le_bytes());
        record[body..].copy_from_slice(&old_crc.to_le_bytes());
        assert_eq!(GopChunk::decode_binary(&record).unwrap().gop_id, 7);
    }

    /// Saving a clip reads every slot of a snapshot through one reader, and does so twice
    /// (a reader per pass). Here one reader is put through both rounds.
    #[test]
    fn one_slot_reader_reads_a_whole_snapshot_and_refuses_an_overwritten_slot() {
        let tmp = std::env::temp_dir().join("lumaclip_test_slot_reader.luma");
        let _ = std::fs::remove_file(&tmp);
        let (mut writer, snapshotter) =
            open_split(RingStorageMode::DiskCircular, &tmp, 30, 5_000).unwrap();
        // GOPs of very different sizes: the reader's one buffer grows and shrinks with them.
        let sizes = [4 * 1024 * 1024, 16, 3 * 1024 * 1024, 700_000, 4 * 1024 * 1024];
        for (id, size) in sizes.iter().enumerate() {
            writer
                .push_gop(make_gop_with(id as u64, 3840, 2160, 60, VideoCodec::Av110Bit, false, *size))
                .unwrap();
        }
        let slots = snapshotter.snapshot_slots(30).unwrap();
        assert_eq!(slots.len(), sizes.len());

        let mut reader = snapshotter.slot_reader().unwrap();
        // Forwards, then backwards: the order must not matter, nor what was read before.
        for slot in slots.iter().chain(slots.iter().rev()) {
            let gop = reader.read(slot).unwrap();
            assert_eq!(gop.gop_id, slot.gop_id);
            let video = &gop.video_packets[0].data;
            assert_eq!(video.len(), sizes[slot.gop_id as usize]);
            assert!(video.iter().all(|b| *b == slot.gop_id as u8));
            assert_eq!(gop.audio_packets[0].data, vec![0xAA; 256]);
            // The same as a read on its own gives.
            let alone = snapshotter.read_gop_slot(slot).unwrap();
            assert_eq!(alone.video_packets[0].data, *video);
        }

        // The recorder writes on. Once it has gone round the ring, the oldest slot of the
        // snapshot holds other footage, and the reader (opened before that) says so.
        for id in 5..25u64 {
            writer
                .push_gop(make_gop_with(id, 3840, 2160, 60, VideoCodec::Av110Bit, false, 4 * 1024 * 1024))
                .unwrap();
        }
        assert!(reader.read(&slots[0]).is_err());
        // What is in the ring now is still readable through it.
        let newest = *snapshotter.snapshot_slots(30).unwrap().last().unwrap();
        assert_eq!(reader.read(&newest).unwrap().gop_id, 24);

        // A ring kept in memory has no slots on disk.
        let (_ram_writer, ram) = open_split(RingStorageMode::RamOnly, &tmp, 30, 5_000).unwrap();
        assert!(ram.slot_reader().is_err());

        drop(reader);
        drop(writer);
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn open_split_concurrent_writer_and_snapshotter_stress() {
        let tmp = std::env::temp_dir().join("lumaclip_test_split_stress.luma");
        let _ = std::fs::remove_file(&tmp);

        let (mut writer, snapshotter) =
            open_split(RingStorageMode::DiskCircular, &tmp, 12, 10_000).unwrap();
        // Pre-seed 4 GOPs
        for i in 0..4u64 {
            writer
                .push_gop(make_gop_with(i, 1920, 1080, 60, VideoCodec::Av110Bit, false, 128 * 1024))
                .unwrap();
        }

        let done = Arc::new(AtomicBool::new(false));
        let done_reader = Arc::clone(&done);
        let snap_clone = snapshotter.clone();

        let reader_thread = std::thread::spawn(move || {
            let mut reads = 0usize;
            while !done_reader.load(Ordering::Relaxed) {
                let gops = snap_clone.snapshot_last(5).unwrap();
                assert!(!gops.is_empty());
                for w in gops.windows(2) {
                    assert_eq!(w[1].gop_id, w[0].gop_id + 1);
                }
                reads += 1;
                std::thread::sleep(Duration::from_millis(1));
            }
            reads
        });

        for i in 4..40u64 {
            writer
                .push_gop(make_gop_with(i, 1920, 1080, 60, VideoCodec::Av110Bit, false, 128 * 1024))
                .unwrap();
            std::thread::sleep(Duration::from_millis(1));
        }
        done.store(true, Ordering::Relaxed);
        let reads = reader_thread.join().unwrap();
        assert!(reads > 0);
        assert!(snapshotter.buffered_secs() >= 4);
        assert!(snapshotter.disk_footprint_mb() >= 64.0);

        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn filter_consistent_epoch_checks_fps_color_epoch_and_time_gaps() {
        // Gap between gop 1 and gop 2 (gop 2 starts at 4s instead of 2s)
        let g0 = make_gop(0, true);
        let g1 = make_gop(1, true);
        let g2 = make_gop(4, true); // post-gap
        let mut g3 = make_gop(5, true);
        g3.fps = 120; // FPS switch on latest!
        let out = filter_latest_consistent_epoch(vec![g0.clone(), g1.clone(), g2.clone(), g3.clone()]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].gop_id, 5);

        // Post-gap contiguous run with matching FPS/color_epoch
        let g4 = make_gop(5, true);
        let out2 = filter_latest_consistent_epoch(vec![g0, g1, g2, g4]);
        assert_eq!(out2.len(), 2);
        assert_eq!(out2[0].gop_id, 4);
        assert_eq!(out2[1].gop_id, 5);

        // ColorSpaceEpoch sdr_white_level_nits mismatch splits epoch
        let a = make_gop(0, true);
        let mut b = make_gop(1, true);
        b.color_epoch = ColorSpaceEpoch::HdrRec2020Pq {
            mastering_display: MasteringDisplayMetadata::default(),
            sdr_white_level_nits: 160.0,
        };
        let out3 = filter_latest_consistent_epoch(vec![a, b]);
        assert_eq!(out3.len(), 1);
        assert_eq!(out3[0].gop_id, 1);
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
    fn three_second_gops_report_accurate_buffered_secs_and_short_snapshots() {
        let (mut writer, snapshotter) =
            open_split(RingStorageMode::RamOnly, Path::new("unused"), 15, 12_000).unwrap();

        let mut g0 = make_gop(0, false);
        g0.end_pts_us = g0.start_pts_us + 3_000_000;
        writer.push_gop(g0).unwrap();
        assert_eq!(snapshotter.buffered_secs(), 3);

        let short = snapshotter.snapshot_last(1).unwrap();
        assert_eq!(short.len(), 1);
        assert_eq!(short[0].gop_id, 0);

        let mut g1 = make_gop(1, false);
        g1.start_pts_us = 3_000_000;
        g1.end_pts_us = 6_000_000;
        writer.push_gop(g1).unwrap();
        assert_eq!(snapshotter.buffered_secs(), 6);
        assert_eq!(snapshotter.snapshot_last(5).unwrap().len(), 2);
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

    /// A stretch of the file that cannot be read, as a failing disk sector would be: a
    /// Windows byte-range lock held through another handle (released when it is dropped).
    #[cfg(windows)]
    #[test]
    fn a_spill_with_an_unreadable_stretch_reports_what_comes_before_it() {
        use std::os::windows::io::AsRawHandle;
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

        let holder = OpenOptions::new().read(true).write(true).open(&path).unwrap();
        let tail = len - 4096;
        let locked = unsafe {
            LockFile(holder.as_raw_handle(), tail as u32, (tail >> 32) as u32, 4096, 0)
        };
        assert_ne!(locked, 0, "could not lock the end of the file");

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
    fn wait_for_gop_sees_gops_committed_by_the_writer_and_times_out_otherwise() {
        let (mut writer, snapshotter) =
            open_split(RingStorageMode::RamOnly, Path::new("unused.luma"), 30, 20_000).unwrap();
        assert_eq!(snapshotter.newest_gop_id(), None);
        assert!(!snapshotter.wait_for_gop(0, Duration::from_millis(20)));

        let snap = snapshotter.clone();
        let waiter = std::thread::spawn(move || snap.wait_for_gop(1, Duration::from_secs(5)));
        writer.push_gop(make_gop(0, false)).unwrap();
        std::thread::sleep(Duration::from_millis(30));
        writer.push_gop(make_gop(1, false)).unwrap();
        assert!(waiter.join().unwrap());
        assert_eq!(snapshotter.newest_gop_id(), Some(1));
        // An older id is already satisfied; a future one times out.
        assert!(snapshotter.wait_for_gop(0, Duration::from_millis(1)));
        assert!(!snapshotter.wait_for_gop(2, Duration::from_millis(20)));
    }
}
