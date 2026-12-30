//! What the index of an MP4 file says: when every picture is shown and how large it is, which
//! pictures a player can start from, and how long each sound track plays.
//!
//! The index is a small table at one end of the file, so reading it takes milliseconds
//! whatever the length of the recording, and works without ffprobe. ffprobe reads the whole
//! recording for the same answers: gigabytes, for a long clip.

use crate::drive;
use crate::frame_rate::Beginning;
use anyhow::{bail, Context, Result};
use lumaclip_core::ClipCodec;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

/// More than any recording has. A damaged index must not make LumaClip ask for all memory.
const MAX_INDEX_BYTES: u64 = 512 << 20;
/// In all tracks together. A day at 240 pictures a second with two sound tracks has fewer.
const MAX_FRAMES: usize = 30_000_000;

/// Sound that is not compressed has an entry for each of its 48,000 moments a second. As many
/// as play for this long are read as one packet, about like those of other formats.
const PACKET_SECS: f64 = 0.02;
/// Nothing else has entries that are this short.
const MOMENT_SECS: f64 = 0.001;

/// Moments from the window are whole milliseconds: a picture that appears at 1016.67 ms is
/// the one that is meant by 1016.
const ROUNDING_SECS: f64 = 0.001;
/// Two times closer than this are the same (a tick of the slowest clock in use is 0.01 ms).
const SAME_SECS: f64 = 0.000_005;

/// One picture, or one packet of sound.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Frame {
    /// When it starts, in seconds of the clip as a player counts them. Below the start of
    /// the track: it is in the file, but a player does not show it.
    pub at: f64,
    pub secs: f64,
    pub bytes: u32,
    /// Can be decoded without the ones before it.
    pub key: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct Track {
    /// The four letters the index has for its format: `hvc1`, `av01`, `avc1`, `mp4a`, ...
    pub format: [u8; 4],
    /// Its first pictures, by which FFmpeg guesses how many a second there are.
    pub beginning: Beginning,
    /// In the order they are shown.
    frames: Vec<Frame>,
    /// The part of the clip in which this track plays.
    from: f64,
    to: f64,
}

#[derive(Debug, Clone)]
pub(crate) struct Mp4Index {
    /// The first picture track.
    pub video: Track,
    pub audio: Vec<Track>,
    /// Further picture tracks, subtitles and the like. LumaClip writes none.
    pub other_tracks: usize,
    /// How long the file has to be for everything in the index to be there.
    pub bytes_needed: u64,
}

impl Track {
    /// The frames a player shows, without those before the start or after the end.
    pub fn shown(&self) -> &[Frame] {
        let first = self.frames.partition_point(|f| f.at < self.from - SAME_SECS);
        let last = self.frames.partition_point(|f| f.at < self.to - SAME_SECS);
        &self.frames[first..last.max(first)]
    }

    pub fn starts_at(&self) -> f64 {
        self.shown().first().map_or(self.from, |f| f.at.max(self.from))
    }

    pub fn ends_at(&self) -> f64 {
        self.shown().last().map_or(self.from, |f| (f.at + f.secs).min(self.to))
    }

    /// How much of the recording lies hidden before the start.
    pub fn hidden_lead_secs(&self) -> f64 {
        self.frames.first().map_or(0.0, |f| (self.from - f.at).max(0.0))
    }

    /// How much of the recording lies hidden after the end.
    pub fn hidden_tail_secs(&self) -> f64 {
        self.frames.last().map_or(0.0, |f| (f.at + f.secs - self.to).max(0.0))
    }

    /// What the frames take up that are in the file but not shown.
    pub fn hidden_bytes(&self) -> u64 {
        let bytes = |frames: &[Frame]| frames.iter().map(|f| f.bytes as u64).sum::<u64>();
        bytes(&self.frames) - bytes(self.shown())
    }

    /// `None`: not one that LumaClip records.
    pub fn codec(&self) -> Option<ClipCodec> {
        match &self.format {
            b"avc1" | b"avc3" => Some(ClipCodec::H264),
            b"hvc1" | b"hev1" => Some(ClipCodec::Hevc10Bit),
            b"av01" => Some(ClipCodec::Av110Bit),
            _ => None,
        }
    }

    /// The frame that is on screen at `secs`: before the first one that is the first, after
    /// the last one the last.
    pub fn on_screen(&self, secs: f64) -> Option<&Frame> {
        let shown = self.shown();
        let after = shown.partition_point(|f| f.at < secs + ROUNDING_SECS);
        shown.get(after.saturating_sub(1))
    }

