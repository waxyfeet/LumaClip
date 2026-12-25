use crate::replay::{whole_ms, ClipGap, PieceInfo, StreamFormat, WhiteLevels, CUT_GAP_US};
use crate::ring::{GopChunk, ReplaySnapshot, StoredAudioPacket};
use anyhow::{anyhow, Context, Result};
use lumaclip_core::{
    AudioTrackMeta, HdrLightStats, HighlightMarker, MasteringDisplayMetadata, PerSecondNitSample,
    VideoCodec,
};
use std::borrow::Borrow;
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const VIDEO_TIMESCALE: u32 = 90_000;
const AUDIO_TIMESCALE: u32 = 48_000;
const AAC_SAMPLES_PER_FRAME: u32 = 1024;
/// Standard ISO 14496-3 AudioSpecificConfig for 48 kHz Stereo AAC-LC.
const AAC_LC_48KHZ_STEREO_ASC: [u8; 2] = [0x11, 0x90];
/// Spec-compliant ISO 14496-3 silent raw 48 kHz stereo AAC-LC frame (CPE with max_sfb=0 + ID_END).
const AAC_SILENT_FRAME: [u8; 7] = [0x20, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0E];
/// How far sound may be from its place in the clip before it is put right. Nobody hears less.
const SOUND_TOLERANCE_US: i64 = 32_000;
/// The extended 64-bit header of the `mdat` box.
const MDAT_HEADER_BYTES: u64 = 16;
/// What a clip is called until it is complete: its own name and this.
const UNFINISHED_SUFFIX: &str = ".lumaclip-tmp";

#[derive(Debug, Clone)]
pub struct MuxResult {
    pub duration_ms: u64,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub codec: VideoCodec,
    pub is_hdr: bool,
    pub hdr_stats: HdrLightStats,
    pub mastering_display: Option<MasteringDisplayMetadata>,
    pub file_size_bytes: u64,
    pub tracks: Vec<AudioTrackMeta>,
    pub markers: Vec<HighlightMarker>,
    pub nit_timeline: Vec<PerSecondNitSample>,
    /// GOPs written to this file. Fewer than the reader supplied when the recording changed
    /// its format part-way: the file ends there and the caller can mux the remainder as a
    /// separate clip.
    pub gops_muxed: usize,
    /// The breaks in the recording that are cut out of the clip, oldest first.
    pub gaps: Vec<ClipGap>,
    /// Footage of the replay that could not be read any more: the recorder had written over
    /// it already, or the drive failed. It is missing at the beginning, or is one of `gaps`.
    pub unreadable_ms: u64,
    /// How bright Windows showed white for most of the clip (HDR only).
    pub sdr_white_nits: Option<f32>,
    /// When the clip ends, on the clock of the time stamps.
    pub end_pts_us: i64,
    pub timings: MuxTimings,
}

/// How long the parts of writing a clip took, for the log: when a save feels slow this
/// says whether it was reading the footage back, writing the file, or the drive.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MuxTimings {
    /// Reading the footage back.
    pub read: Duration,
    /// Writing the file.
    pub write: Duration,
    /// Waiting for the drive to confirm that the whole file is on it.
    pub flush: Duration,
    /// Giving the finished file its name. Next to nothing, unless a scanner or indexer
    /// holds the new file and the rename has to be tried again.
    pub rename: Duration,
}

/// Whether a file in the clips folder is a clip that never got finished, because the program
/// or the computer went down while it was being written. A clip that is being written right
/// now has such a name too, but Windows does not let anyone delete that one.
///
/// Earlier versions called theirs `Game_2026-01-31_20-15-00_123_1a2b3c4d.mp4.tmp`.
pub fn is_unfinished_output(name: &str) -> bool {
    const CLIP_NAME_END: &[u8] = b"_dddd-dd-dd_dd-dd-dd_ddd_xxxxxxxx";
    let is_clip_name = |stem: &str| {
        let end = stem.len().checked_sub(CLIP_NAME_END.len());
        end.is_some_and(|at| {
            let found = stem.as_bytes()[at..].iter();
            found.zip(CLIP_NAME_END).all(|(c, expected)| match expected {
                b'd' => c.is_ascii_digit(),
                b'x' => c.is_ascii_hexdigit(),
                _ => c == expected,
            })
        })
    };
    name.ends_with(UNFINISHED_SUFFIX) || name.strip_suffix(".mp4.tmp").is_some_and(is_clip_name)
}

/// The file a clip is written to before it gets its real name. Whatever goes wrong until
/// then, a panic included, it is removed again.
struct UnfinishedFile {
    path: PathBuf,
}

impl UnfinishedFile {
    fn beside(output_path: &Path) -> Self {
        let mut name = output_path.file_name().unwrap_or_default().to_os_string();
        name.push(UNFINISHED_SUFFIX);
        Self {
            path: output_path.with_file_name(name),
        }
    }

    fn create(&self) -> Result<File> {
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // Others may read it, nobody may delete it.
            const FILE_SHARE_READ: u32 = 1;
            options.share_mode(FILE_SHARE_READ);
        }
        options
            .open(&self.path)
            .with_context(|| format!("Failed to create temp MP4 at {}", self.path.display()))
    }

    /// Gives the file its real name. A scanner or indexer can hold the brand-new file for a
    /// moment, so this tries a few times before it gives up.
    fn rename_to(self, output_path: &Path) -> Result<()> {
        let mut rename_res = std::fs::rename(&self.path, output_path);
        for attempt in 1..=4u64 {
            if rename_res.is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100 * attempt));
            rename_res = std::fs::rename(&self.path, output_path);
        }
        // Keep the I/O error itself: callers tell "the disk or folder is the problem"
        // from "the recording is the problem" by it.
        rename_res.map_err(|e| {
            anyhow::Error::new(e).context(format!(
                "Failed to atomically rename {} -> {}",
                self.path.display(),
                output_path.display()
            ))
        })
    }
}