    /// The last frame that appears before `secs`.
    pub fn last_before(&self, secs: f64) -> Option<&Frame> {
        let shown = self.shown();
        shown[..shown.partition_point(|f| f.at < secs - ROUNDING_SECS)].last()
    }

    /// The frames that start in `from..to`.
    pub fn between(&self, from: f64, to: f64) -> &[Frame] {
        let shown = self.shown();
        let first = shown.partition_point(|f| f.at < from - SAME_SECS);
        let last = shown.partition_point(|f| f.at < to - SAME_SECS);
        &shown[first..last.max(first)]
    }

    /// How many frames a second come in the `kept` ranges. One that stays for much longer than
    /// the others does not count: nothing was recorded for a while then.
    pub fn usual_fps(&self, kept: &[(f64, f64)]) -> Option<f64> {
        let mut secs: Vec<f64> =
            kept.iter().flat_map(|&(start, end)| self.between(start, end)).map(|f| f.secs).collect();
        secs.sort_by(f64::total_cmp);
        let in_the_middle = *secs.get(secs.len() / 2)?;
        secs.retain(|&secs| secs < 2.0 * in_the_middle);
        let all: f64 = secs.iter().sum();
        (all > 0.0).then(|| secs.len() as f64 / all)
    }

    /// The bitrate (kbit/s) of the busiest window of about one second inside the `kept`
    /// ranges. Each range is divided into equal windows of 0.75 to 1.5 s (shorter only when
    /// the range itself is), so no window is a sliver that one key frame would dominate.
    ///
    /// Only the kept ranges count: what is cut out of a selection is usually the quiet part,
    /// and measuring across it would make the footage that is kept look calmer than it is.
    pub fn busiest_second_kbps(&self, kept: &[(f64, f64)]) -> Option<u32> {
        let mut counted = 0usize;
        let mut busiest = 0.0f64;
        for &(start, end) in kept {
            let length = end - start;
            if length <= 0.0 {
                continue;
            }
            let windows = (length.round() as usize).max(1);
            let window_secs = length / windows as f64;
            // One window at a time, as the frames come in order: a damaged index can say that
            // the clip lasts for years.
            let (mut window, mut bytes) = (0, 0u64);
            for frame in self.between(start, end) {
                let its = (((frame.at - start).max(0.0) / window_secs) as usize).min(windows - 1);
                if its != window {
                    (window, bytes) = (its, 0);
                }
                bytes += frame.bytes as u64;
                busiest = busiest.max(bytes as f64 * 8.0 / window_secs / 1000.0);
                counted += 1;
            }
        }
        (counted >= 2 && busiest > 0.0).then_some(busiest.round() as u32)
    }
}

impl Mp4Index {
    pub fn read(path: &Path) -> Result<Self> {
        let mut file = File::open(path).with_context(|| format!("Could not open {}", path.display()))?;
        let (_, moov) = read_moov(&mut file, path)?;
        Self::parse(&moov).with_context(|| format!("Damaged index in {}", path.display()))
    }

    /// When its first track starts. FFmpeg counts the time to seek to from here.
    pub fn starts_at(&self) -> f64 {
        self.audio.iter().map(Track::starts_at).fold(self.video.starts_at(), f64::min)
    }

    /// How long the file plays: until its longest track ends.
    pub fn ends_at(&self) -> f64 {
        self.audio.iter().map(Track::ends_at).fold(self.video.ends_at(), f64::max)
    }

    fn parse(moov: &[u8]) -> Result<Self> {
        let mvhd = child(moov, b"mvhd")?;
        let movie_timescale = u32_at(mvhd, if mvhd.first() == Some(&1) { 20 } else { 12 })?.max(1);
        let mut video = None;
        let mut audio = Vec::new();
        let mut other_tracks = 0;
        let mut bytes_needed = 0;
        let mut room = MAX_FRAMES;
        for (_, trak) in boxes(moov).filter(|(name, _)| *name == b"trak") {
            let kind = child(child(trak, b"mdia")?, b"hdlr")?.get(8..12);
            match kind {
                Some(b"vide") if video.is_none() => {
                    let (track, end) = parse_track(trak, movie_timescale, &mut room)?;
                    video = Some(track);
                    bytes_needed = end.max(bytes_needed);
                }
                Some(b"soun") => {
                    let (track, end) = parse_track(trak, movie_timescale, &mut room)?;
                    audio.push(track);
                    bytes_needed = end.max(bytes_needed);
                }
                _ => other_tracks += 1,
            }
        }
        // A file that was written in fragments has its pictures listed elsewhere.
        let video = video.filter(|track| !track.frames.is_empty()).context("no pictures listed")?;
        Ok(Self { video, audio, other_tracks, bytes_needed })
    }
}

/// Makes the picture of a file that FFmpeg has just written end at `secs`. What is shown after
/// that stays in the file, hidden like what lies before the start: others are built on it.
pub(crate) fn end_picture_at(path: &Path, secs: f64) -> Result<()> {
    let mut file = drive::patiently(|| File::options().read(true).write(true).open(path))?;
    let (start, moov) = read_moov(&mut file, path)?;
    for (at, ticks) in picture_ends_at(&moov, secs)? {
        file.seek(SeekFrom::Start(start + at as u64))?;
        file.write_all(&ticks.to_be_bytes())?;
    }
    Ok(())
}

/// The numbers in a `moov` box that have to change for the picture to end at `secs`: where
/// each is, and what it becomes.
fn picture_ends_at(moov: &[u8], secs: f64) -> Result<Vec<(usize, u32)>> {
    // Each of these boxes has a second version, for what lasts for weeks.
    fn short<'a>(data: &'a [u8], name: &[u8; 4]) -> Result<&'a [u8]> {
        child(data, name).and_then(|part| match part.first() {
            Some(0) => Ok(part),
            _ => bail!("long numbers"),
        })
    }
    let place = |part: &[u8], at: usize| part.as_ptr() as usize - moov.as_ptr() as usize + at;
    let mvhd = short(moov, b"mvhd")?;
    // Rounded down, or the next picture would be there for a moment.
    let ends = (secs * u32_at(mvhd, 12)? as f64) as u32;
    let mut longest = ends;
    let mut changes = Vec::new();
    for (_, trak) in boxes(moov).filter(|(name, _)| *name == b"trak") {
        let tkhd = short(trak, b"tkhd")?;
        if child(child(trak, b"mdia")?, b"hdlr")?.get(8..12) != Some(b"vide") {
            longest = longest.max(u32_at(tkhd, 20)?);
            continue;
        }
        // The last entry is what plays. Those before it only wait.
        let elst = short(child(trak, b"edts")?, b"elst")?;
        let last = (u32_at(elst, 4)? as usize).checked_sub(1).context("an empty edit list")?;
        let waits: u32 = (0..last).map(|n| u32_at(elst, 8 + n * 12)).sum::<Result<_>>()?;
        changes.push((place(elst, 8 + last * 12), ends.saturating_sub(waits)));
        changes.push((place(tkhd, 20), ends));
    }
    changes.push((place(mvhd, 16), longest));
    Ok(changes)
}

/// The contents of the file's `moov` box and where they start.
fn read_moov(file: &mut File, path: &Path) -> Result<(u64, Vec<u8>)> {
    let file_len = file.metadata()?.len();
    let mut at = 0u64;
    while at.saturating_add(8) <= file_len {
        let mut head = [0u8; 16];
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut head[..8])?;
        let (mut size, mut header) = (u32_at(&head, 0)? as u64, 8);
        if size == 1 {
            file.read_exact(&mut head[8..])?;
            (size, header) = (u64_at(&head, 8)?, 16);
        } else if size == 0 {
            size = file_len - at;
        }
        if size < header {
            break;
        }
        if &head[4..8] == b"moov" {
            if size > MAX_INDEX_BYTES || at + size > file_len {
                break;
            }
            let mut moov = vec![0u8; (size - header) as usize];
            file.read_exact(&mut moov)?;
            return Ok((at + header, moov));
        }
        at = at.saturating_add(size);
    }
    bail!("{} has no complete index", path.display())
}

/// How large the entries of a track are, one after the other in the file: all the same, or as
/// they are listed.
struct Sizes<'a> {
    count: usize,
    /// 0: they are listed.
    same: u32,
    listed: &'a [u8],
}

impl<'a> Sizes<'a> {
    fn read(stsz: &'a [u8]) -> Result<Self> {
        let (same, count) = (u32_at(stsz, 4)?, u32_at(stsz, 8)? as usize);
        let listed: &[u8] = match same {
            0 => stsz.get(12..12 + count * 4).context("sizes missing")?,
            _ => &[],
        };
        Ok(Self { count, same, listed })
    }