impl Drop for UnfinishedFile {
    fn drop(&mut self) {
        // Not there any more when it got its real name.
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Where the pieces go in the clip. After a long break (Pause, a private window, an outage)
/// the next piece follows directly on the last one; a short break keeps its length.
#[derive(Default)]
struct ClipClock {
    /// Taken off every time stamp of the current piece, this gives its place in the clip.
    shift_us: i64,
    /// When the last picture so far ends, by the time stamps.
    end_us: Option<i64>,
    gaps: Vec<ClipGap>,
}

impl ClipClock {
    /// Goes on to the next piece. `true` when it starts anew: it is the first one, or what
    /// was before it is cut out.
    fn enter(&mut self, piece: &PieceInfo) -> bool {
        let Some(end_us) = self.end_us.replace(piece.until_us) else {
            self.shift_us = piece.from_us;
            return true;
        };
        let gap_us = piece.from_us - end_us;
        if gap_us <= CUT_GAP_US {
            return false;
        }
        self.gaps.push(ClipGap {
            at_ms: whole_ms(end_us - self.shift_us),
            length_ms: whole_ms(gap_us),
        });
        self.shift_us += gap_us;
        true
    }
}

/// How long that many frames of sound last.
fn sound_us(frames: usize) -> i64 {
    frames as i64 * AAC_SAMPLES_PER_FRAME as i64 * 1_000_000 / AUDIO_TIMESCALE as i64
}

/// How many whole frames of sound fit into a stretch of time.
fn sound_frames(us: i64) -> usize {
    (us.max(0) * AUDIO_TIMESCALE as i64 / (AAC_SAMPLES_PER_FRAME as i64 * 1_000_000)) as usize
}

/// A track of sound. Its frames all have the same length, so where one is heard follows from
/// how many there are before it.
struct SoundTrack {
    name: String,
    /// Where its first frame begins in the clip. Negative when the first picture was taken
    /// in the middle of that frame.
    start_us: i64,
    sizes: Vec<u32>,
    chunks: Vec<(u32, u64)>,
}

impl SoundTrack {
    /// How many frames of silence have to go before the sound that belongs at `at_us`.
    /// `None`: it is left out, because there is other sound in its place already.
    fn silence_before(&mut self, at_us: i64) -> Option<usize> {
        if self.sizes.is_empty() {
            let frames = sound_frames(at_us);
            // What is less than a frame goes into the edit list.
            self.start_us = at_us - sound_us(frames);
            return Some(frames);
        }
        // From the count of all frames, not from the last packet: a difference too small to
        // matter must not add up over hours.
        let late_us = at_us - self.start_us - sound_us(self.sizes.len());
        if late_us < -SOUND_TOLERANCE_US {
            None
        } else if late_us > SOUND_TOLERANCE_US {
            Some(sound_frames(late_us + sound_us(1) / 2))
        } else {
            Some(0)
        }
    }
}

/// A clip that is being written. The pieces go to the file one after another; what the
/// tables at its front have to say about them is collected on the way.
struct ClipInProgress {
    format: StreamFormat,
    width: u32,
    height: u32,
    fps: u32,
    codec: VideoCodec,
    is_hdr: bool,
    mastering_display: Option<MasteringDisplayMetadata>,
    seq_header: Vec<u8>,
    pieces: usize,
    clock: ClipClock,
    /// Bytes of footage written so far. The tables count from the first one.
    written: u64,
    /// When each picture was taken, from the first one on.
    picture_us: Vec<i64>,
    last_picture_length_us: i64,
    picture_sizes: Vec<u32>,
    keyframes: Vec<u32>,
    picture_chunks: Vec<(u32, u64)>,
    sound: BTreeMap<u8, SoundTrack>,
    /// Sound that was recorded after the last picture of a piece. The next piece shows
    /// whether the recording went on, or whether this is from a break that is cut out.
    late_sound: Vec<StoredAudioPacket>,
    hdr_stats: HdrLightStats,
    white_levels: WhiteLevels,
    markers: Vec<HighlightMarker>,
    nit_timeline: Vec<PerSecondNitSample>,
}

impl ClipInProgress {
    fn new(first: &GopChunk) -> Self {
        Self {
            format: StreamFormat::of(first),
            width: first.width,
            height: first.height,
            fps: first.fps.max(1),
            codec: first.codec,
            is_hdr: first.color_epoch.is_hdr(),
            mastering_display: first.color_epoch.mastering_display(),
            seq_header: Vec::new(),
            pieces: 0,
            clock: ClipClock::default(),
            written: 0,
            picture_us: Vec::new(),
            last_picture_length_us: 0,
            picture_sizes: Vec::new(),
            keyframes: Vec::new(),
            picture_chunks: Vec::new(),
            sound: BTreeMap::new(),
            late_sound: Vec::new(),
            hdr_stats: HdrLightStats::default(),
            white_levels: WhiteLevels::default(),
            markers: Vec::new(),
            nit_timeline: Vec::new(),
        }
    }

    /// Writes one piece. `false`: it cannot be in this file, because the file describes size,
    /// codec, colour space and stream header once, for all of its pictures.
    fn add(&mut self, gop: &GopChunk, out: &mut impl Write) -> Result<bool> {
        let piece = PieceInfo::of(gop);
        if !self.format.take_in(&piece.format) {
            return Ok(false);
        }
        self.pieces += 1;
        if gop.video_packets.is_empty() {
            return Ok(true); // nothing to see, and no place in the clip
        }
        let starts_anew = self.clock.enter(&piece);
        let shift_us = self.clock.shift_us;

        if !has_valid_seq_header(self.codec, &self.seq_header)
            && has_valid_seq_header(self.codec, &gop.sequence_header)
        {
            self.seq_header = gop.sequence_header.clone();
        }
        self.hdr_stats.merge(gop.hdr_stats);
        self.white_levels.add(&piece);
        self.nit_timeline.push(PerSecondNitSample {
            sec_offset: (((piece.from_us - shift_us).max(0) + 500_000) / 1_000_000) as u32,
            peak_nits: gop.hdr_stats.max_cll,
            avg_nits: gop.hdr_stats.max_fall,
        });
        for marker in &gop.markers {
            // One that was set while nothing was recorded goes to the nearest picture.
            let set_us = (marker.timestamp_ms as i64 * 1000).clamp(piece.from_us, piece.until_us);
            self.markers.push(HighlightMarker {
                timestamp_ms: whole_ms(set_us - shift_us),
                ..marker.clone()
            });
        }

        self.add_pictures(gop, shift_us, out)?;
        self.add_sound(gop, &piece, starts_anew, out)?;
        Ok(true)
    }

    fn add_pictures(&mut self, gop: &GopChunk, shift_us: i64, out: &mut impl Write) -> Result<()> {
        let count = u32::try_from(gop.video_packets.len()).context("Too many pictures in a GOP")?;
        self.picture_chunks.push((count, self.written));
        for packet in &gop.video_packets {
            if packet.is_keyframe && !has_valid_seq_header(self.codec, &self.seq_header) {
                let extracted = extract_seq_header_from_packet(self.codec, &packet.data);
                if has_valid_seq_header(self.codec, &extracted) {
                    self.seq_header = extracted;
                }
            }
            let size = match self.codec {
                VideoCodec::Av110Bit => write_av1_stripped(&packet.data, out)?,
                VideoCodec::Hevc10Bit => write_hevc_length_prefixed(&packet.data, out)?,
            };
            self.written += size as u64;
            self.picture_sizes
                .push(u32::try_from(size).context("Video sample size exceeds u32::MAX")?);
            self.picture_us.push(packet.pts_us - shift_us);
            self.last_picture_length_us = packet.duration_us;
            if packet.is_keyframe {
                // The tables count the pictures from 1.
                self.keyframes.push(
                    u32::try_from(self.picture_sizes.len())
                        .context("Video sample count exceeds u32::MAX")?,
                );
            }
        }
        Ok(())
    }

    fn add_sound(
        &mut self,
        gop: &GopChunk,
        piece: &PieceInfo,
        starts_anew: bool,
        out: &mut impl Write,
    ) -> Result<()> {
        let from_before = std::mem::take(&mut self.late_sound);
        let mut by_track: BTreeMap<u8, Vec<&StoredAudioPacket>> = BTreeMap::new();
        for packet in from_before.iter().chain(&gop.audio_packets) {
            if starts_anew && packet.pts_us + sound_us(1) <= piece.from_us {
                continue; // over before the first picture: from the break, if there was one
            }
            let after_us = packet.pts_us - piece.until_us;
            if after_us < 0 {
                by_track.entry(packet.track_index).or_default().push(packet);
            } else if after_us <= CUT_GAP_US {
                self.late_sound.push(packet.clone());
            }
            // Any later, and it is from a break that is cut out for certain.
        }

        for (index, packets) in by_track {
            let track = self.sound.entry(index).or_insert_with(|| SoundTrack {
                name: packets[0].track_name.clone(),
                start_us: 0,
                sizes: Vec::new(),
                chunks: Vec::new(),
            });
            let chunk_start = self.written;
            let frames_before = track.sizes.len();
            for packet in packets {
                let Some(silent) = track.silence_before(packet.pts_us - self.clock.shift_us) else {
                    continue;
                };
                let frames = std::iter::repeat_n(&AAC_SILENT_FRAME[..], silent);
                for frame in frames.chain([&packet.data[..]]) {
                    out.write_all(frame)?;
                    self.written += frame.len() as u64;
                    track.sizes.push(
                        u32::try_from(frame.len()).context("Audio sample size exceeds u32::MAX")?,
                    );
                }
            }
            let count = track.sizes.len() - frames_before;
            if count > 0 {
                let count = u32::try_from(count).context("Too much sound in a GOP")?;
                track.chunks.push((count, chunk_start));
            }
        }
        Ok(())
    }
}

/// Room to leave at the front of the file for its tables. They come first, so that a clip on
/// the web plays before all of it is loaded, but they are complete only when all footage is
/// written. A generous guess: what is left over stays empty, and is not a thousandth of the
/// clip.
fn space_for_tables(gop_count_hint: usize, first: &GopChunk) -> u64 {
    const SECS: usize = 3; // of footage in a GOP
    const SOUND_TRACKS: usize = 6;
    let pictures = first.video_packets.len().max(first.fps as usize * SECS);
    let frames_of_sound = SOUND_TRACKS * (AUDIO_TIMESCALE / AAC_SAMPLES_PER_FRAME + 1) as usize * SECS;
    // A size per picture and per frame of sound, a length per picture should no two be the
    // same, and where each track's part of the GOP is.
    let per_gop = pictures * 12 + frames_of_sound * 4 + (1 + SOUND_TRACKS) * 20;
    let all = gop_count_hint.max(1).saturating_mul(per_gop) as u64;
    (16 * 1024 + all).min(1 << 30)
}

/// Writes the pieces that `gops` yields into an MP4 file that starts to play at once
/// (`ftyp` -> `moov` -> `mdat`), reading each of them once. It ends where the format of the
/// recording changes ([`MuxResult::gops_muxed`]).
///
/// `gop_count_hint` is how many pieces to expect, for the size of the tables. When there are
/// far more, the tables go to the end of the file: it is as good, only not for streaming.
///
/// Until it is complete the file has another name ([`is_unfinished_output`]), and after an
/// error nothing of it is left.
pub fn mux_gop_reader_to_mp4<G: Borrow<GopChunk>>(
    gop_count_hint: usize,
    mut gops: impl Iterator<Item = Result<G>>,
    aac_bitrate_kbps: u32,
    output_path: &Path,
) -> Result<MuxResult> {
    let started = Instant::now();
    let mut timings = MuxTimings::default();
    let mut read_next = || -> Result<Option<G>> {
        let read_started = Instant::now();
        let gop = gops.next().transpose();
        timings.read += read_started.elapsed();
        gop
    };
    let first = read_next()?.ok_or_else(|| anyhow!("Cannot mux empty GOP stream"))?;

    if let Some(parent) = output_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let mut clip = ClipInProgress::new(first.borrow());
    let ftyp = build_ftyp(clip.codec)?;
    let table_space = space_for_tables(gop_count_hint, first.borrow());
    let footage_start = ftyp.len() as u64 + table_space + MDAT_HEADER_BYTES;

    let unfinished = UnfinishedFile::beside(output_path);
    let mut out = BufWriter::with_capacity(2 * 1024 * 1024, unfinished.create()?);
    out.seek(SeekFrom::Start(footage_start))?;
    let mut next = Some(first);
    while let Some(gop) = next {
        if !clip.add(gop.borrow(), &mut out)? {
            break;
        }
        next = read_next()?;
    }

    if clip.picture_us.is_empty() {
        return Err(anyhow!("GOP stream contained zero video samples"));
    }
    if clip.seq_header.is_empty() {
        return Err(anyhow!(
            "Missing codec sequence header (both GOP sequence_header and first IDR packet were empty)"
        ));
    }
    let video_durations =
        video_sample_durations(&clip.picture_us, clip.last_picture_length_us, clip.fps);
    let video_total_ticks: u64 = video_durations.iter().map(|&d| d as u64).sum();
    let sound: Vec<SoundTrack> = clip
        .sound
        .into_values()
        .filter(|track| !track.sizes.is_empty())
        .collect();
    let moov = build_moov(
        clip.width,
        clip.height,
        clip.fps,
        clip.codec,
        clip.is_hdr,
        clip.hdr_stats,
        clip.mastering_display,
        &clip.seq_header,
        &video_durations,
        &clip.picture_sizes,
        &clip.keyframes,
        &clip.picture_chunks,
        video_total_ticks,
        &sound,
        aac_bitrate_kbps,
        footage_start,
    )?;

    // What the tables leave free becomes a box of its own, which takes 8 bytes at least.
    let moov_len = moov.len() as u64;
    let in_front = moov_len == table_space || moov_len + 8 <= table_space;
    let mut file_size_bytes = footage_start + clip.written;
    let mut free_space = table_space;
    if in_front {
        free_space -= moov_len;
    } else {
        out.write_all(&moov)?;
        file_size_bytes += moov_len;
    }
    out.seek(SeekFrom::Start(0))?;
    out.write_all(&ftyp)?;
    if in_front {
        out.write_all(&moov)?;
    }
    if free_space > 0 {
        out.write_all(&(free_space as u32).to_be_bytes())?;
        out.write_all(b"free")?;
    }
    out.seek(SeekFrom::Start(footage_start - MDAT_HEADER_BYTES))?;
    out.write_all(&1u32.to_be_bytes())?;
    out.write_all(b"mdat")?;
    out.write_all(&(MDAT_HEADER_BYTES + clip.written).to_be_bytes())?;

    // Make the bytes durable before the file gets its final name and a catalog row:
    // without this a power loss shortly after a save can leave a catalogued empty clip.
    let file = out
        .into_inner()
        .map_err(|e| anyhow::Error::new(e.into_error()).context("Failed to flush MP4 to disk"))?;
    timings.write = started.elapsed().saturating_sub(timings.read);
    let flush_started = Instant::now();
    file.sync_all()?;
    drop(file);
    timings.flush = flush_started.elapsed();
    let rename_started = Instant::now();
    unfinished.rename_to(output_path)?;
    timings.rename = rename_started.elapsed();

    Ok(MuxResult {
        duration_ms: (video_total_ticks * 1000) / VIDEO_TIMESCALE as u64,
        width: clip.width,
        height: clip.height,
        fps: clip.fps,
        codec: clip.codec,
        is_hdr: clip.is_hdr,
        hdr_stats: clip.hdr_stats,
        mastering_display: clip.mastering_display,
        file_size_bytes,
        tracks: sound
            .iter()
            .enumerate()
            .map(|(index, track)| AudioTrackMeta {
                index: index as u8,
                name: track.name.clone(),
                sample_rate: AUDIO_TIMESCALE,
                channels: 2,
            })
            .collect(),
        markers: clip.markers,
        nit_timeline: clip.nit_timeline,
        gops_muxed: clip.pieces,
        gaps: clip.clock.gaps,
        unreadable_ms: 0,
        sdr_white_nits: clip.white_levels.longest(),
        end_pts_us: clip.clock.end_us.unwrap_or_default(),
        timings,
    })
}

/// Writes a replay into an MP4 file. A piece that cannot be read any more is missing from it,
/// and nothing else ([`MuxResult::unreadable_ms`]).
pub fn mux_replay_to_mp4(
    replay: &ReplaySnapshot,
    aac_bitrate_kbps: u32,
    output_path: &Path,
) -> Result<MuxResult> {
    let mut pieces = replay.read();
    let result = mux_gop_reader_to_mp4(replay.len(), &mut pieces, aac_bitrate_kbps, output_path)?;
    Ok(MuxResult {
        unreadable_ms: pieces.unreadable_ms(),
        ..result
    })
}

/// Muxes a slice of GOPs into an MP4 file (`192` kbps AAC).
pub fn mux_gops_to_mp4(gops: &[GopChunk], output_path: &Path) -> Result<MuxResult> {
    mux_gop_reader_to_mp4(gops.len(), gops.iter().map(Ok), 192, output_path)
}

/// How long each picture is shown, in ticks of [`VIDEO_TIMESCALE`]. `picture_us` says when
/// they were taken, from the first one on.
///
/// Each picture gets its place on the clock instead of a length: what is rounded off or
/// evened out then never adds up, and the clip is as long as the recording was, also when
/// the pictures came more slowly than they should. One that is almost where an even frame
/// rate has it goes exactly there, so an even recording has one length throughout.
fn video_sample_durations(picture_us: &[i64], last_length_us: i64, fps: u32) -> Vec<u32> {
    let fps = fps.max(1);
    let even_step = i64::from(VIDEO_TIMESCALE / fps).max(1);
    let has_even_step = VIDEO_TIMESCALE % fps == 0;
    let ticks = |us: i64| (us * i64::from(VIDEO_TIMESCALE) + 500_000) / 1_000_000;

    let last_length_us = match last_length_us {
        length @ 1.. => length,
        _ => 1_000_000 / i64::from(fps),
    };
    let end_us = picture_us.last().map(|last| last + last_length_us);
    let mut at = 0i64;
    picture_us
        .iter()
        .skip(1)
        .copied()
        .chain(end_us)
        .map(|next_us| {
            let taken = ticks(next_us);
            let even = at + even_step;
            let next = if has_even_step && (even - taken).abs() <= even_step / 4 {
                even
            } else {
                taken.max(at + 1)
            };
            let length = next - at;
            at = next;
            u32::try_from(length).unwrap_or(u32::MAX)
        })
        .collect()
}

fn mp4_box(tag: &[u8; 4], payload: &[u8]) -> Result<Vec<u8>> {
    let total = 8usize
        .checked_add(payload.len())
        .context("MP4 box size overflow")?;
    let total_u32 = u32::try_from(total).context("MP4 box size exceeds u32::MAX")?;
    let mut b = Vec::with_capacity(total);
    b.extend_from_slice(&total_u32.to_be_bytes());
    b.extend_from_slice(tag);
    b.extend_from_slice(payload);
    Ok(b)
}

fn full_box(tag: &[u8; 4], version: u8, flags: u32, payload: &[u8]) -> Result<Vec<u8>> {
    let mut p = Vec::with_capacity(4 + payload.len());
    p.push(version);
    p.push(((flags >> 16) & 0xFF) as u8);
    p.push(((flags >> 8) & 0xFF) as u8);
    p.push((flags & 0xFF) as u8);
    p.extend_from_slice(payload);
    mp4_box(tag, &p)
}

fn build_ftyp(codec: VideoCodec) -> Result<Vec<u8>> {
    let mut p = Vec::new();
    p.extend_from_slice(b"mp42");
    p.extend_from_slice(&0u32.to_be_bytes());
    p.extend_from_slice(b"isom");
    p.extend_from_slice(b"iso2");
    p.extend_from_slice(b"mp41");
    match codec {
        VideoCodec::Av110Bit => p.extend_from_slice(b"av01"),
        // 'hvc1', not 'hev1': Apple players (QuickTime, Safari, iOS and macOS Discord) refuse
        // 'hev1'. The hvcC box already carries complete VPS/SPS/PPS, as 'hvc1' requires.
        VideoCodec::Hevc10Bit => p.extend_from_slice(b"hvc1"),
    }
    mp4_box(b"ftyp", &p)
}

#[allow(clippy::too_many_arguments)]
fn build_moov(
    width: u32,
    height: u32,
    fps: u32,
    codec: VideoCodec,
    is_hdr: bool,
    hdr_stats: HdrLightStats,
    mastering_display: Option<MasteringDisplayMetadata>,
    seq_header: &[u8],
    video_durations: &[u32],
    video_sizes: &[u32],
    video_keyframes: &[u32],
    video_chunks: &[(u32, u64)],
    video_total_ticks: u64,
    audio_tracks: &[SoundTrack],
    aac_bitrate_kbps: u32,
    mdat_data_start: u64,
) -> Result<Vec<u8>> {
    let mut payload = Vec::new();
    let next_track_id = 2 + u32::try_from(audio_tracks.len()).context("Too many audio tracks")?;
    payload.extend_from_slice(&build_mvhd(VIDEO_TIMESCALE, video_total_ticks, next_track_id)?);

    payload.extend_from_slice(&build_video_trak(
        1,
        width,
        height,
        fps,
        codec,
        is_hdr,
        hdr_stats,
        mastering_display,
        seq_header,
        video_durations,
        video_sizes,
        video_keyframes,
        video_chunks,
        video_total_ticks,
        mdat_data_start,
    )?);

    for (i, track) in audio_tracks.iter().enumerate() {
        payload.extend_from_slice(&build_audio_trak(
            2 + i as u32,
            track,
            video_total_ticks,
            aac_bitrate_kbps,
            mdat_data_start,
        )?);
    }

    mp4_box(b"moov", &payload)
}

fn build_mvhd(timescale: u32, duration: u64, next_track_id: u32) -> Result<Vec<u8>> {
    let mut p = Vec::new();
    p.extend_from_slice(&0u64.to_be_bytes());
    p.extend_from_slice(&0u64.to_be_bytes());
    p.extend_from_slice(&timescale.to_be_bytes());
    p.extend_from_slice(&duration.to_be_bytes());
    p.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    p.extend_from_slice(&0x0100u16.to_be_bytes());
    p.extend_from_slice(&[0u8; 10]);
    for v in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
        p.extend_from_slice(&v.to_be_bytes());
    }
    p.extend_from_slice(&[0u8; 24]);
    p.extend_from_slice(&next_track_id.to_be_bytes());
    full_box(b"mvhd", 1, 0, &p)
}

#[allow(clippy::too_many_arguments)]
fn build_video_trak(
    track_id: u32,
    width: u32,
    height: u32,
    fps: u32,
    codec: VideoCodec,
    is_hdr: bool,
    hdr_stats: HdrLightStats,
    mastering_display: Option<MasteringDisplayMetadata>,
    seq_header: &[u8],
    durations: &[u32],
    sizes: &[u32],
    keyframes: &[u32],
    chunks: &[(u32, u64)],
    duration: u64,
    mdat_data_start: u64,
) -> Result<Vec<u8>> {
    let mut trak_p = Vec::new();
    trak_p.extend_from_slice(&build_tkhd(track_id, duration, width, height, false)?);
    trak_p.extend_from_slice(&build_edts_simple(duration, 0)?);

    let mut mdia_p = Vec::new();
    mdia_p.extend_from_slice(&build_mdhd(VIDEO_TIMESCALE, duration)?);
    mdia_p.extend_from_slice(&build_hdlr(b"vide", "LumaClip Video")?);

    let mut minf_p = Vec::new();
    minf_p.extend_from_slice(&full_box(b"vmhd", 0, 1, &[0u8; 8])?);
    minf_p.extend_from_slice(&build_dinf()?);

    let mut stbl_p = Vec::new();
    stbl_p.extend_from_slice(&build_video_stsd(
        width,
        height,
        fps,
        codec,
        is_hdr,
        hdr_stats,
        mastering_display,
        seq_header,
    )?);
    stbl_p.extend_from_slice(&build_video_stts(durations)?);
    stbl_p.extend_from_slice(&build_stss(keyframes)?);
    stbl_p.extend_from_slice(&build_stsc_from_chunks(chunks)?);
    stbl_p.extend_from_slice(&build_stsz(sizes)?);
    stbl_p.extend_from_slice(&build_co64_from_chunks(chunks, mdat_data_start)?);

    minf_p.extend_from_slice(&mp4_box(b"stbl", &stbl_p)?);
    mdia_p.extend_from_slice(&mp4_box(b"minf", &minf_p)?);
    trak_p.extend_from_slice(&mp4_box(b"mdia", &mdia_p)?);
    mp4_box(b"trak", &trak_p)
}

fn build_audio_trak(
    track_id: u32,
    track: &SoundTrack,
    movie_duration_ticks: u64,
    aac_bitrate_kbps: u32,
    mdat_data_start: u64,
) -> Result<Vec<u8>> {
    let audio_dur = track.sizes.len() as u64 * AAC_SAMPLES_PER_FRAME as u64;
    let mut trak_p = Vec::new();
    trak_p.extend_from_slice(&build_tkhd(track_id, movie_duration_ticks, 0, 0, true)?);
    trak_p.extend_from_slice(&build_audio_edts(
        movie_duration_ticks,
        audio_dur,
        track.start_us,
    )?);

    let mut mdia_p = Vec::new();
    mdia_p.extend_from_slice(&build_mdhd(AUDIO_TIMESCALE, audio_dur)?);
    mdia_p.extend_from_slice(&build_hdlr(b"soun", &track.name)?);

    let mut minf_p = Vec::new();
    minf_p.extend_from_slice(&full_box(b"smhd", 0, 0, &[0u8; 4])?);
    minf_p.extend_from_slice(&build_dinf()?);

    let mut stbl_p = Vec::new();
    stbl_p.extend_from_slice(&build_audio_stsd(aac_bitrate_kbps)?);
    let mut stts_p = Vec::new();
    let sample_count_u32 =
        u32::try_from(track.sizes.len()).context("Audio sample count exceeds u32::MAX")?;
    stts_p.extend_from_slice(&1u32.to_be_bytes());
    stts_p.extend_from_slice(&sample_count_u32.to_be_bytes());
    stts_p.extend_from_slice(&AAC_SAMPLES_PER_FRAME.to_be_bytes());
    stbl_p.extend_from_slice(&full_box(b"stts", 0, 0, &stts_p)?);
    stbl_p.extend_from_slice(&build_stsc_from_chunks(&track.chunks)?);
    stbl_p.extend_from_slice(&build_stsz(&track.sizes)?);
    stbl_p.extend_from_slice(&build_co64_from_chunks(&track.chunks, mdat_data_start)?);

    minf_p.extend_from_slice(&mp4_box(b"stbl", &stbl_p)?);
    mdia_p.extend_from_slice(&mp4_box(b"minf", &minf_p)?);
    trak_p.extend_from_slice(&mp4_box(b"mdia", &mdia_p)?);

    let name_box = mp4_box(b"name", track.name.as_bytes())?;
    trak_p.extend_from_slice(&mp4_box(b"udta", &name_box)?);

    mp4_box(b"trak", &trak_p)
}

fn build_edts_simple(segment_duration: u64, media_time: i64) -> Result<Vec<u8>> {
    let mut elst_p = Vec::new();
    elst_p.extend_from_slice(&1u32.to_be_bytes());
    elst_p.extend_from_slice(&segment_duration.max(1).to_be_bytes());
    elst_p.extend_from_slice(&media_time.to_be_bytes());
    elst_p.extend_from_slice(&1i16.to_be_bytes());
    elst_p.extend_from_slice(&0i16.to_be_bytes());
    mp4_box(b"edts", &full_box(b"elst", 1, 0, &elst_p)?)
}

fn build_audio_edts(
    movie_duration_ticks: u64,
    audio_dur_samples: u64,
    initial_offset_us: i64,
) -> Result<Vec<u8>> {
    let mut elst_p = Vec::new();
    if initial_offset_us > 500 {
        // Empty edit delays track start to match clip_start_us
        let delay_ticks =
            ((initial_offset_us as u128 * VIDEO_TIMESCALE as u128 + 500_000) / 1_000_000) as u64;
        let play_ticks = movie_duration_ticks.saturating_sub(delay_ticks).max(1);
        elst_p.extend_from_slice(&2u32.to_be_bytes());
        // Empty edit
        elst_p.extend_from_slice(&delay_ticks.max(1).to_be_bytes());
        elst_p.extend_from_slice(&(-1i64).to_be_bytes());
        elst_p.extend_from_slice(&1i16.to_be_bytes());
        elst_p.extend_from_slice(&0i16.to_be_bytes());
        // Media edit
        elst_p.extend_from_slice(&play_ticks.to_be_bytes());
        elst_p.extend_from_slice(&0i64.to_be_bytes());
        elst_p.extend_from_slice(&1i16.to_be_bytes());
        elst_p.extend_from_slice(&0i16.to_be_bytes());
    } else if initial_offset_us < -500 {
        let skip_samples = (((-initial_offset_us) as i128 * AUDIO_TIMESCALE as i128 + 500_000)
            / 1_000_000)
            .clamp(0, audio_dur_samples.saturating_sub(1) as i128) as i64;
        elst_p.extend_from_slice(&1u32.to_be_bytes());
        elst_p.extend_from_slice(&movie_duration_ticks.max(1).to_be_bytes());
        elst_p.extend_from_slice(&skip_samples.to_be_bytes());
        elst_p.extend_from_slice(&1i16.to_be_bytes());
        elst_p.extend_from_slice(&0i16.to_be_bytes());
    } else {
        elst_p.extend_from_slice(&1u32.to_be_bytes());
        elst_p.extend_from_slice(&movie_duration_ticks.max(1).to_be_bytes());
        elst_p.extend_from_slice(&0i64.to_be_bytes());
        elst_p.extend_from_slice(&1i16.to_be_bytes());
        elst_p.extend_from_slice(&0i16.to_be_bytes());
    }
    mp4_box(b"edts", &full_box(b"elst", 1, 0, &elst_p)?)
}

fn build_tkhd(
    track_id: u32,
    duration: u64,
    width: u32,
    height: u32,
    is_audio: bool,
) -> Result<Vec<u8>> {
    let mut p = Vec::new();
    p.extend_from_slice(&0u64.to_be_bytes());
    p.extend_from_slice(&0u64.to_be_bytes());
    p.extend_from_slice(&track_id.to_be_bytes());
    p.extend_from_slice(&0u32.to_be_bytes());
    p.extend_from_slice(&duration.to_be_bytes());
    p.extend_from_slice(&[0u8; 8]);
    p.extend_from_slice(&0u16.to_be_bytes()); // layer
    // alternate_group = 0 for all tracks so players/YouTube preserve multi-track audio cleanly
    p.extend_from_slice(&0u16.to_be_bytes());
    p.extend_from_slice(&if is_audio { 0x0100u16 } else { 0u16 }.to_be_bytes());
    p.extend_from_slice(&0u16.to_be_bytes());
    for v in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
        p.extend_from_slice(&v.to_be_bytes());
    }
    p.extend_from_slice(&(width << 16).to_be_bytes());
    p.extend_from_slice(&(height << 16).to_be_bytes());
    full_box(b"tkhd", 1, 3, &p)
}