    /// What `count` entries take up from this one on. `None`: there are not so many.
    fn bytes(&self, from: usize, count: usize) -> Option<u64> {
        let to = from + count;
        if to > self.count {
            return None;
        }
        Some(match self.same {
            0 => {
                let sizes = self.listed[from * 4..to * 4].chunks_exact(4);
                sizes.map(|size| u32::from_be_bytes(size.try_into().unwrap()) as u64).sum()
            }
            same => same as u64 * count as u64,
        })
    }

    /// How many entries that last `secs` each are read as one frame.
    fn together(&self, secs: f64) -> usize {
        if self.same != 0 && secs < MOMENT_SECS { (PACKET_SECS / secs) as usize } else { 1 }
    }
}

/// One track, and how long the file has to be for its last frame to be there. `room`: how many
/// frames the tracks that are still to be read may have.
fn parse_track(trak: &[u8], movie_timescale: u32, room: &mut usize) -> Result<(Track, u64)> {
    let mdia = child(trak, b"mdia")?;
    let mdhd = child(mdia, b"mdhd")?;
    let timescale = u32_at(mdhd, if mdhd.first() == Some(&1) { 20 } else { 12 })?.max(1) as f64;
    let stbl = child(child(mdia, b"minf")?, b"stbl")?;
    let format = child(stbl, b"stsd")?.get(12..16).context("no format")?.try_into()?;

    let sizes = Sizes::read(child(stbl, b"stsz")?)?;
    let times: Vec<[u32; 2]> = table(child(stbl, b"stts")?)?.collect();
    let beginning = Beginning::of(&times, timescale);
    let together = |step: u32| sizes.together(step as f64 / timescale);
    // Counted before there is room made for them: what a damaged file says may be anything.
    let (mut left, mut count) = (sizes.count, 0);
    for &[run, step] in &times {
        let run = left.min(run as usize);
        left -= run;
        count += run.div_ceil(together(step));
    }
    if left > 0 {
        bail!("times missing");
    }
    *room = room.checked_sub(count).with_context(|| format!("{count} frames"))?;
    let (from, hidden, plays) = edit_list(trak, movie_timescale)?;
    // One more, for a packet that is divided where the track starts to play.
    let mut frames: Vec<Frame> = Vec::with_capacity(count + 1);
    let (mut time, mut read) = (0u64, 0);
    for [run, step] in times {
        let end = sizes.count.min(read + run as usize);
        while read < end {
            let mut n = together(step).min(end - read);
            // Where the track starts to play a packet starts as well.
            let before = ((hidden - time as f64) / step as f64).ceil() as usize;
            if (1..n).contains(&before) {
                n = before;
            }
            let bytes = sizes.bytes(read, n).context("sizes missing")?;
            frames.push(Frame {
                at: time as f64,
                secs: n as f64 * step as f64 / timescale,
                bytes: u32::try_from(bytes).unwrap_or(u32::MAX),
                key: false,
            });
            time += n as u64 * step as u64;
            read += n;
        }
    }
    if let Ok(ctts) = child(stbl, b"ctts") {
        let mut shifted = frames.iter_mut();
        for [run, shift] in table::<2>(ctts)? {
            for frame in shifted.by_ref().take(run as usize) {
                frame.at += shift as i32 as f64;
            }
        }
    }
    match child(stbl, b"stss") {
        Ok(stss) => {
            for [number] in table::<1>(stss)? {
                if let Some(frame) = frames.get_mut((number as usize).wrapping_sub(1)) {
                    frame.key = true;
                }
            }
        }
        // Without the table every frame is one a player can start from, as in sound.
        Err(_) => frames.iter_mut().for_each(|frame| frame.key = true),
    }

    for frame in &mut frames {
        frame.at = (frame.at - hidden) / timescale + from;
    }
    frames.sort_by(|a, b| a.at.total_cmp(&b.at));
    Ok((Track { format, beginning, frames, from, to: from + plays }, data_end(stbl, &sizes)?))
}

/// The edit list of a track: the silence before it (seconds), the place in the track where
/// it starts (in ticks of the track), and how long it plays (seconds).
fn edit_list(trak: &[u8], movie_timescale: u32) -> Result<(f64, f64, f64)> {
    let mut waits = 0.0;
    let mut played = None;
    if let Ok(elst) = child(trak, b"edts").and_then(|edts| child(edts, b"elst")) {
        let long = elst.first() == Some(&1);
        for entry in 0..u32_at(elst, 4)? as usize {
            let (ticks, start) = if long {
                let at = 8 + entry * 20;
                (u64_at(elst, at)?, u64_at(elst, at + 8)? as i64)
            } else {
                let at = 8 + entry * 12;
                (u32_at(elst, at)? as u64, u32_at(elst, at + 4)? as i32 as i64)
            };
            let secs = ticks as f64 / movie_timescale as f64;
            match played {
                None if start < 0 => waits += secs,
                None => played = Some((start as f64, if ticks == 0 { f64::INFINITY } else { secs })),
                Some(_) => bail!("a track in several pieces"),
            }
        }
    }
    let (start, secs) = played.unwrap_or((0.0, f64::INFINITY));
    Ok((waits, start, secs))
}

/// Where the last byte of the track lies in the file.
fn data_end(stbl: &[u8], sizes: &Sizes) -> Result<u64> {
    let chunks: Vec<u64> = match child(stbl, b"co64") {
        Ok(co64) => table::<2>(co64)?.map(|[high, low]| (high as u64) << 32 | low as u64).collect(),
        Err(_) => table::<1>(child(stbl, b"stco")?)?.map(|[at]| at as u64).collect(),
    };
    let mut runs = table::<3>(child(stbl, b"stsc")?)?.peekable();
    let mut per_chunk = 0usize;
    let mut next = 0usize;
    let mut end = 0;
    for (number, at) in (1u32..).zip(chunks) {
        while let Some([_, frames, _]) = runs.next_if(|run| run[0] <= number) {
            per_chunk = frames as usize;
        }
        let inside = sizes.bytes(next, per_chunk).context("places missing")?;
        // Beyond the end of every file, for a place that cannot be.
        end = end.max(at.saturating_add(inside));
        next += per_chunk;
    }
    if next != sizes.count {
        bail!("places missing");
    }
    Ok(end)
}

/// The boxes inside `data`: their names and contents. Stops at the first damaged one.
fn boxes(data: &[u8]) -> impl Iterator<Item = (&[u8; 4], &[u8])> {
    let mut rest = data;
    std::iter::from_fn(move || {
        let size = u32_at(rest, 0).ok()? as u64;
        let name = rest.get(4..8)?.try_into().ok()?;
        let (size, header) = match size {
            0 => (rest.len() as u64, 8),
            1 => (u64_at(rest, 8).ok()?, 16),
            _ => (size, 8),
        };
        let content = rest.get(header..usize::try_from(size).ok()?)?;
        rest = &rest[size as usize..];
        Some((name, content))
    })
}

fn child<'a>(data: &'a [u8], name: &[u8; 4]) -> Result<&'a [u8]> {
    boxes(data)
        .find(|(found, _)| *found == name)
        .map(|(_, content)| content)
        .with_context(|| format!("no {}", String::from_utf8_lossy(name)))
}

/// The rows of a box that holds a counted table of `N` numbers each.
fn table<const N: usize>(data: &[u8]) -> Result<impl Iterator<Item = [u32; N]> + '_> {
    let count = u32_at(data, 4)? as usize;
    let rows = data.get(8..8 + count * N * 4).context("a table is cut short")?;
    Ok(rows.chunks_exact(N * 4).map(|row| {
        std::array::from_fn(|i| u32::from_be_bytes(row[i * 4..i * 4 + 4].try_into().unwrap()))
    }))
}

fn u32_at(data: &[u8], at: usize) -> Result<u32> {
    let bytes = data.get(at..at + 4).context("cut short")?;
    Ok(u32::from_be_bytes(bytes.try_into().unwrap()))
}