fn build_mdhd(timescale: u32, duration: u64) -> Result<Vec<u8>> {
    let mut p = Vec::new();
    p.extend_from_slice(&0u64.to_be_bytes());
    p.extend_from_slice(&0u64.to_be_bytes());
    p.extend_from_slice(&timescale.to_be_bytes());
    p.extend_from_slice(&duration.to_be_bytes());
    p.extend_from_slice(&0x55C4u16.to_be_bytes());
    p.extend_from_slice(&0u16.to_be_bytes());
    full_box(b"mdhd", 1, 0, &p)
}

fn build_hdlr(handler_type: &[u8; 4], name: &str) -> Result<Vec<u8>> {
    let mut p = Vec::new();
    p.extend_from_slice(&0u32.to_be_bytes());
    p.extend_from_slice(handler_type);
    p.extend_from_slice(&[0u8; 12]);
    p.extend_from_slice(name.as_bytes());
    p.push(0);
    full_box(b"hdlr", 0, 0, &p)
}

fn build_dinf() -> Result<Vec<u8>> {
    let url = full_box(b"url ", 0, 1, &[])?;
    let mut dref_p = Vec::new();
    dref_p.extend_from_slice(&1u32.to_be_bytes());
    dref_p.extend_from_slice(&url);
    mp4_box(b"dinf", &full_box(b"dref", 0, 0, &dref_p)?)
}

#[allow(clippy::too_many_arguments)]
fn build_video_stsd(
    width: u32,
    height: u32,
    fps: u32,
    codec: VideoCodec,
    is_hdr: bool,
    hdr_stats: HdrLightStats,
    mastering_display: Option<MasteringDisplayMetadata>,
    seq_header: &[u8],
) -> Result<Vec<u8>> {
    let w16 = u16::try_from(width).context("Video width exceeds u16::MAX")?;
    let h16 = u16::try_from(height).context("Video height exceeds u16::MAX")?;

    let mut entry = Vec::new();
    entry.extend_from_slice(&[0u8; 6]);
    entry.extend_from_slice(&1u16.to_be_bytes());
    entry.extend_from_slice(&[0u8; 16]);
    entry.extend_from_slice(&w16.to_be_bytes());
    entry.extend_from_slice(&h16.to_be_bytes());
    entry.extend_from_slice(&0x0048_0000u32.to_be_bytes());
    entry.extend_from_slice(&0x0048_0000u32.to_be_bytes());
    entry.extend_from_slice(&0u32.to_be_bytes());
    entry.extend_from_slice(&1u16.to_be_bytes());
    entry.extend_from_slice(&[0u8; 32]);
    entry.extend_from_slice(&0x0018u16.to_be_bytes());
    entry.extend_from_slice(&0xFFFFu16.to_be_bytes());

    let tag: &[u8; 4] = match codec {
        VideoCodec::Av110Bit => {
            entry.extend_from_slice(&build_av1c(width, height, fps, is_hdr, seq_header)?);
            b"av01"
        }
        VideoCodec::Hevc10Bit => {
            entry.extend_from_slice(&build_hvcc(width, height, fps, seq_header)?);
            b"hvc1"
        }
    };

    entry.extend_from_slice(&build_colr(is_hdr)?);

    if is_hdr {
        let md = mastering_display.unwrap_or_default();
        entry.extend_from_slice(&build_mdcv(&md)?);
        entry.extend_from_slice(&build_clli(hdr_stats)?);
    }

    let sample_entry = mp4_box(tag, &entry)?;
    let mut stsd_p = Vec::new();
    stsd_p.extend_from_slice(&1u32.to_be_bytes());
    stsd_p.extend_from_slice(&sample_entry);
    full_box(b"stsd", 0, 0, &stsd_p)
}

// ============================================================================
// Bitstream Parsers & Writers (AV1 OBUs / HEVC Annex-B & RBSP)
// ============================================================================

struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit_pos: 0 }
    }

    fn read_bit(&mut self) -> Option<u32> {
        let byte_idx = self.bit_pos >> 3;
        if byte_idx >= self.data.len() {
            return None;
        }
        let shift = 7 - (self.bit_pos & 7);
        self.bit_pos += 1;
        Some(((self.data[byte_idx] >> shift) & 1) as u32)
    }

    fn read_bits(&mut self, n: u8) -> Option<u32> {
        let mut val = 0u32;
        for _ in 0..n {
            val = (val << 1) | self.read_bit()?;
        }
        Some(val)
    }

    fn read_bits_u64(&mut self, n: u8) -> Option<u64> {
        let mut val = 0u64;
        for _ in 0..n {
            val = (val << 1) | (self.read_bit()? as u64);
        }
        Some(val)
    }

    fn skip_bits(&mut self, n: usize) -> Option<()> {
        if self.bit_pos + n > self.data.len() * 8 {
            return None;
        }
        self.bit_pos += n;
        Some(())
    }

    fn read_exp_golomb(&mut self) -> Option<u32> {
        let mut zeros = 0u32;
        while self.read_bit()? == 0 {
            zeros += 1;
            if zeros >= 31 {
                return None;
            }
        }
        if zeros == 0 {
            return Some(0);
        }
        let suffix = self.read_bits(zeros as u8)?;
        Some(((1u32 << zeros) - 1).saturating_add(suffix))
    }
}

fn visit_obus<'a>(
    data: &'a [u8],
    mut f: impl FnMut(u8, &'a [u8], &'a [u8]) -> Result<()>,
) -> Result<()> {
    let mut pos = 0usize;
    while pos < data.len() {
        let b0 = data[pos];
        let obu_type = (b0 >> 3) & 0x0F;
        let ext_flag = (b0 >> 2) & 1;
        let has_size = (b0 >> 1) & 1;
        let hdr_len = 1usize + ext_flag as usize;
        if pos + hdr_len > data.len() {
            f(0, &data[pos..], &[])?;
            break;
        }

        if has_size == 1 {
            let mut size = 0u64;
            let mut leb_len = 0usize;
            let mut valid_leb = false;
            for i in 0..8 {
                if pos + hdr_len + i >= data.len() {
                    break;
                }
                let byte = data[pos + hdr_len + i];
                size |= ((byte & 0x7F) as u64) << (i * 7);
                leb_len += 1;
                if (byte & 0x80) == 0 {
                    valid_leb = true;
                    break;
                }
            }
            if !valid_leb {
                f(0, &data[pos..], &[])?;
                break;
            }
            let payload_start = pos + hdr_len + leb_len;
            let payload_end = payload_start
                .saturating_add(size.min(usize::MAX as u64) as usize)
                .min(data.len());
            f(
                obu_type,
                &data[pos..payload_end],
                &data[payload_start..payload_end],
            )?;
            pos = payload_end;
        } else {
            f(obu_type, &data[pos..], &data[pos + hdr_len..])?;
            break;
        }
    }
    Ok(())
}

fn write_av1_stripped<W: Write>(data: &[u8], w: &mut W) -> Result<usize> {
    let mut written = 0usize;
    visit_obus(data, |obu_type, full, _| {
        if obu_type != 2 && obu_type != 15 {
            w.write_all(full)?;
            written += full.len();
        }
        Ok(())
    })?;
    Ok(written)
}

fn has_valid_seq_header(codec: VideoCodec, data: &[u8]) -> bool {
    if data.is_empty() {
        return false;
    }
    match codec {
        VideoCodec::Av110Bit => {
            let mut found = false;
            let _ = visit_obus(data, |obu_type, _, _| {
                if obu_type == 1 {
                    found = true;
                }
                Ok(())
            });
            found
        }
        VideoCodec::Hevc10Bit => split_annexb_nalus(data)
            .into_iter()
            .any(|n| !n.is_empty() && ((n[0] >> 1) & 0x3F) == 33),
    }
}

fn extract_seq_header_from_packet(codec: VideoCodec, packet: &[u8]) -> Vec<u8> {
    match codec {
        VideoCodec::Av110Bit => {
            let mut out = Vec::new();
            let _ = visit_obus(packet, |obu_type, full, _| {
                if obu_type == 1 {
                    out.extend_from_slice(full);
                }
                Ok(())
            });
            out
        }
        VideoCodec::Hevc10Bit => {
            let mut out = Vec::new();
            for n in split_annexb_nalus(packet) {
                if n.is_empty() {
                    continue;
                }
                let nt = (n[0] >> 1) & 0x3F;
                if matches!(nt, 32..=34) {
                    out.extend_from_slice(&[0, 0, 0, 1]);
                    out.extend_from_slice(n);
                }
            }
            out
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Av1SeqInfo {
    seq_profile: u8,
    seq_level_idx_0: u8,
    seq_tier_0: u8,
    high_bitdepth: u8,
    twelve_bit: u8,
    monochrome: u8,
    chroma_subsampling_x: u8,
    chroma_subsampling_y: u8,
    chroma_sample_position: u8,
}

fn av1_fallback_level_idx(width: u32, height: u32, fps: u32) -> u8 {
    let samples = (width as u64).saturating_mul(height as u64);
    let rate = samples.saturating_mul(fps.max(1) as u64);
    if samples <= 2_228_224 && rate <= 133_693_440 {
        9 // 4.1 (1080p60)
    } else if samples <= 4_194_304 && rate <= 267_386_880 {
        12 // 5.0 (1440p60 / 1080p120)
    } else if samples <= 8_912_896 && rate <= 534_773_760 {
        13 // 5.1 (4K60)
    } else if samples <= 8_912_896 && rate <= 1_069_547_520 {
        14 // 5.2 (4K120)
    } else if samples <= 8_912_896 && rate <= 2_139_095_040 {
        15 // 5.3 (4K240)
    } else if samples <= 35_651_584 && rate <= 1_069_547_520 {
        16 // 6.0
    } else if samples <= 35_651_584 && rate <= 2_139_095_040 {
        17 // 6.1
    } else if samples <= 35_651_584 && rate <= 4_278_190_080 {
        18 // 6.2
    } else {
        19 // 6.3
    }
}

fn parse_av1_seq_header(payload: &[u8]) -> Option<Av1SeqInfo> {
    let mut r = BitReader::new(payload);
    let seq_profile = r.read_bits(3)? as u8;
    let _still_picture = r.read_bit()?;
    let reduced_still_picture_header = r.read_bit()?;

    let mut seq_level_idx_0 = 0u8;
    let mut seq_tier_0 = 0u8;

    if reduced_still_picture_header == 1 {
        seq_level_idx_0 = r.read_bits(5)? as u8;
    } else {
        let timing_info_present = r.read_bit()?;
        let mut decoder_model_info_present = 0u32;
        let mut buffer_delay_length_minus_1 = 0u32;
        if timing_info_present == 1 {
            r.skip_bits(64)?; // num_units_in_display_tick + time_scale
            let equal_picture_interval = r.read_bit()?;
            if equal_picture_interval == 1 {
                r.read_exp_golomb()?;
            }
            decoder_model_info_present = r.read_bit()?;
            if decoder_model_info_present == 1 {
                buffer_delay_length_minus_1 = r.read_bits(5)?;
                r.skip_bits(32 + 5 + 5)?;
            }
        }
        let initial_display_delay_present = r.read_bit()?;
        let operating_points_cnt_minus_1 = r.read_bits(5)?;
        for i in 0..=operating_points_cnt_minus_1 {
            r.skip_bits(12)?; // operating_point_idc
            let lvl = r.read_bits(5)? as u8;
            let tier = if lvl > 7 { r.read_bit()? as u8 } else { 0 };
            if i == 0 {
                seq_level_idx_0 = lvl;
                seq_tier_0 = tier;
            }
            if decoder_model_info_present == 1 && r.read_bit()? == 1 {
                r.skip_bits((2 * (buffer_delay_length_minus_1 + 1) + 1) as usize)?;
            }
            if initial_display_delay_present == 1 && r.read_bit()? == 1 {
                r.skip_bits(4)?;
            }
        }
    }

    let fw_bits = r.read_bits(4)? as usize + 1;
    let fh_bits = r.read_bits(4)? as usize + 1;
    r.skip_bits(fw_bits + fh_bits)?;

    if reduced_still_picture_header == 0 && r.read_bit()? == 1 {
        r.skip_bits(7)?;
    }

    r.skip_bits(3)?; // use_128x128_superblock, enable_filter_intra, enable_intra_edge_filter

    if reduced_still_picture_header == 0 {
        r.skip_bits(4)?; // interintra, masked_compound, warped_motion, dual_filter
        let enable_order_hint = r.read_bit()?;
        if enable_order_hint == 1 {
            r.skip_bits(2)?; // enable_jnt_comp, enable_ref_frame_mvs
        }
        let seq_choose_sct = r.read_bit()?;
        let seq_force_sct = if seq_choose_sct == 1 { 2 } else { r.read_bit()? };
        if seq_force_sct > 0 && r.read_bit()? == 0 {
            r.skip_bits(1)?;
        }
        if enable_order_hint == 1 {
            r.skip_bits(3)?;
        }
    }

    r.skip_bits(3)?; // enable_superres, enable_cdef, enable_restoration

    // color_config()
    let high_bitdepth = r.read_bit()? as u8;
    let twelve_bit = if seq_profile == 2 && high_bitdepth == 1 {
        r.read_bit()? as u8
    } else {
        0
    };
    let bit_depth = if seq_profile == 2 && twelve_bit == 1 {
        12
    } else if high_bitdepth == 1 {
        10
    } else {
        8
    };
    let monochrome = if seq_profile == 1 { 0 } else { r.read_bit()? as u8 };
    let color_desc_present = r.read_bit()?;
    let (cp, tc, mc) = if color_desc_present == 1 {
        (r.read_bits(8)?, r.read_bits(8)?, r.read_bits(8)?)
    } else {
        (2, 2, 2)
    };

    let (subsampling_x, subsampling_y, chroma_sample_position) = if monochrome == 1 {
        let _color_range = r.read_bit()?;
        (1u8, 1u8, 0u8)
    } else if cp == 1 && tc == 13 && mc == 0 {
        (0u8, 0u8, 0u8)
    } else {
        let _color_range = r.read_bit()?;
        let (sx, sy) = match seq_profile {
            0 => (1u8, 1u8),
            1 => (0u8, 0u8),
            _ => {
                if bit_depth == 12 {
                    let sx = r.read_bit()? as u8;
                    let sy = if sx == 1 { r.read_bit()? as u8 } else { 0 };
                    (sx, sy)
                } else {
                    (1u8, 0u8)
                }
            }
        };
        let csp = if sx == 1 && sy == 1 {
            r.read_bits(2)? as u8
        } else {
            0
        };
        (sx, sy, csp)
    };

    Some(Av1SeqInfo {
        seq_profile,
        seq_level_idx_0,
        seq_tier_0,
        high_bitdepth,
        twelve_bit,
        monochrome,
        chroma_subsampling_x: subsampling_x,
        chroma_subsampling_y: subsampling_y,
        chroma_sample_position,
    })
}

/// AV1 Codec Configuration Box (`av1C`) per AV1 ISO-BMFF spec v1.2.0.
/// Strips Temporal Delimiter (`obu_type=2`) & Padding (`obu_type=15`) OBUs and parses
/// Sequence Header OBU fields with `(width, height, fps)` level fallback.
fn build_av1c(
    width: u32,
    height: u32,
    fps: u32,
    is_hdr: bool,
    seq_header_obu: &[u8],
) -> Result<Vec<u8>> {
    let mut config_obus = Vec::with_capacity(seq_header_obu.len());
    let mut seq_payload: Option<&[u8]> = None;

    visit_obus(seq_header_obu, |obu_type, full, payload| {
        if obu_type == 2 || obu_type == 15 {
            return Ok(());
        }
        if obu_type == 1 && seq_payload.is_none() {
            seq_payload = Some(payload);
        }
        config_obus.extend_from_slice(full);
        Ok(())
    })?;

    if config_obus.is_empty() {
        return Err(anyhow!(
            "AV1 sequence header contained no valid OBUs for av1C"
        ));
    }

    let fallback_level = av1_fallback_level_idx(width, height, fps);
    let info = seq_payload
        .and_then(parse_av1_seq_header)
        .map(|mut parsed| {
            if parsed.seq_level_idx_0 == 31 || parsed.seq_level_idx_0 == 0 {
                parsed.seq_level_idx_0 = fallback_level;
            }
            parsed
        })
        .unwrap_or(Av1SeqInfo {
            seq_profile: 0,
            seq_level_idx_0: fallback_level,
            seq_tier_0: 0,
            high_bitdepth: 1,
            twelve_bit: 0,
            monochrome: 0,
            chroma_subsampling_x: 1,
            chroma_subsampling_y: 1,
            chroma_sample_position: if is_hdr { 2 } else { 1 },
        });

    let mut p = Vec::with_capacity(4 + config_obus.len());
    p.push(0x81); // marker=1, version=1
    p.push(((info.seq_profile & 0x07) << 5) | (info.seq_level_idx_0 & 0x1F));
    p.push(
        ((info.seq_tier_0 & 1) << 7)
            | ((info.high_bitdepth & 1) << 6)
            | ((info.twelve_bit & 1) << 5)
            | ((info.monochrome & 1) << 4)
            | ((info.chroma_subsampling_x & 1) << 3)
            | ((info.chroma_subsampling_y & 1) << 2)
            | (info.chroma_sample_position & 0x03),
    );
    p.push(0x00); // initial_presentation_delay_present=0
    p.extend_from_slice(&config_obus);
    mp4_box(b"av1C", &p)
}

#[derive(Debug, Clone, Copy)]
struct HevcSpsInfo {
    profile_space: u8,
    tier_flag: u8,
    profile_idc: u8,
    profile_compat_flags: u32,
    constraint_flags: [u8; 6],
    level_idc: u8,
    chroma_format_idc: u8,
    bit_depth_luma_minus8: u8,
    bit_depth_chroma_minus8: u8,
}

fn ebsp_to_rbsp(ebsp: &[u8]) -> Vec<u8> {
    let mut rbsp = Vec::with_capacity(ebsp.len());
    let mut i = 0;
    while i < ebsp.len() {
        if i + 2 < ebsp.len() && ebsp[i] == 0 && ebsp[i + 1] == 0 && ebsp[i + 2] == 3 {
            rbsp.push(0);
            rbsp.push(0);
            i += 3;
        } else {
            rbsp.push(ebsp[i]);
            i += 1;
        }
    }
    rbsp
}

fn hevc_fallback_level_idc(width: u32, height: u32, fps: u32) -> u8 {
    let samples = (width as u64).saturating_mul(height as u64);
    let rate = samples.saturating_mul(fps.max(1) as u64);
    if samples <= 2_228_224 && rate <= 133_693_440 {
        123 // 4.1
    } else if samples <= 8_912_896 && rate <= 267_386_880 {
        150 // 5.0
    } else if samples <= 8_912_896 && rate <= 534_773_760 {
        153 // 5.1
    } else if samples <= 8_912_896 && rate <= 1_069_547_520 {
        156 // 5.2 (4K120!)
    } else if samples <= 35_651_584 && rate <= 1_069_547_520 {
        180 // 6.0
    } else if samples <= 35_651_584 && rate <= 2_139_095_040 {
        183 // 6.1
    } else {
        186 // 6.2
    }
}

fn parse_hevc_sps(sps_nalu: &[u8]) -> Option<HevcSpsInfo> {
    if sps_nalu.len() <= 2 {
        return None;
    }
    let rbsp = ebsp_to_rbsp(&sps_nalu[2..]);
    let mut r = BitReader::new(&rbsp);

    let _vps_id = r.read_bits(4)?;
    let max_sub_layers_minus1 = r.read_bits(3)? as usize;
    let _temporal_id_nesting = r.read_bit()?;

    // profile_tier_level(1, max_sub_layers_minus1)
    let profile_space = r.read_bits(2)? as u8;
    let tier_flag = r.read_bit()? as u8;
    let profile_idc = r.read_bits(5)? as u8;
    let profile_compat_flags = r.read_bits(32)?;
    let constraint_u64 = r.read_bits_u64(48)?;
    let constraint_flags = [
        ((constraint_u64 >> 40) & 0xFF) as u8,
        ((constraint_u64 >> 32) & 0xFF) as u8,
        ((constraint_u64 >> 24) & 0xFF) as u8,
        ((constraint_u64 >> 16) & 0xFF) as u8,
        ((constraint_u64 >> 8) & 0xFF) as u8,
        (constraint_u64 & 0xFF) as u8,
    ];
    let level_idc = r.read_bits(8)? as u8;

    let mut sub_profile_present = Vec::with_capacity(max_sub_layers_minus1);
    let mut sub_level_present = Vec::with_capacity(max_sub_layers_minus1);
    for _ in 0..max_sub_layers_minus1 {
        sub_profile_present.push(r.read_bit()? == 1);
        sub_level_present.push(r.read_bit()? == 1);
    }
    if max_sub_layers_minus1 > 0 {
        for _ in max_sub_layers_minus1..8 {
            r.skip_bits(2)?;
        }
    }
    for i in 0..max_sub_layers_minus1 {
        if sub_profile_present[i] {
            r.skip_bits(88)?;
        }
        if sub_level_present[i] {
            r.skip_bits(8)?;
        }
    }

    let _sps_id = r.read_exp_golomb()?;
    let chroma_format_idc = r.read_exp_golomb()? as u8;
    if chroma_format_idc == 3 {
        r.skip_bits(1)?; // separate_colour_plane_flag
    }
    let _pic_w = r.read_exp_golomb()?;
    let _pic_h = r.read_exp_golomb()?;
    if r.read_bit()? == 1 {
        // conformance_window_flag
        for _ in 0..4 {
            r.read_exp_golomb()?;
        }
    }
    let bit_depth_luma_minus8 = r.read_exp_golomb()? as u8;
    let bit_depth_chroma_minus8 = r.read_exp_golomb()? as u8;

    Some(HevcSpsInfo {
        profile_space,
        tier_flag,
        profile_idc,
        profile_compat_flags,
        constraint_flags,
        level_idc,
        chroma_format_idc,
        bit_depth_luma_minus8,
        bit_depth_chroma_minus8,
    })
}

/// HEVC Decoder Configuration Record (`hvcC`) built from Annex-B VPS/SPS/PPS NAL units.
fn build_hvcc(width: u32, height: u32, fps: u32, annexb_headers: &[u8]) -> Result<Vec<u8>> {
    let nalus = split_annexb_nalus(annexb_headers);
    let mut vps = Vec::new();
    let mut sps = Vec::new();
    let mut pps = Vec::new();
    for n in nalus {
        if n.is_empty() {
            continue;
        }
        let nalu_type = (n[0] >> 1) & 0x3F;
        match nalu_type {
            32 => vps.push(n),
            33 => sps.push(n),
            34 => pps.push(n),
            _ => {}
        }
    }

    if sps.is_empty() {
        return Err(anyhow!(
            "Missing HEVC SPS NALU in sequence headers for hvcC box"
        ));
    }

    let fallback_level = hevc_fallback_level_idc(width, height, fps);
    let info = parse_hevc_sps(sps[0])
        .map(|mut parsed| {
            if parsed.level_idc == 0 {
                parsed.level_idc = fallback_level;
            }
            parsed
        })
        .unwrap_or(HevcSpsInfo {
            profile_space: 0,
            tier_flag: 0,
            profile_idc: 2,
            profile_compat_flags: 0x2000_0000,
            constraint_flags: [0xB0, 0x00, 0x00, 0x00, 0x00, 0x00],
            level_idc: fallback_level,
            chroma_format_idc: 1,
            bit_depth_luma_minus8: 2,
            bit_depth_chroma_minus8: 2,
        });

    let mut p = Vec::new();
    p.push(1); // configurationVersion
    p.push(
        ((info.profile_space & 0x03) << 6)
            | ((info.tier_flag & 1) << 5)
            | (info.profile_idc & 0x1F),
    );
    p.extend_from_slice(&info.profile_compat_flags.to_be_bytes());
    p.extend_from_slice(&info.constraint_flags);
    p.push(info.level_idc);
    p.extend_from_slice(&0xF000u16.to_be_bytes()); // min_spatial_segmentation_idc
    p.push(0xFC); // parallelismType
    p.push(0xFC | (info.chroma_format_idc & 0x03));
    p.push(0xF8 | (info.bit_depth_luma_minus8 & 0x07));
    p.push(0xF8 | (info.bit_depth_chroma_minus8 & 0x07));
    p.extend_from_slice(&0u16.to_be_bytes()); // avgFrameRate
    p.push(0x0F); // constantFrameRate=0, numTemporalLayers=1, temporalIdNested=1, lengthSizeMinusOne=3

    let arrays: [(u8, &[&[u8]]); 3] = [(32, &vps), (33, &sps), (34, &pps)];
    let num_arrays = arrays.iter().filter(|(_, list)| !list.is_empty()).count() as u8;
    p.push(num_arrays);
    for (nal_type, list) in arrays {
        if list.is_empty() {
            continue;
        }
        p.push(0x80 | nal_type);
        let list_len = u16::try_from(list.len()).context("hvcC NALU array count exceeds u16")?;
        p.extend_from_slice(&list_len.to_be_bytes());
        for n in list {
            let nalu_len = u16::try_from(n.len()).context("hvcC NALU length exceeds u16")?;
            p.extend_from_slice(&nalu_len.to_be_bytes());
            p.extend_from_slice(n);
        }
    }
    mp4_box(b"hvcC", &p)
}

fn build_colr(is_hdr: bool) -> Result<Vec<u8>> {
    let mut p = Vec::with_capacity(11);
    p.extend_from_slice(b"nclx");
    if is_hdr {
        p.extend_from_slice(&9u16.to_be_bytes());
        p.extend_from_slice(&16u16.to_be_bytes());
        p.extend_from_slice(&9u16.to_be_bytes());
    } else {
        p.extend_from_slice(&1u16.to_be_bytes());
        p.extend_from_slice(&1u16.to_be_bytes());
        p.extend_from_slice(&1u16.to_be_bytes());
    }
    p.push(0x00);
    mp4_box(b"colr", &p)
}

fn build_mdcv(md: &MasteringDisplayMetadata) -> Result<Vec<u8>> {
    let (g, b, r, w) = md.to_st2086_primaries();
    let (max_l, min_l) = md.to_st2086_luminance();
    let mut p = Vec::with_capacity(24);
    for xy in [g, b, r, w] {
        p.extend_from_slice(&xy[0].to_be_bytes());
        p.extend_from_slice(&xy[1].to_be_bytes());
    }
    p.extend_from_slice(&max_l.to_be_bytes());
    p.extend_from_slice(&min_l.to_be_bytes());
    mp4_box(b"mdcv", &p)
}

fn build_clli(stats: HdrLightStats) -> Result<Vec<u8>> {
    let mut p = Vec::with_capacity(4);
    // 0 means "unknown" in content light level signalling; never claim a 1-nit peak.
    p.extend_from_slice(&stats.max_cll.to_be_bytes());
    p.extend_from_slice(&stats.max_fall.to_be_bytes());
    mp4_box(b"clli", &p)
}

fn build_audio_stsd(aac_bitrate_kbps: u32) -> Result<Vec<u8>> {
    let mut mp4a_p = Vec::new();
    mp4a_p.extend_from_slice(&[0u8; 6]);
    mp4a_p.extend_from_slice(&1u16.to_be_bytes());
    mp4a_p.extend_from_slice(&[0u8; 8]);
    mp4a_p.extend_from_slice(&2u16.to_be_bytes());
    mp4a_p.extend_from_slice(&16u16.to_be_bytes());
    mp4a_p.extend_from_slice(&0u32.to_be_bytes());
    mp4a_p.extend_from_slice(&(AUDIO_TIMESCALE << 16).to_be_bytes());
    mp4a_p.extend_from_slice(&build_esds(aac_bitrate_kbps)?);

    let mp4a = mp4_box(b"mp4a", &mp4a_p)?;
    let mut stsd_p = Vec::new();
    stsd_p.extend_from_slice(&1u32.to_be_bytes());
    stsd_p.extend_from_slice(&mp4a);
    full_box(b"stsd", 0, 0, &stsd_p)
}

fn build_esds(aac_bitrate_kbps: u32) -> Result<Vec<u8>> {
    let asc = AAC_LC_48KHZ_STEREO_ASC;
    let dsi = [0x05, 0x02, asc[0], asc[1]];
    let bitrate_bps = aac_bitrate_kbps.clamp(32, 512) * 1000;
    let br = bitrate_bps.to_be_bytes();
    let mut dcd = vec![
        0x04,
        (13 + dsi.len()) as u8,
        0x40, // objectTypeIndication = Audio ISO/IEC 14496-3 (AAC)
        0x15, // streamType=5 (audio), upstream=0, reserved=1
        0x00, 0x00, 0x00, // bufferSizeDB
        br[0], br[1], br[2], br[3], // maxBitrate
        br[0], br[1], br[2], br[3], // avgBitrate
    ];
    dcd.extend_from_slice(&dsi);

    let sl = [0x06, 0x01, 0x02];
    let mut es = vec![0x03, (3 + dcd.len() + sl.len()) as u8, 0x00, 0x01, 0x00];
    es.extend_from_slice(&dcd);
    es.extend_from_slice(&sl);
    full_box(b"esds", 0, 0, &es)
}

fn build_video_stts(durations: &[u32]) -> Result<Vec<u8>> {
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for &dur in durations {
        if let Some(last) = runs.last_mut() {
            if last.1 == dur {
                last.0 += 1;
                continue;
            }
        }
        runs.push((1, dur));
    }
    let entry_count = u32::try_from(runs.len()).context("stts entry count exceeds u32::MAX")?;
    let mut p = Vec::with_capacity(4 + runs.len() * 8);
    p.extend_from_slice(&entry_count.to_be_bytes());
    for (count, delta) in runs {
        p.extend_from_slice(&count.to_be_bytes());
        p.extend_from_slice(&delta.to_be_bytes());
    }
    full_box(b"stts", 0, 0, &p)
}

fn build_stss(syncs: &[u32]) -> Result<Vec<u8>> {
    let entry_count = u32::try_from(syncs.len()).context("stss entry count exceeds u32::MAX")?;
    let mut p = Vec::with_capacity(4 + syncs.len() * 4);
    p.extend_from_slice(&entry_count.to_be_bytes());
    for &idx in syncs {
        p.extend_from_slice(&idx.to_be_bytes());
    }
    full_box(b"stss", 0, 0, &p)
}

fn build_stsc_from_chunks(chunks: &[(u32, u64)]) -> Result<Vec<u8>> {
    let mut entries: Vec<(u32, u32)> = Vec::new();
    let mut prev_count: Option<u32> = None;
    for (idx, &(sample_count, _)) in chunks.iter().enumerate() {
        if prev_count != Some(sample_count) {
            let first_chunk =
                u32::try_from(idx + 1).context("stsc chunk index exceeds u32::MAX")?;
            entries.push((first_chunk, sample_count));
            prev_count = Some(sample_count);
        }
    }
    let entry_count = u32::try_from(entries.len()).context("stsc entry count exceeds u32::MAX")?;
    let mut p = Vec::with_capacity(4 + entries.len() * 12);
    p.extend_from_slice(&entry_count.to_be_bytes());
    for (first_chunk, samples_per_chunk) in entries {
        p.extend_from_slice(&first_chunk.to_be_bytes());
        p.extend_from_slice(&samples_per_chunk.to_be_bytes());
        p.extend_from_slice(&1u32.to_be_bytes()); // sample_description_index = 1
    }
    full_box(b"stsc", 0, 0, &p)
}

fn build_stsz(sizes: &[u32]) -> Result<Vec<u8>> {
    let count = u32::try_from(sizes.len()).context("stsz sample count exceeds u32::MAX")?;
    let mut p = Vec::with_capacity(8 + sizes.len() * 4);
    p.extend_from_slice(&0u32.to_be_bytes());
    p.extend_from_slice(&count.to_be_bytes());
    for &sz in sizes {
        p.extend_from_slice(&sz.to_be_bytes());
    }
    full_box(b"stsz", 0, 0, &p)
}

fn build_co64_from_chunks(chunks: &[(u32, u64)], mdat_data_start: u64) -> Result<Vec<u8>> {
    let count = u32::try_from(chunks.len()).context("co64 chunk count exceeds u32::MAX")?;
    let mut p = Vec::with_capacity(4 + chunks.len() * 8);
    p.extend_from_slice(&count.to_be_bytes());
    for &(_, rel_off) in chunks {
        let abs_off = mdat_data_start
            .checked_add(rel_off)
            .context("co64 chunk offset overflow")?;
        p.extend_from_slice(&abs_off.to_be_bytes());
    }
    full_box(b"co64", 0, 0, &p)
}

fn split_annexb_nalus(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 {
            if data[i + 2] == 1 {
                starts.push((i, 3));
                i += 3;
                continue;
            } else if i + 4 <= data.len() && data[i + 2] == 0 && data[i + 3] == 1 {
                starts.push((i, 4));
                i += 4;
                continue;
            }
        }
        i += 1;
    }
    let mut nalus = Vec::with_capacity(starts.len());
    for idx in 0..starts.len() {
        let s = starts[idx].0 + starts[idx].1;
        let e = if idx + 1 < starts.len() {
            starts[idx + 1].0
        } else {
            data.len()
        };
        if s < e {
            nalus.push(&data[s..e]);
        }
    }
    nalus
}

fn write_hevc_length_prefixed<W: Write>(data: &[u8], w: &mut W) -> Result<usize> {
    let nalus = split_annexb_nalus(data);
    if nalus.is_empty() {
        w.write_all(data)?;
        return Ok(data.len());
    }
    let mut written = 0usize;
    for n in nalus {
        let nalu_len = u32::try_from(n.len()).context("HEVC NALU length exceeds u32::MAX")?;
        w.write_all(&nalu_len.to_be_bytes())?;
        w.write_all(n)?;
        written += 4 + n.len();
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ring::{open_split, StoredAudioPacket, StoredVideoPacket};
    use lumaclip_core::{ColorSpaceEpoch, RingStorageMode};

    fn find_box<'a>(mut data: &'a [u8], target: &[u8; 4]) -> Option<&'a [u8]> {
        while data.len() >= 8 {
            let sz32 = u32::from_be_bytes([data[0], data[1], data[2], data[3]]) as usize;
            let tag = &data[4..8];
            let (hdr, box_end) = if sz32 == 1 && data.len() >= 16 {
                let sz64 = u64::from_be_bytes(data[8..16].try_into().unwrap()) as usize;
                (16, sz64.min(data.len()))
            } else {
                if sz32 < 8 || sz32 > data.len() {
                    break;
                }
                (8, sz32)
            };
            if tag == target {
                return Some(&data[hdr..box_end]);
            }
            data = &data[box_end..];
        }
        None
    }

    fn find_all_boxes<'a>(mut data: &'a [u8], target: &[u8; 4]) -> Vec<&'a [u8]> {
        let mut out = Vec::new();
        while data.len() >= 8 {
            let sz32 = u32::from_be_bytes([data[0], data[1], data[2], data[3]]) as usize;
            if sz32 < 8 || sz32 > data.len() {
                break;
            }
            if &data[4..8] == target {
                out.push(&data[8..sz32]);
            }
            data = &data[sz32..];
        }
        out
    }

    struct BitWriter {
        bytes: Vec<u8>,
        cur: u8,
        bits_in_cur: u8,
    }

    impl BitWriter {
        fn new() -> Self {
            Self {
                bytes: Vec::new(),
                cur: 0,
                bits_in_cur: 0,
            }
        }
        fn push_bits(&mut self, val: u64, n: u8) {
            for i in (0..n).rev() {
                self.cur = (self.cur << 1) | (((val >> i) & 1) as u8);
                self.bits_in_cur += 1;
                if self.bits_in_cur == 8 {
                    self.bytes.push(self.cur);
                    self.cur = 0;
                    self.bits_in_cur = 0;
                }
            }
        }
        fn push_ue(&mut self, val: u32) {
            let v = val + 1;
            let bits = 32 - v.leading_zeros();
            for _ in 0..(bits - 1) {
                self.push_bits(0, 1);
            }
            self.push_bits(v as u64, bits as u8);
        }
        fn finish(mut self) -> Vec<u8> {
            if self.bits_in_cur > 0 {
                self.cur <<= 8 - self.bits_in_cur;
                self.bytes.push(self.cur);
            }
            self.bytes
        }
    }

    fn make_synthetic_av1_seq_obu(
        seq_profile: u8,
        level_idx: u8,
        tier: u8,
        high_bitdepth: u8,
        csp: u8,
    ) -> Vec<u8> {
        let mut bw = BitWriter::new();
        bw.push_bits(seq_profile as u64, 3);
        bw.push_bits(0, 1); // still_picture
        bw.push_bits(0, 1); // reduced_still_picture_header
        bw.push_bits(0, 1); // timing_info_present_flag
        bw.push_bits(0, 1); // initial_display_delay_present_flag
        bw.push_bits(0, 5); // operating_points_cnt_minus_1 = 0
        bw.push_bits(0, 12); // operating_point_idc
        bw.push_bits(level_idx as u64, 5);
        if level_idx > 7 {
            bw.push_bits(tier as u64, 1);
        }
        bw.push_bits(11, 4); // frame_width_bits_minus_1 (12 bits)
        bw.push_bits(11, 4); // frame_height_bits_minus_1 (12 bits)
        bw.push_bits(3839, 12);
        bw.push_bits(2159, 12);
        bw.push_bits(0, 1); // frame_id_numbers_present_flag
        bw.push_bits(0, 3); // sb/filter_intra/intra_edge
        bw.push_bits(0, 4); // interintra/masked/warped/dual
        bw.push_bits(0, 1); // enable_order_hint
        bw.push_bits(1, 1); // seq_choose_screen_content_tools = 1
        bw.push_bits(1, 1); // seq_choose_integer_mv = 1
        bw.push_bits(0, 3); // superres/cdef/restoration
        // color_config
        bw.push_bits(high_bitdepth as u64, 1);
        if seq_profile == 2 && high_bitdepth == 1 {
            bw.push_bits(0, 1);
        }
        if seq_profile != 1 {
            bw.push_bits(0, 1); // mono_chrome = 0
        }
        bw.push_bits(0, 1); // color_description_present_flag = 0
        bw.push_bits(0, 1); // color_range = 0 (TV)
        if seq_profile == 0 {
            bw.push_bits(csp as u64, 2);
        }
        bw.push_bits(1, 1); // trailing bit
        let payload = bw.finish();

        // Prepend TD OBU (obu_type=2, has_size=1, size=0) to verify TD stripping!
        let mut out = vec![0x12, 0x00];
        out.push(0x0A); // obu_type=1 (SeqHdr), has_size=1
        out.push(payload.len() as u8);
        out.extend_from_slice(&payload);
        out
    }

    fn make_synthetic_hevc_annexb_headers(
        profile_idc: u8,
        tier_flag: u8,
        level_idc: u8,
        bit_depth_minus8: u8,
    ) -> Vec<u8> {
        let mut bw = BitWriter::new();
        bw.push_bits(0, 4); // vps_id
        bw.push_bits(0, 3); // max_sub_layers_minus1
        bw.push_bits(1, 1); // temporal_id_nesting
        bw.push_bits(0, 2); // profile_space
        bw.push_bits(tier_flag as u64, 1);
        bw.push_bits(profile_idc as u64, 5);
        bw.push_bits(0x2000_0000, 32); // compat flags
        bw.push_bits(0xB000_0000_0000, 48); // constraint flags
        bw.push_bits(level_idc as u64, 8);
        bw.push_ue(0); // sps_id
        bw.push_ue(1); // chroma_format_idc = 1 (4:2:0)
        bw.push_ue(3840);
        bw.push_ue(2160);
        bw.push_bits(0, 1); // conformance_window_flag
        bw.push_ue(bit_depth_minus8 as u32);
        bw.push_ue(bit_depth_minus8 as u32);
        let sps_rbsp = bw.finish();

        let mut out = Vec::new();
        // VPS (type 32 -> 0x40, 0x01)
        out.extend_from_slice(&[0, 0, 0, 1, 0x40, 0x01, 0x0C, 0x01]);
        // SPS (type 33 -> 0x42, 0x01)
        out.extend_from_slice(&[0, 0, 0, 1, 0x42, 0x01]);
        out.extend_from_slice(&sps_rbsp);
        // PPS (type 34 -> 0x44, 0x01)
        out.extend_from_slice(&[0, 0, 0, 1, 0x44, 0x01, 0xC1, 0x72]);
        out
    }

    /// Audio packets carry a fixed number per kind of track (Game 0, Voice 1, Microphone 2,
    /// Other 3). When a track is switched off in Settings mid-session its number is simply
    /// absent from the later GOPs: the other tracks must stay what they were, and the file
    /// numbers its own tracks without gaps.
    #[test]
    fn a_track_that_stops_part_way_does_not_shift_the_tracks_after_it() {
        let tmp = std::env::temp_dir().join(format!("lumaclip_mux_tracks_{}.mp4", std::process::id()));
        let audio = |track_index: u8, name: &str, first_frame: i64| -> Vec<StoredAudioPacket> {
            (first_frame..first_frame + 47)
                .map(|k| StoredAudioPacket {
                    track_index,
                    track_name: name.into(),
                    data: vec![0x21, 0x10, 0x04],
                    pts_us: k * 1024 * 1_000_000 / 48_000,
                    duration_us: 21_333,
                })
                .collect()
        };
        let gop = |gop_id: u64, start_pts_us: i64, audio_packets: Vec<StoredAudioPacket>| GopChunk {
            gop_id,
            start_pts_us,
            end_pts_us: start_pts_us + 1_000_000,
            width: 1920,
            height: 1080,
            fps: 60,
            codec: VideoCodec::Av110Bit,
            color_epoch: ColorSpaceEpoch::SdrRec709,
            hdr_stats: HdrLightStats::default(),
            sequence_header: vec![0x0A, 0x0E, 0x00, 0x00, 0x00],
            video_packets: vec![StoredVideoPacket {
                data: vec![0x12, 0x00, 0x0A, 0x00],
                pts_us: start_pts_us,
                duration_us: 1_000_000,
                is_keyframe: true,
            }],
            audio_packets,
            markers: vec![],
        };
        // Game, Voice and Microphone; then Voice is switched off.
        let before = [audio(0, "Game", 0), audio(1, "Voice", 0), audio(2, "Microphone", 0)].concat();
        let after = [audio(0, "Game", 47), audio(2, "Microphone", 47)].concat();
        let res = mux_gops_to_mp4(&[gop(1, 0, before), gop(2, 1_000_000, after)], &tmp).unwrap();

        let tracks: Vec<(u8, &str)> = res.tracks.iter().map(|t| (t.index, t.name.as_str())).collect();
        assert_eq!(tracks, [(0, "Game"), (1, "Voice"), (2, "Microphone")]);

        // Samples per track, from the `stsz` box of each: video, then the audio tracks.
        let bytes = std::fs::read(&tmp).unwrap();
        let sample_counts: Vec<u32> = bytes
            .windows(4)
            .enumerate()
            .filter(|(_, w)| *w == b"stsz")
            .map(|(at, _)| u32::from_be_bytes(bytes[at + 12..at + 16].try_into().unwrap()))
            .collect();
        assert_eq!(sample_counts, [2, 94, 47, 94], "the microphone continues as the microphone");

        // Only the microphone and "Other" are recorded: numbers 2 and 3. The file's own
        // tracks are 0 and 1, with the right names.
        let only = [audio(2, "Microphone", 0), audio(3, "Other", 0)].concat();
        let res = mux_gops_to_mp4(&[gop(1, 0, only)], &tmp).unwrap();
        let tracks: Vec<(u8, &str)> = res.tracks.iter().map(|t| (t.index, t.name.as_str())).collect();
        assert_eq!(tracks, [(0, "Microphone"), (1, "Other")]);
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn muxer_writes_valid_hdr_av1_mp4_boxes() {
        let tmp = std::env::temp_dir().join("lumaclip_test_mux.mp4");
        let _ = std::fs::remove_file(&tmp);
        let gop = GopChunk {
            gop_id: 1,
            start_pts_us: 0,
            end_pts_us: 1_000_000,
            width: 3840,
            height: 2160,
            fps: 60,
            codec: VideoCodec::Av110Bit,
            color_epoch: ColorSpaceEpoch::HdrRec2020Pq {
                mastering_display: MasteringDisplayMetadata::default(),
                sdr_white_level_nits: 240.0,
            },
            hdr_stats: HdrLightStats {
                max_cll: 940,
                max_fall: 260,
            },
            sequence_header: vec![0x0A, 0x0E, 0x00, 0x00, 0x00],
            video_packets: vec![StoredVideoPacket {
                data: vec![0x12, 0x00, 0x0A, 0x00],
                pts_us: 0,
                duration_us: 16_667,
                is_keyframe: true,
            }],
            audio_packets: vec![
                StoredAudioPacket {
                    track_index: 0,
                    track_name: "Game".into(),
                    data: vec![0x21, 0x10, 0x04],
                    pts_us: 0,
                    duration_us: 21_333,
                },
                StoredAudioPacket {
                    track_index: 1,
                    track_name: "Voice".into(),
                    data: vec![0x21, 0x10, 0x04],
                    pts_us: 0,
                    duration_us: 21_333,
                },
            ],
            markers: vec![],
        };

        let res = mux_gops_to_mp4(&[gop], &tmp).unwrap();
        assert!(res.is_hdr);
        assert_eq!(res.tracks.len(), 2);
        assert_eq!(res.tracks[0].name, "Game");
        assert_eq!(res.tracks[1].name, "Voice");

        let bytes = std::fs::read(&tmp).unwrap();
        let moov_pos = bytes.windows(4).position(|w| w == b"moov").unwrap();
        let mdat_pos = bytes.windows(4).position(|w| w == b"mdat").unwrap();
        assert!(moov_pos < mdat_pos, "MP4 must be faststart (moov before mdat)");
        assert!(bytes.windows(4).any(|w| w == b"av1C"));
        assert!(bytes.windows(4).any(|w| w == b"colr"));
        assert!(bytes.windows(4).any(|w| w == b"mdcv"));
        assert!(bytes.windows(4).any(|w| w == b"clli"));
        // Verify TD OBU (0x12, 0x00) was stripped from `mdat` sample!
        let mdat = find_box(&bytes, b"mdat").unwrap();
        assert_eq!(mdat[0..2], [0x0A, 0x00]);

        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn stts_exact_ticks_for_60fps_120fps_and_dropped_frames() {
        // 60 fps rational alternating 16667/16666 us -> exact 1500 ticks
        let pts60 = [0, 16_667, 33_333, 50_000];
        assert_eq!(video_sample_durations(&pts60, 16_666, 60), [1500, 1500, 1500, 1500]);

        // 120 fps rational alternating 8333/8334 us -> exact 750 ticks
        let pts120 = [0, 8_333, 16_667, 25_000];
        assert_eq!(video_sample_durations(&pts120, 8_334, 120), [750, 750, 750, 750]);

        // Dropped frame at index 1 (delta = 33_333 us) -> stretched to 3000 ticks
        let pts_drop = [0, 16_667, 50_000, 66_667];
        assert_eq!(video_sample_durations(&pts_drop, 16_666, 60), [1500, 3000, 1500, 1500]);

        // The last one has nothing after it to end it: as long as the encoder said, or an
        // even step when it said nothing.
        assert_eq!(video_sample_durations(&[0], 50_000, 60), [4500]);
        assert_eq!(video_sample_durations(&[0], 0, 60), [1500]);
        assert!(video_sample_durations(&[], 16_667, 60).is_empty());
    }

    #[test]
    fn av1c_parses_4k120_level_and_8bit_vs_10bit_and_strips_td_obu() {
        // 4K120 10-bit HDR (level 14 = 5.2, tier 1, high_bitdepth=1, csp=2)
        let obu_10 = make_synthetic_av1_seq_obu(0, 14, 1, 1, 2);
        let box_10 = build_av1c(3840, 2160, 120, true, &obu_10).unwrap();
        let p10 = &box_10[8..];
        assert_eq!(p10[0], 0x81);
        assert_eq!(p10[1] & 0x1F, 14); // Level 5.2
        assert_eq!((p10[2] >> 7) & 1, 1); // tier 1
        assert_eq!((p10[2] >> 6) & 1, 1); // high_bitdepth = 1
        assert_eq!(p10[2] & 0x03, 2); // csp = 2 (colocated)
        // TD OBU (0x12, 0x00) must be stripped from av1C configOBUs
        assert_eq!(p10[4] >> 3 & 0x0F, 1);

        // 1080p60 8-bit SDR (level 9 = 4.1, tier 0, high_bitdepth=0, csp=1)
        let obu_8 = make_synthetic_av1_seq_obu(0, 9, 0, 0, 1);
        let box_8 = build_av1c(1920, 1080, 60, false, &obu_8).unwrap();
        let p8 = &box_8[8..];
        assert_eq!(p8[1] & 0x1F, 9);
        assert_eq!((p8[2] >> 6) & 1, 0); // high_bitdepth = 0 (8-bit!)
        assert_eq!(p8[2] & 0x03, 1); // csp = 1 (left)
    }

    #[test]
    fn hvcc_parses_8bit_main_and_10bit_main10_4k120_and_idr_fallback() {
        // 4K120 Main10 Level 5.2 (level_idc = 156, profile_idc = 2, bit_depth_minus8 = 2)
        let hdr_10 = make_synthetic_hevc_annexb_headers(2, 1, 156, 2);
        let hvcc_10 = build_hvcc(3840, 2160, 120, &hdr_10).unwrap();
        let p10 = &hvcc_10[8..];
        assert_eq!(p10[1] & 0x1F, 2); // Main 10
        assert_eq!((p10[1] >> 5) & 1, 1); // High tier
        assert_eq!(p10[12], 156); // Level 5.2
        assert_eq!(p10[17] & 0x07, 2); // bitDepthLumaMinus8 = 2 (10-bit)
        assert_eq!(p10[18] & 0x07, 2); // bitDepthChromaMinus8 = 2 (10-bit)

        // 1080p60 Main 8-bit Level 4.1 (level_idc = 123, profile_idc = 1, bit_depth_minus8 = 0)
        let hdr_8 = make_synthetic_hevc_annexb_headers(1, 0, 123, 0);
        let hvcc_8 = build_hvcc(1920, 1080, 60, &hdr_8).unwrap();
        let p8 = &hvcc_8[8..];
        assert_eq!(p8[1] & 0x1F, 1); // Main 8-bit
        assert_eq!(p8[12], 123);
        assert_eq!(p8[17] & 0x07, 0); // 8-bit

        // Annex-B conversion check
        let mut idr_pkt = hdr_8.clone();
        idr_pkt.extend_from_slice(&[0, 0, 0, 1, 0x26, 0x01, 0xAA, 0xBB]);
        let mut buf = Vec::new();
        let written = write_hevc_length_prefixed(&idr_pkt, &mut buf).unwrap();
        assert_eq!(buf.len(), written);
        assert_eq!(u32::from_be_bytes(buf[0..4].try_into().unwrap()), 4);

        // Empty sequence_header fallback from IDR packet succeeds; totally empty errors
        let tmp = std::env::temp_dir().join("lumaclip_test_hevc_fallback.mp4");
        let _ = std::fs::remove_file(&tmp);
        let gop = GopChunk {
            gop_id: 1,
            start_pts_us: 0,
            end_pts_us: 1_000_000,
            width: 1920,
            height: 1080,
            fps: 60,
            codec: VideoCodec::Hevc10Bit,
            color_epoch: ColorSpaceEpoch::SdrRec709,
            hdr_stats: HdrLightStats::default(),
            sequence_header: vec![], // empty! should extract from IDR packet
            video_packets: vec![StoredVideoPacket {
                data: idr_pkt,
                pts_us: 0,
                duration_us: 16_667,
                is_keyframe: true,
            }],
            audio_packets: vec![],
            markers: vec![],
        };
        assert!(mux_gops_to_mp4(&[gop.clone()], &tmp).is_ok());

        let mut bad_gop = gop;
        bad_gop.video_packets[0].data = vec![0, 0, 0, 1, 0x26, 0x01, 0xAA]; // no SPS
        assert!(mux_gops_to_mp4(&[bad_gop], &tmp).is_err());
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn multi_chunk_stsc_co64_alternate_group_zero_and_esds_bitrate() {
        let tmp = std::env::temp_dir().join("lumaclip_test_multichunk.mp4");
        let _ = std::fs::remove_file(&tmp);

        let gops: Vec<GopChunk> = (0..3u64)
            .map(|id| {
                let start = (id as i64) * 1_000_000;
                GopChunk {
                    gop_id: id,
                    start_pts_us: start,
                    end_pts_us: start + 1_000_000,
                    width: 1920,
                    height: 1080,
                    fps: 60,
                    codec: VideoCodec::Av110Bit,
                    color_epoch: ColorSpaceEpoch::SdrRec709,
                    hdr_stats: HdrLightStats::default(),
                    sequence_header: make_synthetic_av1_seq_obu(0, 9, 0, 0, 1),
                    video_packets: vec![
                        StoredVideoPacket {
                            data: vec![0x32, 0x01, id as u8],
                            pts_us: start,
                            duration_us: 16_667,
                            is_keyframe: true,
                        },
                        StoredVideoPacket {
                            data: vec![0x32, 0x01, (id + 10) as u8],
                            pts_us: start + 16_667,
                            duration_us: 16_666,
                            is_keyframe: false,
                        },
                    ],
                    audio_packets: vec![
                        StoredAudioPacket {
                            track_index: 0,
                            track_name: "Game".into(),
                            data: vec![0x21, 0x10, 0x04],
                            pts_us: start,
                            duration_us: 21_333,
                        },
                        StoredAudioPacket {
                            track_index: 1,
                            track_name: "Mic".into(),
                            data: vec![0x21, 0x10, 0x05],
                            pts_us: start,
                            duration_us: 21_333,
                        },
                    ],
                    markers: vec![],
                }
            })
            .collect();

        let res = mux_gop_reader_to_mp4(
            gops.len(),
            gops.iter().map(Ok),
            256,
            &tmp,
        )
        .unwrap();
        assert_eq!(res.tracks.len(), 2);

        let bytes = std::fs::read(&tmp).unwrap();
        let moov = find_box(&bytes, b"moov").unwrap();
        let traks = find_all_boxes(moov, b"trak");
        assert_eq!(traks.len(), 3); // 1 video + 2 audio

        for trak in &traks {
            let tkhd = find_box(trak, b"tkhd").unwrap();
            // tkhd v1: version/flags(4) + ctime(8) + mtime(8) + track_id(4) + res(4) + dur(8) + res(8) + layer(2) + alt_grp(2)
            let alt_grp = u16::from_be_bytes([tkhd[46], tkhd[47]]);
            assert_eq!(alt_grp, 0, "alternate_group must be 0 on all tracks");

            // Every track must have 3 GOP chunks in co64
            let mdia = find_box(trak, b"mdia").unwrap();
            let minf = find_box(mdia, b"minf").unwrap();
            let stbl = find_box(minf, b"stbl").unwrap();
            let co64 = find_box(stbl, b"co64").unwrap();
            let chunk_count = u32::from_be_bytes([co64[4], co64[5], co64[6], co64[7]]);
            assert_eq!(chunk_count, 3, "expected 3 interleaved 1-second chunks");
        }

        // Verify configured 256 kbps (256_000 = 0x0003_E800) in audio esds
        let bitrate_be = 256_000u32.to_be_bytes();
        assert!(
            moov.windows(4).any(|w| w == bitrate_be),
            "expected 256000 bps in audio esds"
        );

        let _ = std::fs::remove_file(&tmp);
    }

    fn test_gop(id: u64, start: i64, width: u32, marker_ms: Option<u64>) -> GopChunk {
        GopChunk {
            gop_id: id,
            start_pts_us: start,
            end_pts_us: start + 1_000_000,
            width,
            height: 1080,
            fps: 60,
            codec: VideoCodec::Av110Bit,
            color_epoch: ColorSpaceEpoch::SdrRec709,
            hdr_stats: HdrLightStats::default(),
            sequence_header: make_synthetic_av1_seq_obu(0, 9, 0, 0, 1),
            // 60 frames filling the whole second.
            video_packets: (0..60i64)
                .map(|f| StoredVideoPacket {
                    data: vec![0x32, 0x01, f as u8],
                    pts_us: start + f * 16_667,
                    duration_us: 16_667,
                    is_keyframe: f == 0,
                })
                .collect(),
            // 46 AAC frames = ~0.98 s of audio.
            audio_packets: (0..46i64)
                .map(|a| StoredAudioPacket {
                    track_index: 0,
                    track_name: "Game".into(),
                    data: vec![0x21, 0x10, a as u8],
                    pts_us: start + a * 21_333,
                    duration_us: 21_333,
                })
                .collect(),
            markers: marker_ms
                .map(|ms| {
                    vec![HighlightMarker {
                        id: "pin".into(),
                        timestamp_ms: ms,
                        kind: lumaclip_core::MarkerKind::ManualPin,
                        label: None,
                    }]
                })
                .unwrap_or_default(),
        }
    }

    fn audio_sample_count(mp4: &[u8]) -> u32 {
        let moov = find_box(mp4, b"moov").unwrap();
        let traks = find_all_boxes(moov, b"trak");
        let mdia = find_box(traks[1], b"mdia").unwrap();
        let minf = find_box(mdia, b"minf").unwrap();
        let stbl = find_box(minf, b"stbl").unwrap();
        let stsz = find_box(stbl, b"stsz").unwrap();
        u32::from_be_bytes([stsz[8], stsz[9], stsz[10], stsz[11]])
    }

    #[test]
    fn a_long_pause_is_cut_out_and_audio_stays_in_sync() {
        let tmp = std::env::temp_dir().join("lumaclip_test_splice.mp4");
        let _ = std::fs::remove_file(&tmp);

        // 1 s of recording, a 5-minute pause, then 2 more seconds with a pin in the last one.
        let pause = 300_000_000i64;
        let gops = vec![
            test_gop(0, 0, 1920, None),
            test_gop(1, 1_000_000 + pause, 1920, None),
            test_gop(2, 2_000_000 + pause, 1920, Some(((2_500_000 + pause) / 1000) as u64)),
        ];
        let res = mux_gops_to_mp4(&gops, &tmp).unwrap();

        // Before: 1 s + a 60 s frozen frame + 2 s of video against 5 minutes of padded
        // silence, i.e. everything after the pause 4 minutes out of sync.
        assert!(
            (2_950..=3_050).contains(&res.duration_ms),
            "pause was not cut: {} ms",
            res.duration_ms
        );
        assert_eq!(res.gops_muxed, 3);
        let bytes = std::fs::read(&tmp).unwrap();
        let audio = audio_sample_count(&bytes);
        assert!(
            (136..=142).contains(&audio),
            "audio must be ~3 s (about 140 frames), got {audio} frames"
        );
        // The pin sits 2.5 s into the clip, not 5 minutes in.
        assert_eq!(res.markers.len(), 1);
        assert!((2_400..=2_600).contains(&res.markers[0].timestamp_ms), "{:?}", res.markers);
        assert!(res.nit_timeline.iter().all(|s| s.sec_offset <= 3));
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn a_short_hiccup_is_still_held_not_cut() {
        let tmp = std::env::temp_dir().join("lumaclip_test_hiccup.mp4");
        let _ = std::fs::remove_file(&tmp);
        // 1.5 s without frames (below the splice threshold): timeline is preserved.
        let gops = vec![test_gop(0, 0, 1920, None), test_gop(1, 2_500_000, 1920, None)];
        let res = mux_gops_to_mp4(&gops, &tmp).unwrap();
        assert!(
            (3_450..=3_550).contains(&res.duration_ms),
            "short gap must keep its length: {} ms",
            res.duration_ms
        );
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn the_file_ends_where_the_recording_changes_format() {
        let tmp = std::env::temp_dir().join("lumaclip_test_epoch.mp4");
        let _ = std::fs::remove_file(&tmp);
        // Resolution changes after two GOPs (e.g. the game switched display mode).
        let gops = vec![
            test_gop(0, 0, 1920, None),
            test_gop(1, 1_000_000, 1920, None),
            test_gop(2, 2_000_000, 2560, None),
            test_gop(3, 3_000_000, 2560, None),
        ];
        let first = mux_gops_to_mp4(&gops, &tmp).unwrap();
        assert_eq!(first.gops_muxed, 2);
        assert_eq!(first.width, 1920);
        assert!((1_950..=2_050).contains(&first.duration_ms), "{}", first.duration_ms);

        // The caller muxes the rest as its own clip.
        let rest = mux_gops_to_mp4(&gops[first.gops_muxed..], &tmp).unwrap();
        assert_eq!(rest.gops_muxed, 2);
        assert_eq!(rest.width, 2560);
        let _ = std::fs::remove_file(&tmp);
    }

    /// With HEVC, another recording priority or quality target makes the encoder write
    /// another stream header at the same size. The track holds one header, so the file
    /// ends there; a GOP that came without a header, or with the same one, continues it.
    #[test]
    fn the_file_ends_where_the_encoder_writes_another_stream_header() {
        let tmp = std::env::temp_dir().join("lumaclip_test_stream_header.mp4");
        let _ = std::fs::remove_file(&tmp);
        let with_header = |id: u64, header: Vec<u8>| GopChunk {
            sequence_header: header,
            ..test_gop(id, id as i64 * 1_000_000, 1920, None)
        };
        let first = make_synthetic_av1_seq_obu(0, 9, 0, 0, 1);
        let other = make_synthetic_av1_seq_obu(0, 13, 0, 0, 1);
        assert_ne!(first, other);

        let gops = vec![
            with_header(0, first.clone()),
            with_header(1, first.clone()),
            with_header(2, other.clone()),
            with_header(3, other.clone()),
            with_header(4, other.clone()),
        ];
        let before = mux_gops_to_mp4(&gops, &tmp).unwrap();
        assert_eq!(before.gops_muxed, 2);
        let after = mux_gops_to_mp4(&gops[before.gops_muxed..], &tmp).unwrap();
        assert_eq!(after.gops_muxed, 3);

        // No header on a GOP: it continues the stream, and the next one that has a header
        // is compared with the first header seen, also when the first GOP had none.
        let gaps = vec![
            with_header(0, Vec::new()),
            with_header(1, first.clone()),
            with_header(2, Vec::new()),
            with_header(3, first.clone()),
            with_header(4, other),
        ];
        assert_eq!(mux_gops_to_mp4(&gaps, &tmp).unwrap().gops_muxed, 4);
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn a_brightness_slider_change_does_not_end_the_file() {
        use lumaclip_core::MasteringDisplayMetadata;
        let tmp = std::env::temp_dir().join("lumaclip_test_white_level.mp4");
        let _ = std::fs::remove_file(&tmp);
        let hdr = |nits: f32| ColorSpaceEpoch::HdrRec2020Pq {
            mastering_display: MasteringDisplayMetadata::default(),
            sdr_white_level_nits: nits,
        };
        // Same size, codec and HDR state; only the Windows "SDR content brightness" moved.
        let mut gops = vec![
            test_gop(0, 0, 1920, None),
            test_gop(1, 1_000_000, 1920, None),
            test_gop(2, 2_000_000, 1920, None),
        ];
        gops[0].color_epoch = hdr(200.0);
        gops[1].color_epoch = hdr(200.0);
        gops[2].color_epoch = hdr(320.0);
        let res = mux_gops_to_mp4(&gops, &tmp).unwrap();
        assert_eq!(res.gops_muxed, 3, "one stream, one file");

        // HDR switched off is a different stream: the file ends there.
        gops[2].color_epoch = ColorSpaceEpoch::SdrRec709;
        assert_eq!(mux_gops_to_mp4(&gops, &tmp).unwrap().gops_muxed, 2);
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn audio_alignment_drops_preclip_pads_gaps_and_writes_edts_elst() {
        let tmp = std::env::temp_dir().join("lumaclip_test_audio_align.mp4");
        let _ = std::fs::remove_file(&tmp);

        let gop = GopChunk {
            gop_id: 1,
            start_pts_us: 100_000, // clip starts at 100ms
            end_pts_us: 1_100_000,
            width: 1920,
            height: 1080,
            fps: 60,
            codec: VideoCodec::Av110Bit,
            color_epoch: ColorSpaceEpoch::SdrRec709,
            hdr_stats: HdrLightStats::default(),
            sequence_header: make_synthetic_av1_seq_obu(0, 9, 0, 0, 1),
            video_packets: vec![StoredVideoPacket {
                data: vec![0x32, 0x01, 0x00],
                pts_us: 100_000,
                duration_us: 1_000_000,
                is_keyframe: true,
            }],
            audio_packets: vec![
                // Completely before clip_start_us (100_000): should be dropped
                StoredAudioPacket {
                    track_index: 0,
                    track_name: "Game".into(),
                    data: vec![0x21, 0x10, 0x01],
                    pts_us: 50_000,
                    duration_us: 21_333,
                },
                // Slightly after clip_start_us (+10ms): kept, triggers empty edit in elst
                StoredAudioPacket {
                    track_index: 0,
                    track_name: "Game".into(),
                    data: vec![0x21, 0x10, 0x02],
                    pts_us: 110_000,
                    duration_us: 21_333,
                },
                // ~85ms later -> ~3 frames gap (> 32ms) -> pads silent frames before this packet!
                StoredAudioPacket {
                    track_index: 0,
                    track_name: "Game".into(),
                    data: vec![0x21, 0x10, 0x03],
                    pts_us: 195_333,
                    duration_us: 21_333,
                },
            ],
            markers: vec![],
        };

        mux_gops_to_mp4(&[gop], &tmp).unwrap();
        let bytes = std::fs::read(&tmp).unwrap();
        let moov = find_box(&bytes, b"moov").unwrap();
        let traks = find_all_boxes(moov, b"trak");
        let audio_trak = traks[1];

        // Verify edts -> elst has 2 entries (empty edit delay + media edit)
        let edts = find_box(audio_trak, b"edts").unwrap();
        let elst = find_box(edts, b"elst").unwrap();
        let entry_count = u32::from_be_bytes([elst[4], elst[5], elst[6], elst[7]]);
        assert_eq!(entry_count, 2);
        let first_media_time = i64::from_be_bytes(elst[16..24].try_into().unwrap());
        assert_eq!(first_media_time, -1);

        // Verify stsz has > 2 samples (1 dropped, 2 real + padded silent frames)
        let mdia = find_box(audio_trak, b"mdia").unwrap();
        let minf = find_box(mdia, b"minf").unwrap();
        let stbl = find_box(minf, b"stbl").unwrap();
        let stsz = find_box(stbl, b"stsz").unwrap();
        let sample_count = u32::from_be_bytes([stsz[8], stsz[9], stsz[10], stsz[11]]);
        assert!(sample_count >= 5, "expected padded silent frames, got {sample_count}");

        let _ = std::fs::remove_file(&tmp);
    }

    /// A folder of its own for a test, removed when the test is over.
    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("lumaclip_mux_{name}_{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn names(&self) -> Vec<String> {
            let entries = std::fs::read_dir(&self.0).unwrap();
            entries.map(|e| e.unwrap().file_name().into_string().unwrap()).collect()
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A picture or a frame of sound the way a player finds it: through the tables.
    struct Sample {
        /// Where in the clip it begins.
        at_us: i64,
        length_us: i64,
        data: Vec<u8>,
    }

    /// The samples of every track of a clip, pictures first.
    fn read_clip(path: &Path) -> Vec<Vec<Sample>> {
        let file = std::fs::read(path).unwrap();
        let be32 = |data: &[u8], at: usize| u32::from_be_bytes(data[at..at + 4].try_into().unwrap());
        let be64 = |data: &[u8], at: usize| u64::from_be_bytes(data[at..at + 8].try_into().unwrap());
        let moov = find_box(&file, b"moov").unwrap();
        let mut tracks = Vec::new();
        for trak in find_all_boxes(moov, b"trak") {
            let mdia = find_box(trak, b"mdia").unwrap();
            let timescale = be32(find_box(mdia, b"mdhd").unwrap(), 20) as i64;
            let stbl = find_box(find_box(mdia, b"minf").unwrap(), b"stbl").unwrap();
            let table = |tag: &[u8; 4]| find_box(stbl, tag).unwrap();

            // What the edit list puts before the track, or skips of it.
            let elst = find_box(find_box(trak, b"edts").unwrap(), b"elst").unwrap();
            let mut offset_us = 0;
            for entry in elst[8..].chunks(20) {
                match be64(entry, 8) as i64 {
                    -1 => offset_us += be64(entry, 0) as i64 * 1_000_000 / VIDEO_TIMESCALE as i64,
                    skipped => offset_us -= skipped * 1_000_000 / timescale,
                }
            }

            let stts = table(b"stts");
            let lengths = stts[8..]
                .chunks(8)
                .flat_map(|run| std::iter::repeat_n(be32(run, 4) as i64, be32(run, 0) as usize));
            let sizes: Vec<usize> = table(b"stsz")[12..].chunks(4).map(|s| be32(s, 0) as usize).collect();
            let co64: Vec<usize> = table(b"co64")[8..].chunks(8).map(|c| be64(c, 0) as usize).collect();
            let stsc: Vec<(usize, usize)> = table(b"stsc")[8..]
                .chunks(12)
                .map(|run| (be32(run, 0) as usize, be32(run, 4) as usize))
                .collect();
            let mut starts = Vec::new();
            for (chunk, offset) in co64.iter().enumerate() {
                let run = stsc.iter().rev().find(|(first, _)| *first <= chunk + 1).unwrap();
                let mut at = *offset;
                for _ in 0..run.1 {
                    let index: usize = starts.len();
                    starts.push(at);
                    at += sizes[index];
                }
            }
            assert_eq!(starts.len(), sizes.len(), "every sample is in one chunk");

            let mut ticks = 0;
            let samples: Vec<Sample> = lengths
                .zip(starts.iter().zip(&sizes))
                .map(|(length, (start, size))| {
                    let at_us = ticks * 1_000_000 / timescale + offset_us;
                    ticks += length;
                    Sample {
                        at_us,
                        length_us: length * 1_000_000 / timescale,
                        data: file[*start..*start + *size].to_vec(),
                    }
                })
                .collect();
            assert_eq!(samples.len(), sizes.len(), "every sample has a length");
            tracks.push(samples);
        }
        tracks
    }

    /// Pictures and frames of sound that carry the time they were recorded at.
    fn timed_gop(id: u64, picture_us: &[i64], sound: &[(u8, i64)]) -> GopChunk {
        GopChunk {
            video_packets: picture_us
                .iter()
                .enumerate()
                .map(|(n, us)| StoredVideoPacket {
                    data: [&[0x32, 0x08], &us.to_le_bytes()[..]].concat(),
                    pts_us: *us,
                    duration_us: 16_667,
                    is_keyframe: n == 0,
                })
                .collect(),
            audio_packets: sound
                .iter()
                .map(|(track, us)| StoredAudioPacket {
                    track_index: *track,
                    track_name: format!("Track {track}"),
                    data: [&[0x21, *track], &us.to_le_bytes()[..]].concat(),
                    pts_us: *us,
                    duration_us: 21_333,
                })
                .collect(),
            ..test_gop(id, picture_us.first().copied().unwrap_or(0), 1920, None)
        }
    }

    /// The time a sample carries. `None`: silence that was put in.
    fn recorded_us(sample: &Sample) -> Option<i64> {
        let time = sample.data.get(2..10)?;
        Some(i64::from_le_bytes(time.try_into().unwrap()))
    }

    fn even_pictures(from_us: i64, count: i64) -> Vec<i64> {
        (0..count).map(|n| from_us + n * 1_000_000 / 60).collect()
    }

    fn even_sound(track: u8, from_us: i64, until_us: i64) -> Vec<(u8, i64)> {
        (0..).map(|n| (track, from_us + sound_us(n))).take_while(|(_, us)| *us < until_us).collect()
    }

    #[test]
    fn pictures_and_sound_stay_in_step_across_gaps_of_every_size() {
        const SEC: i64 = 1_000_000;
        let folder = Folder::new("gaps");
        let path = folder.0.join("clip.mp4");
        // From a dropped frame to a pause of a quarter of an hour. Up to two seconds the
        // picture stands still, longer ones are cut out.
        for gap_us in [0, 16_667, 300_000, 700_000, SEC, 1_900_000, 2 * SEC, 2_100_000, 3 * SEC, 900 * SEC] {
            // The clock does not start at 0, and the sound is not in line with the pictures.
            let begin = 7_000_123;
            let resume = begin + 6 * SEC + gap_us;
            let mut gops = Vec::new();
            for from in [begin, begin + 3 * SEC, resume, resume + 3 * SEC] {
                let mut sound = even_sound(0, from + 9_000, from + 3 * SEC);
                sound.extend(even_sound(2, from + 1_500, from + 3 * SEC));
                gops.push(timed_gop(gops.len() as u64, &even_pictures(from, 180), &sound));
            }
            let recorded = gops.iter().map(|gop| gop.audio_packets.len()).sum::<usize>();
            let result = mux_gops_to_mp4(&gops, &path).unwrap();

            let cut_us = if gap_us > 2 * SEC { gap_us } else { 0 };
            let in_clip = |us: i64| us - begin - if us >= resume { cut_us } else { 0 };
            let tracks = read_clip(&path);
            assert_eq!(tracks.len(), 3);
            assert_eq!(tracks[0].len(), 4 * 180);
            for (n, picture) in tracks[0].iter().enumerate() {
                let taken = recorded_us(picture).unwrap();
                let off_us = picture.at_us - in_clip(taken);
                assert!(off_us.abs() < 100, "gap {gap_us}: picture {n} is {off_us} us off");
            }
            let mut heard = 0;
            for frame in tracks[1..].iter().flatten() {
                let Some(taken) = recorded_us(frame) else { continue };
                let off_us = frame.at_us - in_clip(taken);
                assert!(off_us.abs() <= SOUND_TOLERANCE_US, "gap {gap_us}: sound is {off_us} us off");
                heard += 1;
            }
            assert!(recorded - heard <= 2, "gap {gap_us}: {heard} of {recorded} frames of sound");

            assert_eq!(result.duration_ms as i64, (12 * SEC + gap_us - cut_us) / 1000);
            let gap = ClipGap { at_ms: 6_000, length_ms: whole_ms(gap_us) };
            assert_eq!(result.gaps, if cut_us > 0 { vec![gap] } else { vec![] });
            assert_eq!(result.end_pts_us, resume + 6 * SEC);
        }
    }

    #[test]
    fn sound_from_a_break_is_heard_only_when_the_break_is_in_the_clip() {
        const SEC: i64 = 1_000_000;
        let folder = Folder::new("overhang");
        let path = folder.0.join("clip.mp4");
        // The pictures stop after three seconds and the sound goes on; then both are back.
        let clip = |outage_us: i64| {
            let resume = 3 * SEC + outage_us;
            let gops = [
                timed_gop(0, &even_pictures(0, 180), &even_sound(0, 0, resume)),
                timed_gop(1, &even_pictures(resume, 180), &even_sound(0, resume + 5_000, resume + 3 * SEC)),
            ];
            let result = mux_gops_to_mp4(&gops, &path).unwrap();
            (result, read_clip(&path).remove(1))
        };

        let (result, sound) = clip(5 * SEC);
        assert_eq!(result.duration_ms, 6_000);
        for frame in &sound {
            let taken = recorded_us(frame).expect("there is sound all along: no silence is put in");
            let expected = if taken < 3 * SEC { taken } else { taken - 5 * SEC };
            assert!(!(3 * SEC..8 * SEC).contains(&taken), "sound from the break, taken at {taken} us");
            assert!((frame.at_us - expected).abs() <= SOUND_TOLERANCE_US);
        }
        // Without a hole after the cut either.
        assert!(sound.len() as i64 >= 6 * SEC / sound_us(1) - 1, "{} frames", sound.len());

        let (result, sound) = clip(3 * SEC / 2);
        assert_eq!(result.duration_ms, 7_500);
        let in_the_break = sound
            .iter()
            .filter_map(recorded_us)
            .filter(|us| (3 * SEC..9 * SEC / 2).contains(us))
            .count();
        assert_eq!(in_the_break, 70, "a second and a half of sound under a still picture");

        // After the last picture of the clip there is nothing to hear.
        let gop = timed_gop(0, &even_pictures(0, 60), &even_sound(0, 0, 2 * SEC));
        mux_gops_to_mp4(&[gop], &path).unwrap();
        let sound = read_clip(&path).remove(1);
        assert!(sound.last().unwrap().at_us < SEC);
    }

    #[test]
    fn a_recording_slower_than_its_frame_rate_keeps_its_length() {
        let folder = Folder::new("slow");
        let path = folder.0.join("clip.mp4");
        let mut noise = 0x9E37_79B9_7F4A_7C15u64;
        let mut jitter = move |up_to: i64| {
            noise = noise.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (noise >> 33) as i64 % (2 * up_to + 1) - up_to
        };
        // Time between two pictures, how much it varies, and the frame rate that was set.
        for (step_us, varies_us, fps) in [
            (9_500, 0, 120), // just too slow for 120, which used to cost 7 s a minute
            (8_333, 0, 120),
            (8_333, 1_400, 120),
            (17_900, 1_000, 60),
            (16_667, 1_400, 60),
            (33_000, 9_000, 60),
            (7_000, 300, 144),
            (6_100, 0, 165), // no whole number of ticks
        ] {
            let taken: Vec<i64> = (0..60_000_000 / step_us)
                .map(|n| (n * step_us + jitter(varies_us)).max(n))
                .collect();
            let mut gops: Vec<GopChunk> = taken
                .chunks(3 * fps as usize)
                .enumerate()
                .map(|(id, pictures)| timed_gop(id as u64, pictures, &[]))
                .collect();
            gops.iter_mut().for_each(|gop| gop.fps = fps);
            let result = mux_gops_to_mp4(&gops, &path).unwrap();

            let what = format!("a picture every {step_us} us at {fps} fps");
            let recorded_ms = (taken[taken.len() - 1] - taken[0] + 16_667) / 1000;
            assert!((result.duration_ms as i64 - recorded_ms).abs() <= 5, "{what}: {} ms", result.duration_ms);
            let nearly = 1_000_000 / fps as i64 / 4 + 20;
            let pictures = read_clip(&path).remove(0);
            for picture in &pictures {
                let off_us = picture.at_us - (recorded_us(picture).unwrap() - taken[0]);
                assert!(off_us.abs() <= nearly, "{what}: a picture is {off_us} us off");
            }
        }

        // An even recording has one length throughout, for editors that want it constant.
        let uneven: Vec<i64> = (0..3_600).map(|n| n * 1_000_000 / 60 + jitter(1_000)).collect();
        let from_first: Vec<i64> = uneven.iter().map(|us| us - uneven[0]).collect();
        let lengths = video_sample_durations(&from_first, 16_667, 60);
        assert!(lengths.iter().all(|ticks| *ticks == 1500), "{lengths:?}");
    }

    #[test]
    fn a_track_that_was_off_for_long_comes_back_in_step() {
        const SEC: i64 = 1_000_000;
        let folder = Folder::new("silence");
        let path = folder.0.join("clip.mp4");
        // A picture a second is enough here. The microphone is off for a quarter of an hour.
        let off = 30 * SEC..930 * SEC;
        let gops: Vec<GopChunk> = (0..320i64)
            .map(|n| {
                let from = n * 3 * SEC;
                let mut gop = timed_gop(n as u64, &[from, from + SEC, from + 2 * SEC], &[]);
                gop.video_packets.iter_mut().for_each(|p| p.duration_us = SEC);
                let mut sound = even_sound(0, from, from + 3 * SEC);
                if !off.contains(&from) {
                    sound.extend(even_sound(1, from, from + 3 * SEC));
                }
                gop.audio_packets = timed_gop(0, &[], &sound).audio_packets;
                gop
            })
            .collect();
        mux_gops_to_mp4(&gops, &path).unwrap();
        let tracks = read_clip(&path);
        for frame in tracks[1..].iter().flatten() {
            let Some(taken) = recorded_us(frame) else { continue };
            let off_us = frame.at_us - taken;
            assert!(off_us.abs() <= SOUND_TOLERANCE_US, "sound of {taken} us is {off_us} us off");
        }
        let silent = tracks[2].iter().filter(|frame| recorded_us(frame).is_none()).count();
        assert!((sound_us(silent) - 900 * SEC).abs() < SEC, "{silent} frames of silence");
        assert!(tracks[1].iter().all(|frame| recorded_us(frame).is_some()));
    }

    #[test]
    fn a_sound_clock_that_runs_slightly_off_does_not_drift_away() {
        let folder = Folder::new("drift");
        let path = folder.0.join("clip.mp4");
        // Half an hour with a sound clock that is 0.03% slow, then one that is as much fast.
        for step_ns in [21_340_000i64, 21_327_000] {
            let gops: Vec<GopChunk> = (0..600i64)
                .map(|n| {
                    let from = n * 3_000_000;
                    let first = (from * 1000 + step_ns - 1) / step_ns;
                    let sound: Vec<(u8, i64)> = (first..)
                        .map(|k| (0, k * step_ns / 1000))
                        .take_while(|(_, us)| *us < from + 3_000_000)
                        .collect();
                    let mut gop = timed_gop(n as u64, &[from], &sound);
                    gop.video_packets[0].duration_us = 3_000_000;
                    gop
                })
                .collect();
            mux_gops_to_mp4(&gops, &path).unwrap();
            let sound = read_clip(&path).remove(1);
            let worst = sound
                .iter()
                .filter_map(|frame| Some((frame.at_us - recorded_us(frame)?).abs()))
                .max();
            assert!(worst.unwrap() <= SOUND_TOLERANCE_US, "{worst:?} us off");
        }
    }

    #[test]
    fn a_mark_from_a_break_goes_to_the_nearest_picture() {
        const SEC: i64 = 1_000_000;
        let folder = Folder::new("marks");
        let path = folder.0.join("clip.mp4");
        let mark = |us: i64| test_gop(0, 0, 1920, Some((us / 1000) as u64)).markers.remove(0);
        let mut first = timed_gop(0, &even_pictures(0, 180), &[]);
        first.markers = vec![mark(SEC), mark(20 * SEC)];
        let mut second = timed_gop(1, &even_pictures(60 * SEC, 180), &[]);
        second.markers = vec![mark(50 * SEC), mark(61 * SEC)];
        let result = mux_gops_to_mp4(&[first, second], &path).unwrap();
        let marks: Vec<u64> = result.markers.iter().map(|m| m.timestamp_ms).collect();
        assert_eq!(marks, [1_000, 3_000, 3_000, 4_000]);
    }

    #[test]
    fn the_tables_go_to_the_end_when_the_room_at_the_front_is_too_small() {
        let folder = Folder::new("tables");
        let path = folder.0.join("clip.mp4");
        let gops: Vec<GopChunk> = (0..60)
            .map(|n| timed_gop(n, &even_pictures(n as i64 * 1_000_000, 60), &even_sound(0, n as i64 * 1_000_000, (n as i64 + 1) * 1_000_000)))
            .collect();
        let mut clips = Vec::new();
        for (hint, tables_in_front) in [(60, true), (1, false), (0, false)] {
            let result = mux_gop_reader_to_mp4(hint, gops.iter().map(Ok), 192, &path).unwrap();
            let file = std::fs::read(&path).unwrap();
            assert_eq!(result.file_size_bytes, file.len() as u64);
            let place = |tag: &[u8; 4]| file.windows(4).position(|w| w == tag).unwrap();
            assert_eq!(place(b"moov") < place(b"mdat"), tables_in_front, "expected {hint} pieces");
            // The boxes fill the file from the first byte to the last.
            let mut at = 0;
            while at < file.len() {
                let short = u32::from_be_bytes(file[at..at + 4].try_into().unwrap()) as usize;
                let long = u64::from_be_bytes(file[at + 8..at + 16].try_into().unwrap()) as usize;
                at += if short == 1 { long } else { short };
            }
            assert_eq!(at, file.len());
            clips.push(read_clip(&path));
        }
        for clip in &clips[1..] {
            for (track, first) in clip.iter().zip(&clips[0]) {
                let same = |(a, b): (&Sample, &Sample)| {
                    (a.at_us, a.length_us, &a.data) == (b.at_us, b.length_us, &b.data)
                };
                assert!(track.len() == first.len() && track.iter().zip(first).all(same));
            }
        }
    }

    #[test]
    fn a_save_that_fails_leaves_no_file_behind() {
        let folder = Folder::new("failed");
        let path = folder.0.join("Game_2026-01-31_20-15-00_123_1a2b3c4d.mp4");
        let good = || Ok(timed_gop(0, &even_pictures(0, 60), &[]));
        let unfinished = || {
            let names = folder.names();
            assert_eq!(names.len(), 1, "{names:?}");
            assert!(is_unfinished_output(&names[0]), "{names:?}");
            // Tidying up must not hit a clip that is being written.
            #[cfg(windows)]
            assert!(std::fs::remove_file(folder.0.join(&names[0])).is_err());
        };

        // The footage cannot be read any further.
        let failing = [0, 1].into_iter().map(|n| {
            if n == 0 {
                return good();
            }
            unfinished();
            Err(anyhow!("the drive went away"))
        });
        let error = mux_gop_reader_to_mp4(2, failing, 192, &path).unwrap_err();
        assert_eq!(error.to_string(), "the drive went away");
        assert!(folder.names().is_empty(), "{:?}", folder.names());

        // A crash in the middle.
        let crashing = [0, 1].into_iter().map(|n| if n == 0 { good() } else { panic!("a bug") });
        let crash = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            mux_gop_reader_to_mp4(2, crashing, 192, &path)
        }));
        assert!(crash.is_err());
        assert!(folder.names().is_empty(), "{:?}", folder.names());

        // Nothing to show.
        assert!(mux_gops_to_mp4(&[timed_gop(0, &[], &[(0, 0)])], &path).is_err());
        assert!(mux_gops_to_mp4(&[], &path).is_err());
        // The name is taken by something that cannot be replaced.
        std::fs::create_dir(&path).unwrap();
        assert!(mux_gop_reader_to_mp4(1, [good()].into_iter(), 192, &path).is_err());
        assert_eq!(folder.names(), ["Game_2026-01-31_20-15-00_123_1a2b3c4d.mp4"]);
    }

    #[test]
    fn a_save_that_is_overtaken_by_the_recorder_gives_a_shorter_clip_in_step() {
        const SEC: i64 = 1_000_000;
        let folder = Folder::new("overtaken");
        let path = folder.0.join("clip.mp4");
        for mode in [RingStorageMode::DiskCircular, RingStorageMode::RamOnly] {
            let ring_file = folder.0.join("ring.luma");
            let (mut ring, snapshotter) = open_split(mode, &ring_file, 60, 5_000).unwrap();
            let piece = |id: i64| {
                let from = id * 3 * SEC;
                timed_gop(id as u64, &even_pictures(from, 180), &even_sound(0, from, from + 3 * SEC))
            };
            // Four pieces, ten seconds without the desktop, four more.
            let ids = (0..4).chain(8..12);
            ids.for_each(|id| ring.push_gop(piece(id)).unwrap());
            let replay = snapshotter.snapshot(60);
            assert_eq!(replay.notes.gaps, [ClipGap { at_ms: 12_000, length_ms: 12_000 }]);
            assert_eq!(replay.notes.footage_ms, 24_000);

            // The first piece and the one after the gap are not what they were any more.
            let damaged: &[usize] = if mode == RingStorageMode::RamOnly { &[] } else { &[0, 4] };
            damaged.iter().for_each(|n| replay.damage(&ring_file, *n));
            let result = mux_replay_to_mp4(&replay, 192, &path).unwrap();
            let lost = damaged.len() as u64 * 3_000;
            assert_eq!(result.unreadable_ms, lost);
            assert_eq!((result.duration_ms, result.gops_muxed), (24_000 - lost, 8 - damaged.len()));
            assert_eq!(result.end_pts_us, replay.notes.end_pts_us);
            // The hole is where the gap was: it got longer, and the clip begins later.
            let gap = ClipGap { at_ms: 12_000 - lost / 2, length_ms: 12_000 + lost / 2 };
            assert_eq!(result.gaps, [gap]);
            let (begin, cut) = (lost as i64 / 2 * 1000, gap.length_ms as i64 * 1000);
            for sample in read_clip(&path).iter().flatten() {
                let Some(taken) = recorded_us(sample) else { continue };
                let expected = taken - begin - if taken >= 24 * SEC { cut } else { 0 };
                assert!((sample.at_us - expected).abs() <= SOUND_TOLERANCE_US);
            }

            // Nothing left to read is an error, and no empty clip.
            if mode == RingStorageMode::DiskCircular {
                std::fs::remove_file(&path).unwrap();
                (0..8).for_each(|n| replay.damage(&ring_file, n));
                assert!(mux_replay_to_mp4(&replay, 192, &path).is_err());
                assert!(!path.exists());
            }
        }
    }

    #[test]
    fn unfinished_clips_are_told_from_everything_else() {
        for name in [
            "Game_2026-01-31_20-15-00_123_1a2b3c4d.mp4.lumaclip-tmp",
            "Renamed.mp4.lumaclip-tmp",
            // What earlier versions left behind.
            "Game_2026-01-31_20-15-00_123_1a2b3c4d.mp4.tmp",
            "Dead Space\u{2122} \u{2014} Teil 2_2025-12-01_00-00-59_999_deadbeef.mp4.tmp",
        ] {
            assert!(is_unfinished_output(name), "{name}");
        }
        for name in [
            "Game_2026-01-31_20-15-00_123_1a2b3c4d.mp4",
            "holiday.mp4.tmp",
            "Game_2026-01-31_20-15-00_123_1a2b3c4d.tmp",
            "Game_2026-01-31_20-15-00_123_1a2b3c4g.mp4.tmp",
            "_2026-01-31.mp4.tmp",
            ".mp4.tmp",
            "\u{2122}.mp4.tmp",
            "",
        ] {
            assert!(!is_unfinished_output(name), "{name}");
        }
    }
}