fn u64_at(data: &[u8], at: usize) -> Result<u64> {
    Ok((u32_at(data, at)? as u64) << 32 | u32_at(data, at + 4)? as u64)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn mp4_box(name: &[u8; 4], content: &[u8]) -> Vec<u8> {
        let mut out = (content.len() as u32 + 8).to_be_bytes().to_vec();
        out.extend_from_slice(name);
        out.extend_from_slice(content);
        out
    }

    fn numbers(values: &[u32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_be_bytes()).collect()
    }

    /// A table box: version and flags, the number of rows, the rows.
    fn counted(name: &[u8; 4], rows: usize, values: &[u32]) -> Vec<u8> {
        mp4_box(name, &[numbers(&[0, rows as u32]), numbers(values)].concat())
    }

    /// A track of frames `(ticks, bytes)`, with the key frames counted from 1, whose data
    /// starts at byte 100 in chunks of two frames.
    fn trak(
        kind: &[u8; 4],
        timescale: u32,
        frames: &[(u32, u32)],
        keys: Option<&[u32]>,
        edits: &[(u32, i32)],
    ) -> Vec<u8> {
        let stts: Vec<u32> = frames.iter().flat_map(|&(ticks, _)| [1, ticks]).collect();
        let sizes: Vec<u32> = frames.iter().map(|&(_, bytes)| bytes).collect();
        let mut at = 100;
        let mut places = Vec::new();
        for pair in sizes.chunks(2) {
            places.push(at);
            at += pair.iter().sum::<u32>();
        }
        let mut stsc = vec![1, 2, 1];
        if sizes.len() % 2 == 1 {
            stsc.extend([places.len() as u32, 1, 1]);
        }
        let format = if kind == b"vide" { b"hvc1" } else { b"mp4a" };
        let mut stbl = [
            mp4_box(b"stsd", &[&numbers(&[0, 1, 16])[..], format, &[0; 8]].concat()),
            counted(b"stts", frames.len(), &stts),
            mp4_box(b"stsz", &numbers(&[&[0, 0, sizes.len() as u32], &sizes[..]].concat())),
            counted(b"stsc", stsc.len() / 3, &stsc),
            counted(b"stco", places.len(), &places),
        ]
        .concat();
        if let Some(keys) = keys {
            stbl.extend(counted(b"stss", keys.len(), keys));
        }
        let elst: Vec<u32> =
            edits.iter().flat_map(|&(ticks, start)| [ticks, start as u32, 0x1_0000]).collect();
        mp4_box(
            b"trak",
            &[
                mp4_box(b"edts", &counted(b"elst", edits.len(), &elst)),
                mp4_box(
                    b"mdia",
                    &[
                        mp4_box(b"mdhd", &numbers(&[0, 0, 0, timescale, 0, 0])),
                        mp4_box(b"hdlr", &[&numbers(&[0, 0]), &kind[..], &[0; 13]].concat()),
                        mp4_box(b"minf", &mp4_box(b"stbl", &stbl)),
                    ]
                    .concat(),
                ),
            ]
            .concat(),
        )
    }

    fn moov(tracks: &[Vec<u8>]) -> Vec<u8> {
        [mp4_box(b"mvhd", &numbers(&[0, 0, 0, 1000, 0])), tracks.concat()].concat()
    }

    /// A recording of `secs` at `fps` pictures a second with a key frame every three
    /// seconds, and sound lanes that play during the given milliseconds.
    pub(crate) fn recording(fps: u32, secs: u32, lanes: &[(u32, u32)]) -> Mp4Index {
        let pictures = vec![(90_000 / fps, 1000); (fps * secs) as usize];
        let keys: Vec<u32> = (0..secs.div_ceil(3)).map(|n| 1 + n * 3 * fps).collect();
        let mut tracks = vec![trak(b"vide", 90_000, &pictures, Some(&keys), &[])];
        for &(from, to) in lanes {
            let packets = vec![(1024, 100); ((to - from) * 48).div_ceil(1024) as usize];
            let edits = [(from, -1), (to - from, 0)];
            tracks.push(trak(b"soun", 48_000, &packets, None, &edits[(from == 0) as usize..]));
        }
        Mp4Index::parse(&moov(&tracks)).unwrap()
    }

    fn times(frames: &[Frame]) -> Vec<i64> {
        frames.iter().map(|f| (f.at * 1000.0).round() as i64).collect()
    }

    /// Six frames of 20 ms with key frames 1 and 4, of which 50 ms are hidden, and one sound
    /// track that waits 30 ms.
    fn trimmed() -> Mp4Index {
        let frames = [(20, 500), (20, 10), (20, 11), (20, 600), (20, 12), (40, 13)];
        Mp4Index::parse(&moov(&[
            trak(b"vide", 1000, &frames, Some(&[1, 4]), &[(80, 60)]),
            trak(b"soun", 48000, &[(1024, 9), (1024, 9), (1024, 9)], None, &[(30, -1), (50, 0)]),
            trak(b"text", 1000, &[(20, 1)], None, &[]),
        ]))
        .unwrap()
    }

    #[test]
    fn what_a_player_skips_is_not_counted_as_shown() {
        let index = trimmed();
        assert_eq!(times(index.video.shown()), [0, 20, 40]);
        assert_eq!(index.video.hidden_lead_secs(), 0.06);
        assert_eq!(index.video.hidden_bytes(), 521);
        assert_eq!((index.video.starts_at(), index.video.ends_at()), (0.0, 0.08));
        assert_eq!((index.audio.len(), index.other_tracks), (1, 1));
        assert!((index.audio[0].starts_at() - 0.03).abs() < 1e-9);
        // The last packet of the sound runs past where the edit list ends it.
        assert!((index.ends_at() - 0.08).abs() < 1e-9);
        assert_eq!(index.bytes_needed, 100 + 500 + 10 + 11 + 600 + 12 + 13);
    }

    #[test]
    fn the_frame_on_screen_is_the_last_one_that_appeared() {
        let video = trimmed().video;
        let at = |secs: f64| (video.on_screen(secs).unwrap().at * 1000.0).round() as i64;
        assert_eq!([at(0.0), at(0.0185), at(0.0195), at(0.021), at(0.0385)], [0, 0, 20, 20, 20]);
        // Before the first and after the last there is still a frame to show.
        assert_eq!([at(-1.0), at(0.079), at(5.0)], [0, 40, 40]);
        // A range that ends at the very moment a frame appears does not hold that frame.
        let last = |secs: f64| video.last_before(secs).map(|f| (f.at * 1000.0).round() as i64);
        assert_eq!([last(0.0), last(0.02), last(0.022), last(9.0)], [None, Some(0), Some(20), Some(40)]);
    }

    #[test]
    fn a_damaged_index_is_an_error_and_not_a_guess() {
        let whole = moov(&[trak(b"vide", 1000, &[(20, 5), (20, 6), (20, 7)], Some(&[1]), &[])]);
        assert_eq!(Mp4Index::parse(&whole).unwrap().video.shown().len(), 3);
        for len in 0..whole.len() {
            assert!(Mp4Index::parse(&whole[..len]).is_err(), "cut at {len}");
        }
        assert!(Mp4Index::parse(&moov(&[trak(b"vide", 1000, &[], None, &[])])).is_err());
        // Tables that promise more than there is.
        for name in [b"stts", b"stsz", b"stsc", b"stco"] {
            let mut lies = whole.clone();
            let at = lies.windows(4).position(|w| w == name).unwrap();
            let count = if name == b"stsz" { at + 12 } else { at + 8 };
            lies[count..count + 4].copy_from_slice(&u32::MAX.to_be_bytes());
            assert!(Mp4Index::parse(&lies).is_err(), "{}", String::from_utf8_lossy(name));
        }
    }

    /// Sound that is not compressed: `count` moments of `bytes` each, all in one place that
    /// starts at byte 100. `edits` as in [`trak`].
    fn plain_sound(count: u32, ticks: u32, bytes: u32, edits: &[(u32, i32)]) -> Vec<u8> {
        let stbl = [
            mp4_box(b"stsd", &[&numbers(&[0, 1, 16])[..], b"ipcm", &[0; 8]].concat()),
            counted(b"stts", 1, &[count, ticks]),
            mp4_box(b"stsz", &numbers(&[0, bytes, count])),
            counted(b"stsc", 1, &[1, count, 1]),
            counted(b"stco", 1, &[100]),
        ]
        .concat();
        let mdia = [
            mp4_box(b"mdhd", &numbers(&[0, 0, 0, 48_000, 0, 0])),
            mp4_box(b"hdlr", &[&numbers(&[0, 0]), &b"soun"[..], &[0; 13]].concat()),
            mp4_box(b"minf", &mp4_box(b"stbl", &stbl)),
        ]
        .concat();
        let elst: Vec<u32> =
            edits.iter().flat_map(|&(ticks, start)| [ticks, start as u32, 0x1_0000]).collect();
        let edts = mp4_box(b"edts", &counted(b"elst", edits.len(), &elst));
        mp4_box(b"trak", &[edts, mp4_box(b"mdia", &mdia)].concat())
    }

    #[test]
    fn sound_without_compression_is_read_in_packets() {
        let with = |sound: Vec<u8>| {
            let picture = trak(b"vide", 1000, &[(20, 5), (20, 6)], None, &[]);
            Mp4Index::parse(&moov(&[picture, sound]))
        };
        // An hour: 172.8 million moments of two channels with 16 bits.
        let index = with(plain_sound(48_000 * 3600, 1, 4, &[])).unwrap();
        let sound = &index.audio[0];
        assert_eq!(sound.shown().len(), 180_000);
        assert!((sound.ends_at() - 3600.0).abs() < 1e-6);
        assert_eq!(sound.shown()[1], Frame { at: 0.02, secs: 0.02, bytes: 960 * 4, key: true });
        assert_eq!(index.bytes_needed, 100 + 48_000 * 3600 * 4);

        // It waits for 40 ms and then plays from the middle of a packet, for 50 ms.
        let index = with(plain_sound(4801, 1, 4, &[(40, -1), (50, 1440)])).unwrap();
        let sound = &index.audio[0];
        assert_eq!(times(&sound.frames), [10, 30, 40, 60, 80, 100]);
        assert_eq!(times(sound.shown()), [40, 60, 80]);
        assert_eq!(sound.frames.iter().map(|f| f.bytes).sum::<u32>(), 4801 * 4);
        assert!((sound.starts_at() - 0.04).abs() < 1e-9 && (sound.ends_at() - 0.09).abs() < 1e-9);

        // It starts between two moments: the later one is the first that is heard.
        let index = with(plain_sound(4800, 2, 4, &[(50, 1441)])).unwrap();
        assert!((index.audio[0].starts_at() - 1.0 / 48_000.0).abs() < 1e-9);

        // Packets that happen to be of one size are left as they are.
        let index = with(plain_sound(50, 1024, 300, &[])).unwrap();
        assert_eq!(index.audio[0].shown().len(), 50);
        // Few bytes can claim a great many of them.
        assert!(with(plain_sound(u32::MAX, 1024, 300, &[])).is_err());
    }

    #[test]
    fn what_a_damaged_index_claims_takes_no_memory() {
        // The picture waits for 32 years before it starts.
        let frames = [(20, 1000); 100];
        let long = Mp4Index::parse(&moov(&[trak(b"vide", 1000, &frames, None, &[(u32::MAX, -1); 240])])).unwrap();
        let end = long.ends_at();
        assert!(end > 1e9, "{end}");
        let kbps = long.video.busiest_second_kbps(&[(0.0, end)]).unwrap();
        assert!((200..=400).contains(&kbps), "{kbps}");

        // A place that lies beyond all numbers is one that the file does not reach.
        let co64 = [counted(b"co64", 1, &[u32::MAX, u32::MAX - 99]), counted(b"stsc", 1, &[1, 1, 1])].concat();
        assert_eq!(data_end(&co64, &Sizes { count: 1, same: 1000, listed: &[] }).unwrap(), u64::MAX);

        // One frame too many in all tracks together: refused before there is room made for them.
        let sound = plain_sound(MAX_FRAMES as u32 - 99, 1024, 300, &[]);
        let read = Mp4Index::parse(&moov(&[trak(b"vide", 1000, &frames, None, &[]), sound]));
        let refused = read.err().expect("30 million frames fit, and one more does not");
        assert!(refused.to_string().ends_with(" frames"), "{refused}");
    }

    #[test]
    fn a_box_that_claims_to_reach_beyond_all_numbers_is_the_last_one() {
        let path = std::env::temp_dir().join(format!("lumaclip_index_{}.mp4", std::process::id()));
        std::fs::write(&path, [&numbers(&[1])[..], b"free", &[0xff; 8], &[0; 8]].concat()).unwrap();
        let read = Mp4Index::read(&path);
        std::fs::remove_file(&path).unwrap();
        assert!(format!("{:#}", read.unwrap_err()).contains("has no complete index"));
    }

    #[test]
    fn the_busiest_second_is_found_inside_the_kept_ranges_only() {
        // 10 frames a second. Second 0 is quiet (1 000 bytes each), second 1 busy (25 000),
        // second 2 quiet again.
        let frames: Vec<(u32, u32)> =
            (0..30).map(|n| (100, if (10..20).contains(&n) { 25_000 } else { 1_000 })).collect();
        let video = Mp4Index::parse(&moov(&[trak(b"vide", 1000, &frames, None, &[])])).unwrap().video;
        assert_eq!(&video.format, b"hvc1");
        // The whole of it: the busy second, 250 000 bytes = 2 Mbit/s.
        assert_eq!(video.busiest_second_kbps(&[(0.0, 3.0)]), Some(2_000));
        // Only the quiet seconds are kept: what was cut out does not count.
        assert_eq!(video.busiest_second_kbps(&[(0.0, 1.0), (2.0, 3.0)]), Some(80));
        // A kept range of 1.5 s is two windows of 0.75 s. The second holds two quiet frames
        // and five busy ones: 127 000 bytes in 0.75 s.
        assert_eq!(video.busiest_second_kbps(&[(0.0, 1.5)]), Some(1_355));
        // Too little to tell is "unknown".
        assert_eq!(video.busiest_second_kbps(&[(1.0, 1.05)]), None);
        assert_eq!(video.busiest_second_kbps(&[]), None);
        assert_eq!(video.busiest_second_kbps(&[(5.0, 6.0)]), None);
    }
}
